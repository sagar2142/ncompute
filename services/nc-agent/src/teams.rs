//! Several computers on one training (`JobSpec::team`, ADR-0037): the computer that runs a helper
//! job connects its workload to the training's.
//!
//! Both workloads listen on a port of their own sandbox's loopback, and neither has a network. The
//! agent goes into both, as for services: into its own sandbox with the relay, and to the
//! training's over the peer fabric ([`crate::tunnel`]), where that computer's agent asks the
//! group host whether this one runs a helper. Then it copies bytes between the two. When the
//! connection breaks, or the training moves to another computer, it connects them again.

use crate::control;
use crate::state::Shared;
use crate::tunnel::{self, Target};
use nc_api::control::TeamView;
use nc_core::JobId;
use nc_executor::relay::{Until, bridge};
use std::time::Duration;

/// Pause between attempts, doubled up to the limit while they fail: the workloads take a while to
/// load the model, and every attempt starts a process in the sandbox.
const RETRY: Duration = Duration::from_secs(1);
const RETRY_MAX: Duration = Duration::from_secs(8);
/// What waits in memory between the two sides: an update takes some megabytes, and neither side
/// should wait for the other one's network.
const BUFFER: usize = 1 << 20;

/// Keep the helper `job` (its container and port here) connected to the training it helps, until
/// dropped.
pub async fn link(s: Shared, job: JobId, container: String, port: u16) {
    let mut wait = RETRY;
    loop {
        match connect(&s, job, &container, port).await {
            Ok(()) => {
                tracing::info!(%job, "connection to the training ended");
                wait = RETRY;
            }
            Err(e) => tracing::debug!(%job, error = %e, "not connected to the training yet"),
        }
        tokio::time::sleep(wait).await;
        wait = (wait * 2).min(RETRY_MAX);
    }
}

/// One connection, from start to end.
async fn connect(s: &Shared, job: JobId, container: &str, port: u16) -> Result<(), String> {
    let sandbox = s.executor.sandbox().ok_or("the sandbox is unavailable")?;
    // The helper first: it listens once it is ready to work.
    let helper = sandbox
        .connect_port(container, port, false)
        .await
        .map_err(tunnel::relay_message)?;
    let http = control::client_with_timeout(s, Duration::from_secs(10));
    let (base, _, token) = control::device_ctx(s, &http)
        .await
        .map_err(|e| e.to_string())?;
    let r = http
        .get(format!("{base}/v1/jobs/{job}/team"))
        .bearer_auth(token)
        .send()
        .await
        .map_err(|e| e.to_string())?;
    let team: TeamView = control::decode(r).await.map_err(|e| e.to_string())?;
    let holder = team.holder.ok_or("the training does not run now")?;
    let training = tunnel::connect(s, team.helps, holder, false).await?;
    tracing::info!(%job, training = %team.helps, computer = %holder, "connected to the training");
    let (near, far) = tokio::io::duplex(BUFFER);
    let (near_read, near_write) = tokio::io::split(near);
    let (far_read, far_write) = tokio::io::split(far);
    let here = bridge(near_read, near_write, helper, Until::EitherEnds);
    let there = async {
        match training {
            Target::Local(conn) => {
                let _ = bridge(far_read, far_write, conn, Until::EitherEnds).await;
            }
            Target::Peer(send, recv) => tunnel::pipe(far_read, far_write, send, recv).await,
        }
    };
    // Either side ending ends it; dropping the other closes that connection too.
    tokio::select! {
        r = here => { let _ = r; }
        () = there => {}
    }
    Ok(())
}
