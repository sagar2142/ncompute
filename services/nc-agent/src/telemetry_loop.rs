//! Telemetry → health → capacity pipeline, on a dedicated OS thread so slow sensor APIs
//! (PDH, NVML) never block the async runtime.
//!
//! Cadence is adaptive: `fast_interval_ms` while work runs or the device is not HEALTHY,
//! relaxing to `idle_interval_ms` after `idle_after_s` of idle + HEALTHY.

use crate::state::{Live, Shared};
use nc_core::health::HealthState;
use nc_health::{HealthConfig, HealthEngine};
use nc_resources::CapacityInputs;
use nc_telemetry::Collector;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

pub fn spawn(state: Shared, mut collector: Collector) -> std::thread::JoinHandle<()> {
    std::thread::Builder::new()
        .name("nc-telemetry".into())
        .spawn(move || run(state, &mut collector))
        .expect("spawn telemetry thread")
}

fn run(state: Shared, collector: &mut Collector) {
    let cfg = state.config.telemetry.clone();
    let mut engine = HealthEngine::new(HealthConfig::default(), &state.inventory.read());
    let mut interval = Duration::from_millis(u64::from(cfg.fast_interval_ms));
    let mut next = Instant::now();
    let mut healthy_idle_since: Option<Instant> = None;
    let mut last_overall: Option<HealthState> = None;

    while !state.shutdown.load(Ordering::Relaxed) {
        let now = Instant::now();
        if now < next {
            std::thread::sleep(next - now);
        }
        let woke = Instant::now();
        let lag_ms = woke.saturating_duration_since(next).as_secs_f32() * 1000.0;

        if state.fault_injection_enabled {
            collector.set_override(state.telemetry_override.lock().clone());
        }
        let sample = collector.sample(interval.as_millis() as u32, lag_ms);
        let policy = state.policy.read().clone();
        let report = engine.observe(&sample, &policy);
        state.apply_health_actions(&report.actions);
        // Tell the control plane about health changes at once (both directions), so placement
        // and the rebalancer do not act on a state up to one heartbeat interval old.
        if last_overall.is_some_and(|prev| prev != report.overall) {
            state.heartbeat_now.notify_one();
        }
        last_overall = Some(report.overall);

        let capacity = {
            let inv = state.inventory.read();
            let util = state.utilization.read();
            let ledger = state.ledger.lock();
            ledger.view(CapacityInputs {
                inventory: &inv,
                sample: Some(&sample),
                policy: &policy,
                admission: &report.admission,
                utilized: &util,
            })
        };

        // Adaptive cadence.
        let active = state.ledger.lock().reservations().next().is_some();
        let calm = report.overall == HealthState::Healthy && !active;
        healthy_idle_since = match (calm, healthy_idle_since) {
            (true, None) => Some(woke),
            (true, s) => s,
            (false, _) => None,
        };
        interval = match healthy_idle_since {
            Some(since)
                if woke.duration_since(since)
                    >= Duration::from_secs(u64::from(cfg.idle_after_s)) =>
            {
                Duration::from_millis(u64::from(cfg.idle_interval_ms))
            }
            _ => Duration::from_millis(u64::from(cfg.fast_interval_ms)),
        };

        {
            let mut h = state.history.write();
            h.push_back(sample.clone());
            while h.len() > cfg.history_len {
                h.pop_front();
            }
        }
        *state.live.write() = Some(Live {
            sample,
            health: report,
            capacity,
        });

        next += interval;
        // If we fell far behind (sleep/hibernate), resynchronize instead of bursting.
        if Instant::now() > next + interval * 4 {
            next = Instant::now() + interval;
        }
    }
    tracing::info!("telemetry thread stopped");
}
