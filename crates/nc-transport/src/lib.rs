//! QUIC peer fabric (ADR-0006, `docs/architecture/05-network-transport.md`).
//!
//! - One endpoint (one UDP socket) per agent, acting as client and server.
//! - One connection per peer pair, reused for all traffic. The lower `DeviceId` dials.
//! - Mutual TLS 1.3 with pinned device fingerprints ([`tls`]).
//! - Channels map to QUIC streams with send priorities; heartbeats are QUIC datagrams.
//!
//! NAT traversal (STUN candidates, hole punching) and the ciphertext relay are layered on
//! top of `connect` in later milestones. Today peers dial the candidates the control plane
//! returns (LAN, loopback, or publicly reachable addresses).

pub mod demux;
pub mod monitor;
mod reach;
pub mod tls;

pub use reach::{REBIND_EVERY, RelayTicket};

use async_trait::async_trait;
use monitor::{LinkMonitor, LinkStats};
use nc_core::DeviceId;
use nc_identity::{DeviceIdentity, Fingerprint};
use nc_proto::v1::{self, Channel, Envelope, HeartbeatDatagram, StreamHello, envelope};
use nc_proto::{read_msg, write_msg};
use parking_lot::{Mutex, RwLock};
use prost::Message;
use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};
use tls::PinSet;
use tokio_util::sync::CancellationToken;

/// Send priorities per channel (higher is scheduled first).
pub mod priority {
    pub const CONTROL: i32 = 100;
    pub const DISPATCH: i32 = 80;
    pub const TELEMETRY: i32 = 20;
    pub const ARTIFACT: i32 = 10;
    pub const CHECKPOINT: i32 = 5;
    pub const CHECKPOINT_MIGRATION: i32 = 40;
}

