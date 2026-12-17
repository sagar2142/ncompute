//! Service jobs (`JobSpec::service`): connections to the port a job serves.
//!
//! Requester side ([`open`]): the agent listens on a port of this computer's loopback. Each
//! connection there is carried to the computer running the job: over a peer-fabric stream
//! on `CHANNEL_TUNNEL` (pinned mutual TLS), or straight into the sandbox when this computer
//! runs it. The listener follows the job if it moves, and closes when the job ends.
//!
//! Serving side ([`PeerHandler`]): the device running the job asks the control plane whether
//! the requesting device may connect (cached briefly), then relays the stream into the
//! sandbox with [`nc_executor::Sandbox::connect_port`]. Nothing else of the device is
//! reachable: only the declared port of a service job it runs, inside that job's sandbox. A
//! training that takes helpers (`JobSpec::team`) is reached the same way, by the computers that
//! run its helpers ([`crate::teams`]).

use crate::control::{self, ControlError};
use crate::state::Shared;
use async_trait::async_trait;
use nc_api::control::{JobView, ServiceAccess};
use nc_core::job::JobState;
use nc_core::{DeviceId, JobId};
use nc_executor::relay::{PortConnection, RelayError, Until, bridge};
use nc_proto::v1::{self, Channel, Envelope, StreamHello, envelope};
use nc_proto::{read_msg, write_msg};
use nc_transport::StreamHandler;
use parking_lot::Mutex;
use serde::Serialize;
use std::collections::HashMap;
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio_util::sync::CancellationToken;

/// How long the control plane's answer about a device's access is reused.
const ALLOWED_FOR: Duration = Duration::from_secs(30);
const DENIED_FOR: Duration = Duration::from_secs(5);
/// How long the job's location is reused before asking the control plane again.
const HOLDER_FOR: Duration = Duration::from_secs(5);
/// How often a forward checks that its job still runs.
const CHECK_EVERY: Duration = Duration::from_secs(15);
/// Most forwards one agent keeps open.
const MAX_FORWARDS: usize = 32;
/// Most connections one computer keeps open to the services here. They share its streams with
/// file transfers (QUIC allows 100 at a time), which must not wait for a forgotten browser tab;
/// and each takes a process in the sandbox.
const MAX_FROM_PEER: usize = 48;
/// Opening the stream to the device running the job.
const OPEN_TIMEOUT: Duration = Duration::from_secs(20);
/// How often an open connection's access is checked again (just after the cached answer
/// expires), so a member removed from the group, or a device that left it, is cut off.
const RECHECK_EVERY: Duration = Duration::from_secs(31);

const DENIED: &str = "this computer may not connect to that service";

/// The group host's answer for a device and a job: allowed, the service's port, when asked.
type Access = (bool, Option<u16>, Instant);

#[derive(Default)]
pub struct Tunnels {
    access: Mutex<HashMap<(JobId, DeviceId), Access>>,
    forwards: Mutex<HashMap<JobId, Arc<Forward>>>,
    /// Connections served per computer.
    served: Mutex<HashMap<DeviceId, Arc<Semaphore>>>,
}

impl Tunnels {
    /// A place for one more connection of `peer`, held until it is dropped.
    fn admit(&self, peer: DeviceId) -> Option<OwnedSemaphorePermit> {
        let mut served = self.served.lock();
        served.retain(|_, s| s.available_permits() < MAX_FROM_PEER);
        let places = served
            .entry(peer)
            .or_insert_with(|| Arc::new(Semaphore::new(MAX_FROM_PEER)))
            .clone();
        places.try_acquire_owned().ok()
    }
}

struct Forward {
    port: u16,
    cancel: CancellationToken,
    holder: Mutex<Option<(DeviceId, Instant)>>,
    last_error: Mutex<Option<String>>,
    connections: std::sync::atomic::AtomicU64,
}

/// A port of this computer that reaches a service.
#[derive(Debug, Clone, Serialize)]
pub struct ForwardView {
    pub job_id: JobId,
    pub port: u16,
    pub url: String,
    /// Connections carried so far.
    pub connections: u64,
    /// Why the last connection failed, if it did.
    pub last_error: Option<String>,
}

