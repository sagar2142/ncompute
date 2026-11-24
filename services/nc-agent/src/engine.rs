//! Keeps the Ncompute engine (ADR-0017) running while the agent runs, and the executor
//! attached to it.

use crate::state::Shared;
use nc_engine::{EngineError, EngineStatus, ManagedEngine};
use std::sync::Arc;
use std::time::Duration;
use tokio_util::sync::CancellationToken;

const BACKOFF_MIN: Duration = Duration::from_secs(5);
const BACKOFF_MAX: Duration = Duration::from_secs(300);

pub async fn supervise(s: Shared, engine: Arc<ManagedEngine>, cancel: CancellationToken) {
    let mut backoff = BACKOFF_MIN;
    loop {
        if cancel.is_cancelled() {
            break;
        }
        if s.engine_paused.load(std::sync::atomic::Ordering::Relaxed) {
            tokio::select! {
                _ = cancel.cancelled() => break,
                _ = s.engine_wake.notified() => continue,
            }
        }
        match engine.start().await {
            Ok(started) => {
                backoff = BACKOFF_MIN;
                s.executor.attach(started.sandbox).await;
                s.images.wake.notify_one();
                s.heartbeat_now.notify_one();
                tokio::select! {
                    _ = cancel.cancelled() => break,
                    _ = engine.wait_not_running() => {}
                }
                s.executor.detach("the Ncompute engine stopped");
                s.heartbeat_now.notify_one();
            }
            Err(EngineError::WslMissing(detail)) => {
                s.executor.detach(&detail);
                // Wait for the owner to turn WSL on from the app, or check again later.
                let mut rx = engine.subscribe();
                tokio::select! {
                    _ = cancel.cancelled() => break,
                    _ = tokio::time::sleep(Duration::from_secs(60)) => {}
                    _ = rx.wait_for(|st| matches!(st, EngineStatus::Checking)) => {}
                    _ = s.engine_wake.notified() => {}
                }
            }
            Err(EngineError::Unsupported) => {
                s.executor
                    .detach("the Ncompute engine runs on Windows only");
                break;
            }
            Err(e) => {
                tracing::warn!(error = %e, retry_s = backoff.as_secs(), "the Ncompute engine did not start");
                s.executor.detach(&e.to_string());
                tokio::select! {
                    _ = cancel.cancelled() => break,
                    _ = tokio::time::sleep(backoff) => {}
                    _ = s.engine_wake.notified() => {}
                }
                backoff = (backoff * 2).min(BACKOFF_MAX);
            }
        }
    }
    engine.stop().await;
}