#[derive(Debug, thiserror::Error)]
pub enum TransportError {
    #[error("tls: {0}")]
    Tls(#[from] rustls::Error),
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
    #[error("connect: {0}")]
    Connect(#[from] quinn::ConnectError),
    #[error("connection: {0}")]
    Connection(#[from] quinn::ConnectionError),
    #[error("stream write: {0}")]
    Write(#[from] quinn::WriteError),
    #[error("frame: {0}")]
    Frame(#[from] nc_proto::FrameError),
    #[error("peer {0} unreachable on all candidates")]
    Unreachable(DeviceId),
    #[error("peer {0} not connected")]
    NotConnected(DeviceId),
    #[error("unexpected reply")]
    Protocol,
    #[error("timed out")]
    Timeout,
    #[error("{0}")]
    Side(String),
}

/// What the control plane tells us about a peer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PeerInfo {
    pub device_id: DeviceId,
    pub fingerprint: Fingerprint,
    pub candidates: Vec<SocketAddr>,
}

/// Handles inbound streams on non-control channels (dispatch, artifacts, checkpoints).
#[async_trait]
pub trait StreamHandler: Send + Sync + 'static {
    async fn handle(
        &self,
        peer: DeviceId,
        hello: StreamHello,
        send: quinn::SendStream,
        recv: quinn::RecvStream,
    );
}

/// Default handler: refuses every non-control channel with an UNSUPPORTED error.
pub struct RefuseHandler;

#[async_trait]
impl StreamHandler for RefuseHandler {
    async fn handle(
        &self,
        _peer: DeviceId,
        hello: StreamHello,
        mut send: quinn::SendStream,
        _recv: quinn::RecvStream,
    ) {
        let env = Envelope {
            request_id: hello.request_id,
            body: Some(envelope::Body::Error(v1::ErrorReply {
                code: "UNSUPPORTED".into(),
                message: format!(
                    "channel {:?} not served by this agent version",
                    hello.channel()
                ),
            })),
        };
        let _ = write_msg(&mut send, &env).await;
        let _ = send.finish();
    }
}

struct Peer {
    conn: Option<quinn::Connection>,
    info: PeerInfo,
    monitor: LinkMonitor,
    addr: Option<SocketAddr>,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct PeerSnapshot {
    pub device_id: DeviceId,
    pub fingerprint: String,
    pub connected: bool,
    pub remote_addr: Option<String>,
    /// Reached through a relay session (ciphertext forwarded by the relay).
    pub relayed: bool,
    pub stats: LinkStats,
}

pub struct Fabric {
    endpoint: quinn::Endpoint,
    identity: Arc<DeviceIdentity>,
    self_id: DeviceId,
    pins: PinSet,
    peers: RwLock<HashMap<DeviceId, Peer>>,
    dialing: Mutex<std::collections::HashSet<DeviceId>>,
    /// Serves non-control channels on every connection (inbound or dialed).
    handler: RwLock<Arc<dyn StreamHandler>>,
    next_request: AtomicU64,
    epoch: Instant,
    cancel: CancellationToken,
    /// The endpoint's socket, shared with the side channel (STUN, relay, punching).
    demux: Arc<demux::DemuxSocket>,
    side: Arc<reach::SideState>,
    /// Relay session address per peer, when one was set up.
    relay_paths: RwLock<HashMap<DeviceId, SocketAddr>>,
}

impl std::fmt::Debug for Fabric {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Fabric")
            .field("self_id", &self.self_id)
            .finish_non_exhaustive()
    }
}

/// A replaced connection stays open this long for requests already in flight on it.
pub const SUPERSEDED_GRACE: Duration = Duration::from_secs(20);

fn transport_config() -> Arc<quinn::TransportConfig> {
    let mut tc = quinn::TransportConfig::default();
    tc.keep_alive_interval(Some(Duration::from_secs(5)));
    tc.max_idle_timeout(Some(quinn::VarInt::from_u32(30_000).into()));
    tc.datagram_receive_buffer_size(Some(64 * 1024));
    Arc::new(tc)
}

impl Fabric {
    /// Bind the endpoint. `bind` is usually `0.0.0.0:<port>`; tests use loopback.
    pub fn bind(
        identity: Arc<DeviceIdentity>,
        self_id: DeviceId,
        bind: SocketAddr,
    ) -> Result<Arc<Self>, TransportError> {
        let pins: PinSet = Arc::new(RwLock::new(HashMap::new()));
        let crypto = tls::server_config(&identity, pins.clone())?;
        let qcfg = quinn::crypto::rustls::QuicServerConfig::try_from(crypto)
            .map_err(|e| rustls::Error::General(e.to_string()))?;
        let mut server = quinn::ServerConfig::with_crypto(Arc::new(qcfg));
        server.transport_config(transport_config());
        // Own the socket so STUN/relay/punch datagrams share the QUIC port (see `demux`).
        // With the fixed bit never greased, top bits 00 always mean "not QUIC".
        let runtime = quinn::default_runtime()
            .ok_or_else(|| std::io::Error::other("no async runtime for QUIC"))?;
        let sock = runtime.wrap_udp_socket(std::net::UdpSocket::bind(bind)?)?;
        let (demux, side_rx) = demux::DemuxSocket::new(sock);
        let mut ecfg = quinn::EndpointConfig::default();
        ecfg.grease_quic_bit(false);
        let endpoint =
            quinn::Endpoint::new_with_abstract_socket(ecfg, Some(server), demux.clone(), runtime)?;
        let side = Arc::new(reach::SideState::default());
        reach::spawn_dispatch(side.clone(), side_rx);
        Ok(Arc::new(Self {
            endpoint,
            identity,
            self_id,
            pins,
            peers: RwLock::new(HashMap::new()),
            dialing: Mutex::new(Default::default()),
            handler: RwLock::new(Arc::new(RefuseHandler)),
            next_request: AtomicU64::new(1),
            epoch: Instant::now(),
            cancel: CancellationToken::new(),
            demux,
            side,
            relay_paths: RwLock::new(HashMap::new()),
        }))
    }

    /// Remote address of the live connection to `peer`, if any.
    pub fn peer_addr(&self, peer: DeviceId) -> Option<SocketAddr> {
        self.peers
            .read()
            .get(&peer)
            .and_then(|p| p.conn.as_ref())
            .filter(|c| c.close_reason().is_none())
            .map(|c| c.remote_address())
    }

    pub fn local_addr(&self) -> std::io::Result<SocketAddr> {
        self.endpoint.local_addr()
    }

    pub fn self_id(&self) -> DeviceId {
        self.self_id
    }

    /// Replace the set of peers we may talk to. Connections to peers no longer in the set
    /// are closed immediately (revocation / room removal).
    pub fn set_peers(&self, peers: &[PeerInfo]) {
        {
            let mut pins = self.pins.write();
            pins.clear();
            for p in peers {
                pins.insert(p.fingerprint, p.device_id);
            }
        }
        let mut map = self.peers.write();
        map.retain(|id, peer| {
            let keep = peers
                .iter()
                .any(|p| p.device_id == *id && p.fingerprint == peer.info.fingerprint);
            if !keep {
                if let Some(c) = &peer.conn {
                    c.close(quinn::VarInt::from_u32(1), b"peer no longer authorized");
                }
            }
            keep
        });
        for p in peers {
            map.entry(p.device_id)
                .and_modify(|e| e.info = p.clone())
                .or_insert_with(|| Peer {
                    conn: None,
                    info: p.clone(),
                    monitor: LinkMonitor::default(),
                    addr: None,
                });
        }
    }

    /// Whether this side should dial `peer` (lower id dials; avoids duplicate connections).
    pub fn should_dial(&self, peer: DeviceId) -> bool {
        self.self_id < peer
    }

    pub fn is_connected(&self, peer: DeviceId) -> bool {
        self.peers
            .read()
            .get(&peer)
            .and_then(|p| p.conn.as_ref())
            .is_some_and(|c| c.close_reason().is_none())
    }

    /// Dial a peer on its candidates in order; the first successful handshake wins.
    pub async fn connect(self: &Arc<Self>, peer: &PeerInfo) -> Result<(), TransportError> {
        if self.is_connected(peer.device_id) {
            return Ok(());
        }
        if !self.dialing.lock().insert(peer.device_id) {
            return Ok(()); // another dial in flight
        }
        let result = self.dial(peer).await;
        self.dialing.lock().remove(&peer.device_id);
        result
    }

    async fn dial(self: &Arc<Self>, peer: &PeerInfo) -> Result<(), TransportError> {
        let crypto = tls::client_config(&self.identity, peer.fingerprint)?;
        let qcfg = quinn::crypto::rustls::QuicClientConfig::try_from(crypto)
            .map_err(|e| rustls::Error::General(e.to_string()))?;
        let mut cfg = quinn::ClientConfig::new(Arc::new(qcfg));
        cfg.transport_config(transport_config());
        let mut last_err = None;
        for addr in &peer.candidates {
            let connecting = match self.endpoint.connect_with(cfg.clone(), *addr, "nc-device") {
                Ok(c) => c,
                Err(e) => {
                    last_err = Some(TransportError::from(e));
                    continue;
                }
            };
            match tokio::time::timeout(Duration::from_secs(3), connecting).await {
                Ok(Ok(conn)) => {
                    self.register(peer.device_id, conn);
                    return Ok(());
                }
                Ok(Err(e)) => last_err = Some(e.into()),
                Err(_) => last_err = Some(TransportError::Timeout),
            }
        }
        tracing::debug!(peer = %peer.device_id, error = ?last_err, "dial failed");
        Err(last_err.unwrap_or(TransportError::Unreachable(peer.device_id)))
    }

    fn register(self: &Arc<Self>, id: DeviceId, conn: quinn::Connection) {
        let superseded = {
            let mut map = self.peers.write();
            let Some(p) = map.get_mut(&id) else {
                conn.close(quinn::VarInt::from_u32(1), b"unknown peer");
                return;
            };
            if p.conn.is_some() {
                p.monitor.reconnects += 1;
            }
            p.addr = Some(conn.remote_address());
            let old = p.conn.replace(conn.clone());
            p.monitor.connected_since = Some(Instant::now());
            old.filter(|o| o.close_reason().is_none() && o.stable_id() != conn.stable_id())
        };
        // A live connection replaced by a new one (a relayed path upgraded to direct): new
        // streams already use the new connection; give requests on the old one time to finish.
        if let Some(old) = superseded {
            tokio::spawn(async move {
                tokio::time::sleep(SUPERSEDED_GRACE).await;
                old.close(quinn::VarInt::from_u32(0), b"superseded by a new path");
            });
        }
        tracing::info!(peer = %id, addr = %conn.remote_address(), "peer connected");
        let me = self.clone();
        tokio::spawn(async move { me.serve_connection(id, conn).await });
    }

    /// Accept inbound connections until shutdown. `handler` serves non-control channels on
    /// all connections.
    pub fn spawn_accept(
        self: &Arc<Self>,
        handler: Arc<dyn StreamHandler>,
    ) -> tokio::task::JoinHandle<()> {
        *self.handler.write() = handler;
        let me = self.clone();
        tokio::spawn(async move {
            loop {
                let incoming = tokio::select! {
                    _ = me.cancel.cancelled() => break,
                    i = me.endpoint.accept() => match i { Some(i) => i, None => break },
                };
                let me2 = me.clone();
                tokio::spawn(async move {
                    let conn = match incoming.await {
                        Ok(c) => c,
                        Err(e) => {
                            tracing::debug!(error = %e, "inbound handshake failed");
                            return;
                        }
                    };
                    let Some(fp) = tls::peer_fingerprint(&conn) else {
                        return;
                    };
                    let Some(id) = me2.pins.read().get(&fp).copied() else {
                        conn.close(quinn::VarInt::from_u32(1), b"not pinned");
                        return;
                    };
                    me2.register(id, conn);
                });
            }
        })
    }

    async fn serve_connection(self: Arc<Self>, peer: DeviceId, conn: quinn::Connection) {
        let hb = {
            let me = self.clone();
            let conn = conn.clone();
            tokio::spawn(async move { me.heartbeat_loop(peer, conn).await })
        };
        loop {
            tokio::select! {
                _ = self.cancel.cancelled() => break,
                bi = conn.accept_bi() => match bi {
                    Ok((send, mut recv)) => {
                        let me = self.clone();
                        tokio::spawn(async move {
                            let Ok(hello) = read_msg::<_, StreamHello>(&mut recv).await else { return };
                            if hello.channel() == Channel::Control {
                                me.serve_control(peer, send, recv).await;
                            } else {
                                let h = me.handler.read().clone();
                                h.handle(peer, hello, send, recv).await;
                            }
                        });
                    }
                    Err(_) => break,
                },
                d = conn.read_datagram() => match d {
                    Ok(bytes) => self.on_datagram(peer, &conn, &bytes),
                    Err(_) => break,
                },
            }
        }
        hb.abort();
        tracing::info!(%peer, reason = ?conn.close_reason(), "peer connection closed");
        if let Some(p) = self.peers.write().get_mut(&peer) {
            if p.conn
                .as_ref()
                .is_some_and(|c| c.stable_id() == conn.stable_id())
            {
                p.conn = None;
                p.monitor.connected_since = None;
            }
        }
    }

    async fn serve_control(
        &self,
        _peer: DeviceId,
        mut send: quinn::SendStream,
        mut recv: quinn::RecvStream,
    ) {
        let _ = send.set_priority(priority::CONTROL);
        while let Ok(req) = read_msg::<_, Envelope>(&mut recv).await {
            let body = match req.body {
                Some(envelope::Body::Ping(p)) => envelope::Body::Pong(v1::Pong {
                    echo_unix_nanos: p.sent_unix_nanos,
                }),
                _ => envelope::Body::Error(v1::ErrorReply {
                    code: "UNSUPPORTED".into(),
                    message: "unsupported request".into(),
                }),
            };
            if write_msg(
                &mut send,
                &Envelope {
                    request_id: req.request_id,
                    body: Some(body),
                },
            )
            .await
            .is_err()
            {
                break;
            }
        }
    }

    fn on_datagram(&self, peer: DeviceId, conn: &quinn::Connection, bytes: &[u8]) {
        let Ok(hb) = HeartbeatDatagram::decode(bytes) else {
            return;
        };
        if hb.is_echo {
            let now = self.epoch.elapsed().as_nanos() as u64;
            if let Some(rtt) = now.checked_sub(hb.sent_unix_nanos) {
                if let Some(p) = self.peers.write().get_mut(&peer) {
                    p.monitor.heartbeats_echoed += 1;
                    p.monitor.record_rtt(Duration::from_nanos(rtt));
                }
            }
        } else {
            let echo = HeartbeatDatagram {
                seq: hb.seq,
                sent_unix_nanos: hb.sent_unix_nanos,
                is_echo: true,
                echo_seq: hb.seq,
            };
            let _ = conn.send_datagram(echo.encode_to_vec().into());
        }
    }

    async fn heartbeat_loop(&self, peer: DeviceId, conn: quinn::Connection) {
        let mut seq = 0u64;
        let mut tick = tokio::time::interval(Duration::from_secs(2));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tick.tick().await;
            if conn.close_reason().is_some() {
                break;
            }
            seq += 1;
            // Timestamps are on our own monotonic clock; the peer only echoes them.
            let hb = HeartbeatDatagram {
                seq,
                sent_unix_nanos: self.epoch.elapsed().as_nanos() as u64,
                is_echo: false,
                echo_seq: 0,
            };
            if conn.send_datagram(hb.encode_to_vec().into()).is_ok() {
                if let Some(p) = self.peers.write().get_mut(&peer) {
                    p.monitor.heartbeats_sent += 1;
                }
            }
        }
    }

    fn conn(&self, peer: DeviceId) -> Result<quinn::Connection, TransportError> {
        self.peers
            .read()
            .get(&peer)
            .and_then(|p| p.conn.clone())
            .filter(|c| c.close_reason().is_none())
            .ok_or(TransportError::NotConnected(peer))
    }

    /// Open a stream on `channel` with its priority. The first frame is the StreamHello.
    pub async fn open(
        &self,
        peer: DeviceId,
        channel: Channel,
        priority: i32,
    ) -> Result<(quinn::SendStream, quinn::RecvStream, u64), TransportError> {
        let conn = self.conn(peer)?;
        let (mut send, recv) = conn.open_bi().await?;
        let _ = send.set_priority(priority);
        let request_id = self.next_request.fetch_add(1, Ordering::Relaxed);
        let hello = StreamHello {
            channel: channel as i32,
            request_id,
            agent_version: env!("CARGO_PKG_VERSION").into(),
        };
        write_msg(&mut send, &hello).await?;
        Ok((send, recv, request_id))
    }

    /// Request/response ping on the control channel. Returns the measured round trip.
    pub async fn ping(&self, peer: DeviceId) -> Result<Duration, TransportError> {
        let (mut send, mut recv, id) = self.open(peer, Channel::Control, priority::CONTROL).await?;
        let t0 = Instant::now();
        let req = Envelope {
            request_id: id,
            body: Some(envelope::Body::Ping(v1::Ping { sent_unix_nanos: 0 })),
        };
        write_msg(&mut send, &req).await?;
        let resp: Envelope = tokio::time::timeout(Duration::from_secs(5), read_msg(&mut recv))
            .await
            .map_err(|_| TransportError::Timeout)??;
        let _ = send.finish();
        match resp.body {
            Some(envelope::Body::Pong(_)) if resp.request_id == id => Ok(t0.elapsed()),
            _ => Err(TransportError::Protocol),
        }
    }

    /// After this computer's network changed (another Wi-Fi, a cable plugged in, a new
    /// address): ping every connected peer with a short deadline and close the connections
    /// that no longer answer, so they are dialed again at once instead of after the idle
    /// timeout. Connections that still answer keep running, transfers included.
    /// Returns the peers whose connection was closed.
    pub async fn recheck_after_network_change(&self, deadline: Duration) -> Vec<DeviceId> {
        let live: Vec<(DeviceId, quinn::Connection)> = self
            .peers
            .read()
            .iter()
            .filter_map(|(id, p)| {
                p.conn
                    .as_ref()
                    .filter(|c| c.close_reason().is_none())
                    .map(|c| (*id, c.clone()))
            })
            .collect();
        let checks = live.into_iter().map(|(id, conn)| async move {
            let ok = matches!(
                tokio::time::timeout(deadline, self.ping(id)).await,
                Ok(Ok(_))
            );
            (id, conn, ok)
        });
        let mut closed = Vec::new();
        for (id, conn, ok) in futures::future::join_all(checks).await {
            if !ok {
                conn.close(quinn::VarInt::from_u32(0), b"network changed");
                closed.push(id);
            }
        }
        if !closed.is_empty() {
            tracing::info!(
                peers = closed.len(),
                "closed peer connections that stopped answering after a network change"
            );
        }
        closed
    }

    /// Record a completed transfer for throughput estimation.
    pub fn record_transfer(&self, peer: DeviceId, bytes: u64, elapsed: Duration) {
        if let Some(p) = self.peers.write().get_mut(&peer) {
            p.monitor.record_transfer(bytes, elapsed);
        }
    }

    pub fn snapshot(&self) -> Vec<PeerSnapshot> {
        self.peers
            .read()
            .iter()
            .map(|(id, p)| {
                let live = p.conn.as_ref().filter(|c| c.close_reason().is_none());
                PeerSnapshot {
                    device_id: *id,
                    fingerprint: p.info.fingerprint.to_hex(),
                    connected: live.is_some(),
                    remote_addr: p.addr.map(|a| a.to_string()),
                    relayed: live.is_some()
                        && p.addr.is_some()
                        && self.relay_paths.read().get(id).copied() == p.addr,
                    stats: p.monitor.snapshot(live),
                }
            })
            .collect()
    }

    pub async fn shutdown(&self) {
        self.cancel.cancel();
        self.endpoint.close(quinn::VarInt::from_u32(0), b"shutdown");
        self.endpoint.wait_idle().await;
    }
}

#[cfg(test)]
mod tests;