/// The service's state as this computer sees it.
#[derive(Debug, Clone, Serialize)]
pub struct ServiceStatus {
    pub job_id: JobId,
    pub state: JobState,
    pub holder_name: Option<String>,
    /// Something accepts connections on the service's port.
    pub ready: bool,
    pub reason: Option<String>,
    pub forward: Option<ForwardView>,
}

#[derive(Debug, thiserror::Error)]
pub enum TunnelError {
    #[error("{0}")]
    Invalid(String),
    #[error("{0}")]
    Unavailable(String),
    #[error(transparent)]
    Control(#[from] ControlError),
}

fn view_of(job: JobId, f: &Forward) -> ForwardView {
    ForwardView {
        job_id: job,
        port: f.port,
        url: format!("http://127.0.0.1:{}/", f.port),
        connections: f.connections.load(std::sync::atomic::Ordering::Relaxed),
        last_error: f.last_error.lock().clone(),
    }
}

fn finished(state: JobState) -> bool {
    matches!(
        state,
        JobState::Succeeded | JobState::Failed | JobState::Cancelled
    )
}

pub async fn job_view(s: &Shared, job: JobId) -> Result<JobView, TunnelError> {
    let v = control::user_get(s, &format!("/v1/jobs/{job}")).await?;
    serde_json::from_value(v).map_err(|e| TunnelError::Unavailable(format!("job view: {e}")))
}

/// Forward a port of this computer to the service `job` (`port` 0: any free one). Opening
/// it again returns the existing forward.
pub async fn open(s: &Shared, job: JobId, port: u16) -> Result<ForwardView, TunnelError> {
    let view = job_view(s, job).await?;
    if view.spec.service.is_none() {
        return Err(TunnelError::Invalid(
            "That job does not serve a port.".into(),
        ));
    }
    if finished(view.state) {
        return Err(TunnelError::Invalid(format!(
            "That service has ended ({}).",
            view.state.as_str()
        )));
    }
    if let Some(f) = s.tunnels.forwards.lock().get(&job)
        && !f.cancel.is_cancelled()
    {
        return Ok(view_of(job, f));
    }
    if s.tunnels.forwards.lock().len() >= MAX_FORWARDS {
        return Err(TunnelError::Invalid(format!(
            "At most {MAX_FORWARDS} services can be open at once: close one first."
        )));
    }
    let listener = TcpListener::bind(("127.0.0.1", port))
        .await
        .map_err(|e| TunnelError::Invalid(format!("Could not listen on 127.0.0.1:{port}: {e}")))?;
    let port = listener
        .local_addr()
        .map_err(|e| TunnelError::Unavailable(e.to_string()))?
        .port();
    let fwd = Arc::new(Forward {
        port,
        cancel: CancellationToken::new(),
        holder: Mutex::new(view.lease_holder.map(|h| (h, Instant::now()))),
        last_error: Mutex::new(None),
        connections: Default::default(),
    });
    {
        let mut map = s.tunnels.forwards.lock();
        // Opened concurrently: keep the first.
        if let Some(f) = map.get(&job)
            && !f.cancel.is_cancelled()
        {
            return Ok(view_of(job, f));
        }
        map.insert(job, fwd.clone());
    }
    tracing::info!(%job, port, "forwarding a local port to a service");
    let _ =
        s.db.audit(
            "service.forward",
            serde_json::json!({ "job": job, "port": port }),
        )
        .await;
    let s2 = s.clone();
    let f2 = fwd.clone();
    tokio::spawn(async move { accept_loop(s2, job, f2, listener).await });
    Ok(view_of(job, &fwd))
}

/// Stop forwarding to `job`, also for the connections that are open: a program that keeps one
/// (HTTP keep-alive) could otherwise use the service for as long as it likes.
pub fn close(s: &Shared, job: JobId) -> bool {
    match s.tunnels.forwards.lock().remove(&job) {
        Some(f) => {
            f.cancel.cancel();
            true
        }
        None => false,
    }
}

pub fn forwards(s: &Shared) -> Vec<ForwardView> {
    s.tunnels
        .forwards
        .lock()
        .iter()
        .filter(|(_, f)| !f.cancel.is_cancelled())
        .map(|(j, f)| view_of(*j, f))
        .collect()
}

/// The service's state, with a check that its port accepts connections.
pub async fn status(s: &Shared, job: JobId) -> Result<ServiceStatus, TunnelError> {
    let view = job_view(s, job).await?;
    if view.spec.service.is_none() {
        return Err(TunnelError::Invalid(
            "That job does not serve a port.".into(),
        ));
    }
    let forward = s.tunnels.forwards.lock().get(&job).map(|f| view_of(job, f));
    let (ready, reason) = match view.lease_holder {
        Some(holder) if view.state == JobState::Running && !view.stopping => {
            match connect(s, job, holder, true).await {
                Ok(_) => (true, None),
                Err(e) => (false, Some(e)),
            }
        }
        _ => (false, None),
    };
    Ok(ServiceStatus {
        job_id: job,
        state: view.state,
        holder_name: view.lease_holder_name,
        ready,
        reason,
        forward,
    })
}

/// Send one HTTP request to the service, without opening a port of this computer for it. The
/// answer's body arrives as the service sends it; dropping it closes the connection.
pub async fn request(
    s: &Shared,
    view: &JobView,
    req: hyper::Request<axum::body::Body>,
) -> Result<hyper::Response<hyper::body::Incoming>, TunnelError> {
    if finished(view.state) {
        return Err(TunnelError::Invalid(format!(
            "That service has ended ({}).",
            view.state.as_str()
        )));
    }
    let holder = view
        .lease_holder
        .ok_or_else(|| TunnelError::Unavailable("That service is not running yet.".into()))?;
    let target = connect(s, view.id, holder, false)
        .await
        .map_err(TunnelError::Unavailable)?;
    let (near, far) = tokio::io::duplex(64 * 1024);
    tokio::spawn(async move {
        let (r, w) = tokio::io::split(far);
        match target {
            Target::Local(conn) => {
                let _ = bridge(r, w, conn, Until::ServerEnds).await;
            }
            Target::Peer(send, recv) => pipe(r, w, send, recv).await,
        }
    });
    let lost = |e: hyper::Error| {
        TunnelError::Unavailable(format!("the connection to the service broke: {e}"))
    };
    let (mut sender, conn) =
        hyper::client::conn::http1::handshake(hyper_util::rt::TokioIo::new(near))
            .await
            .map_err(lost)?;
    tokio::spawn(async move {
        let _ = conn.await;
    });
    sender.send_request(req).await.map_err(lost)
}

async fn accept_loop(s: Shared, job: JobId, fwd: Arc<Forward>, listener: TcpListener) {
    let mut check = tokio::time::interval(CHECK_EVERY);
    check.tick().await;
    loop {
        tokio::select! {
            _ = fwd.cancel.cancelled() => break,
            _ = check.tick() => {
                match job_view(&s, job).await {
                    Ok(v) if finished(v.state) => {
                        tracing::info!(%job, state = v.state.as_str(), "service ended: closing its local port");
                        break;
                    }
                    Ok(v) => *fwd.holder.lock() = v.lease_holder.map(|h| (h, Instant::now())),
                    // Not signed in any more, or the job is gone.
                    Err(TunnelError::Control(ControlError::Api { status: 401 | 403 | 404, .. })) => break,
                    Err(_) => {}
                }
            }
            a = listener.accept() => {
                let Ok((tcp, _)) = a else { continue };
                fwd.connections.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                let (s, fwd) = (s.clone(), fwd.clone());
                tokio::spawn(async move {
                    let r = tokio::select! {
                        _ = fwd.cancel.cancelled() => Ok(()),
                        r = carry(&s, job, &fwd, tcp) => r,
                    };
                    if let Err(e) = r {
                        tracing::debug!(%job, error = %e, "service connection failed");
                        *fwd.last_error.lock() = Some(e);
                    }
                });
            }
        }
    }
    fwd.cancel.cancel();
    let mut map = s.tunnels.forwards.lock();
    if map.get(&job).is_some_and(|f| Arc::ptr_eq(f, &fwd)) {
        map.remove(&job);
    }
}

/// Where the job runs now (cached for [`HOLDER_FOR`]).
async fn holder(s: &Shared, job: JobId, fwd: &Forward, fresh: bool) -> Result<DeviceId, String> {
    if !fresh
        && let Some((h, at)) = *fwd.holder.lock()
        && at.elapsed() < HOLDER_FOR
    {
        return Ok(h);
    }
    let v = job_view(s, job).await.map_err(|e| e.to_string())?;
    if finished(v.state) {
        fwd.cancel.cancel();
        return Err(format!("the service has ended ({})", v.state.as_str()));
    }
    let h = v
        .lease_holder
        .ok_or_else(|| "the service is not running yet".to_string())?;
    *fwd.holder.lock() = Some((h, Instant::now()));
    Ok(h)
}

/// One local connection: carry it to the service.
async fn carry(s: &Shared, job: JobId, fwd: &Forward, tcp: TcpStream) -> Result<(), String> {
    let _ = tcp.set_nodelay(true);
    let h = holder(s, job, fwd, false).await?;
    let target = match connect(s, job, h, false).await {
        Ok(t) => t,
        Err(first) => {
            // It may have moved since: ask where it runs now.
            let now = holder(s, job, fwd, true).await?;
            if now == h {
                return Err(first);
            }
            connect(s, job, now, false).await?
        }
    };
    *fwd.last_error.lock() = None;
    let (r, w) = tcp.into_split();
    match target {
        Target::Local(conn) => {
            bridge(r, w, conn, Until::ServerEnds)
                .await
                .map_err(|e| e.to_string())?;
        }
        Target::Peer(send, recv) => pipe(r, w, send, recv).await,
    }
    Ok(())
}

pub(crate) enum Target {
    Local(PortConnection),
    Peer(quinn::SendStream, quinn::RecvStream),
}

/// Reach the service's port on `holder` (or check that it accepts connections: `probe`).
pub(crate) async fn connect(
    s: &Shared,
    job: JobId,
    holder: DeviceId,
    probe: bool,
) -> Result<Target, String> {
    let me = s.control.read().device_id;
    if me == Some(holder) {
        let (cid, port) = crate::executor::service_target(s, job)
            .ok_or_else(|| "the service is not running on this computer".to_string())?;
        // Running it here does not make it this computer's: another member's service follows
        // the same rule as from any other computer.
        if !may_connect(s, job, holder).await?.0 {
            return Err(DENIED.into());
        }
        let sandbox = s.executor.sandbox().ok_or("the sandbox is unavailable")?;
        return sandbox
            .connect_port(&cid, port, probe)
            .await
            .map(Target::Local)
            .map_err(relay_message);
    }
    let fabric = s
        .fabric
        .read()
        .clone()
        .ok_or("the peer network is not running")?;
    if !fabric.is_connected(holder) {
        let name = s.peer_names.read().get(&holder).cloned();
        return Err(format!(
            "not connected to {} (the computer running the service)",
            name.as_deref().unwrap_or("the computer")
        ));
    }
    let open = async {
        let (mut send, mut recv, id) = fabric
            .open(holder, Channel::Tunnel, nc_transport::priority::DISPATCH)
            .await
            .map_err(|e| e.to_string())?;
        let req = Envelope {
            request_id: id,
            body: Some(envelope::Body::TunnelOpen(v1::TunnelOpen {
                job_id: job.to_string(),
                probe,
            })),
        };
        write_msg(&mut send, &req)
            .await
            .map_err(|e| e.to_string())?;
        let reply: Envelope = read_msg(&mut recv).await.map_err(|e| e.to_string())?;
        match reply.body {
            Some(envelope::Body::TunnelReady(_)) => Ok((send, recv)),
            Some(envelope::Body::Error(e)) => Err(match e.code.as_str() {
                "DENIED" => DENIED.to_string(),
                "NOT_HERE" => "the service is not running there any more".to_string(),
                "UNSUPPORTED" => {
                    "the computer running the service has an older app version".to_string()
                }
                _ => e.message,
            }),
            _ => Err("unexpected answer from the computer running the service".to_string()),
        }
    };
    let (send, recv) = tokio::time::timeout(OPEN_TIMEOUT, open)
        .await
        .map_err(|_| "the computer running the service did not answer".to_string())??;
    Ok(Target::Peer(send, recv))
}

pub(crate) fn relay_message(e: RelayError) -> String {
    match e {
        RelayError::NotReady(r) => format!("the service is not accepting connections yet ({r})"),
        RelayError::Exec(e) => format!("could not reach the service's sandbox: {e}"),
    }
}

/// Copy a local connection to and from a fabric stream. The service's side ending ends it.
pub(crate) async fn pipe(
    mut r: impl AsyncRead + Unpin,
    mut w: impl AsyncWrite + Unpin,
    mut send: quinn::SendStream,
    mut recv: quinn::RecvStream,
) {
    let up = async {
        let _ = tokio::io::copy(&mut r, &mut send).await;
        let _ = send.finish();
    };
    let down = async {
        let _ = tokio::io::copy(&mut recv, &mut w).await;
        let _ = w.shutdown().await;
    };
    tokio::pin!(up);
    tokio::pin!(down);
    let mut up_done = false;
    loop {
        tokio::select! {
            _ = &mut up, if !up_done => up_done = true,
            _ = &mut down => break,
        }
    }
}

/// Serves the peer fabric: tunnels to services here, everything else to the transfer server.
pub struct PeerHandler {
    pub transfer: nc_transfer::TransferServer,
    pub state: Weak<crate::state::AppState>,
}

#[async_trait]
impl StreamHandler for PeerHandler {
    async fn handle(
        &self,
        peer: DeviceId,
        hello: StreamHello,
        send: quinn::SendStream,
        recv: quinn::RecvStream,
    ) {
        if hello.channel() != Channel::Tunnel {
            return self.transfer.handle(peer, hello, send, recv).await;
        }
        let Some(s) = self.state.upgrade() else {
            return;
        };
        serve(&s, peer, send, recv).await;
    }
}

fn error(request_id: u64, code: &str, message: impl Into<String>) -> Envelope {
    Envelope {
        request_id,
        body: Some(envelope::Body::Error(v1::ErrorReply {
            code: code.into(),
            message: message.into(),
        })),
    }
}

async fn serve(
    s: &Shared,
    peer: DeviceId,
    mut send: quinn::SendStream,
    mut recv: quinn::RecvStream,
) {
    let Ok(req) = read_msg::<_, Envelope>(&mut recv).await else {
        return;
    };
    let id = req.request_id;
    let Some(_place) = s.tunnels.admit(peer) else {
        let many = format!(
            "too many connections to services on that computer (at most {MAX_FROM_PEER}): close some first"
        );
        let _ = write_msg(&mut send, &error(id, "BUSY", many)).await;
        let _ = send.finish();
        return;
    };
    let reply = match open_here(s, peer, req).await {
        Ok((job, conn, probe)) => {
            // A helper that is gone must not keep its training waiting.
            let until = match crate::executor::is_team(s, job) {
                true => Until::EitherEnds,
                false => Until::ServerEnds,
            };
            let ready = Envelope {
                request_id: id,
                body: Some(envelope::Body::TunnelReady(v1::TunnelReady {})),
            };
            if write_msg(&mut send, &ready).await.is_err() || probe {
                let _ = send.finish();
                return;
            }
            tokio::select! {
                r = bridge(recv, send, conn, until) => {
                    if let Err(e) = r {
                        tracing::debug!(%peer, error = %e, "service tunnel ended with error");
                    }
                }
                () = withdrawn(s, job, peer) => {
                    tracing::info!(%job, %peer, "access to the service withdrawn: connection closed");
                    let _ = s
                        .db
                        .audit("service.cut", serde_json::json!({ "job": job, "peer": peer }))
                        .await;
                }
            }
            return;
        }
        Err((code, message)) => error(id, code, message),
    };
    let _ = write_msg(&mut send, &reply).await;
    let _ = send.finish();
}

/// Resolves once `peer` may no longer connect to `job` (asked again every [`RECHECK_EVERY`]).
/// While the group host cannot be reached, the connection, allowed when it opened, stays.
async fn withdrawn(s: &Shared, job: JobId, peer: DeviceId) {
    loop {
        tokio::time::sleep(RECHECK_EVERY).await;
        if let Ok((false, _)) = may_connect(s, job, peer).await {
            return;
        }
    }
}

async fn open_here(
    s: &Shared,
    peer: DeviceId,
    req: Envelope,
) -> Result<(JobId, PortConnection, bool), (&'static str, String)> {
    let Some(envelope::Body::TunnelOpen(open)) = req.body else {
        return Err(("BAD_REQUEST", "expected TunnelOpen".into()));
    };
    let job = open
        .job_id
        .parse::<uuid::Uuid>()
        .map(JobId)
        .map_err(|_| ("BAD_REQUEST", "invalid job id".to_string()))?;
    let (cid, port) = crate::executor::service_target(s, job).ok_or((
        "NOT_HERE",
        "this computer does not run that service".to_string(),
    ))?;
    match may_connect(s, job, peer).await {
        Ok((true, Some(p))) if p == port => {}
        Ok((true, _)) => return Err(("NOT_HERE", "the service's port changed".into())),
        Ok((false, _)) => {
            let _ =
                s.db.audit(
                    "service.denied",
                    serde_json::json!({ "job": job, "peer": peer }),
                )
                .await;
            return Err(("DENIED", DENIED.into()));
        }
        Err(e) => return Err(("UNAVAILABLE", format!("could not check access: {e}"))),
    }
    let sandbox = s
        .executor
        .sandbox()
        .ok_or(("UNAVAILABLE", "the sandbox is unavailable".to_string()))?;
    let conn = sandbox
        .connect_port(&cid, port, open.probe)
        .await
        .map_err(|e| match e {
            RelayError::NotReady(r) => (
                "NOT_READY",
                format!("the service is not accepting connections yet ({r})"),
            ),
            RelayError::Exec(e) => ("UNAVAILABLE", e.to_string()),
        })?;
    Ok((job, conn, open.probe))
}

/// Ask the control plane whether `peer` may connect to `job` (which this device runs).
async fn may_connect(
    s: &Shared,
    job: JobId,
    peer: DeviceId,
) -> Result<(bool, Option<u16>), String> {
    if let Some((ok, port, at)) = s.tunnels.access.lock().get(&(job, peer)).copied()
        && at.elapsed() < if ok { ALLOWED_FOR } else { DENIED_FOR }
    {
        return Ok((ok, port));
    }
    let http = control::client_with_timeout(s, Duration::from_secs(10));
    let (base, _, token) = control::device_ctx(s, &http)
        .await
        .map_err(|e| e.to_string())?;
    let r = http
        .get(format!("{base}/v1/jobs/{job}/service/peers/{peer}"))
        .bearer_auth(token)
        .send()
        .await
        .map_err(|e| e.to_string())?;
    let a: ServiceAccess = control::decode(r).await.map_err(|e| e.to_string())?;
    let mut cache = s.tunnels.access.lock();
    cache.retain(|_, (ok, _, at)| at.elapsed() < if *ok { ALLOWED_FOR } else { DENIED_FOR });
    cache.insert((job, peer), (a.allowed, a.port, Instant::now()));
    Ok((a.allowed, a.port))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_computer_cannot_take_every_connection() {
        let t = Tunnels::default();
        let (a, b) = (DeviceId::new(), DeviceId::new());
        let mut held: Vec<_> = (0..MAX_FROM_PEER).map(|_| t.admit(a).unwrap()).collect();
        assert!(t.admit(a).is_none());
        assert!(t.admit(b).is_some(), "others are not affected");
        held.pop();
        assert!(t.admit(a).is_some(), "a closed connection makes room");
        drop(held);
        let _ = t.admit(b);
        assert!(!t.served.lock().contains_key(&a), "nothing is kept for it");
    }
}
