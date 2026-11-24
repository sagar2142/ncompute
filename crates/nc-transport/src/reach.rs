//! Reachability over the fabric's own UDP socket: STUN address discovery, hole punching, and
//! relay sessions (ADR-0014). Everything here sends raw datagrams through the demux socket,
//! so NATs see the same mapping the QUIC connection will use.

use crate::demux::{DemuxSocket, PUNCH_MAGIC, SideDatagram};
use crate::{Fabric, PeerInfo, TransportError};
use nc_core::DeviceId;
use nc_relay::control::{self, Msg};
use nc_relay::stun;
use parking_lot::Mutex;
use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;
use tokio::sync::{mpsc, oneshot};

/// Re-send BIND this often while a connection runs through the relay (NAT rebinding,
/// relay restarts).
pub const REBIND_EVERY: Duration = Duration::from_secs(15);

#[derive(Default)]
pub(crate) struct SideState {
    stun: Mutex<HashMap<stun::TransactionId, oneshot::Sender<SocketAddr>>>,
    relay: Mutex<HashMap<u64, oneshot::Sender<Msg>>>,
    next_id: AtomicU64,
    pub(crate) punches_received: AtomicU64,
}

/// Route diverted datagrams to whoever is waiting for them.
pub(crate) fn spawn_dispatch(state: Arc<SideState>, mut rx: mpsc::Receiver<SideDatagram>) {
    tokio::spawn(async move {
        while let Some(d) = rx.recv().await {
            if d.data.first() == Some(&PUNCH_MAGIC) {
                state.punches_received.fetch_add(1, Ordering::Relaxed);
            } else if let Some((txid, addr)) = stun::parse_binding_response(&d.data) {
                if let Some(tx) = state.stun.lock().remove(&txid) {
                    let _ = tx.send(addr);
                }
            } else if let Some((id, msg)) = control::decode(&d.data) {
                if let Some(tx) = state.relay.lock().remove(&id) {
                    let _ = tx.send(msg);
                }
            }
        }
    });
}

/// A device's way through a relay to one peer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RelayTicket {
    /// The relay's main address (STUN + allocation).
    pub relay: SocketAddr,
    /// Signed ticket from the control plane for this (pair, holder).
    pub token: String,
}

async fn ask_relay(
    demux: &DemuxSocket,
    side: &SideState,
    to: SocketAddr,
    msg: &Msg,
) -> Result<Msg, TransportError> {
    // UDP: retry a few times.
    for _ in 0..4 {
        let id = side.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        side.relay.lock().insert(id, tx);
        let _ = demux.send_raw(to, &control::encode(id, msg));
        let r = tokio::time::timeout(Duration::from_millis(700), rx).await;
        side.relay.lock().remove(&id);
        if let Ok(Ok(reply)) = r {
            return match reply {
                Msg::Error { reason } => Err(TransportError::Side(format!("relay: {reason}"))),
                other => Ok(other),
            };
        }
    }
    Err(TransportError::Timeout)
}

impl Fabric {
    /// Server-reflexive address of this fabric's socket, as seen by a STUN server.
    pub async fn stun(&self, server: SocketAddr) -> Result<SocketAddr, TransportError> {
        for _ in 0..3 {
            let txid: stun::TransactionId = rand::random();
            let (tx, rx) = oneshot::channel();
            self.side.stun.lock().insert(txid, tx);
            let _ = self.demux.send_raw(server, &stun::binding_request(&txid));
            let r = tokio::time::timeout(Duration::from_millis(700), rx).await;
            self.side.stun.lock().remove(&txid);
            if let Ok(Ok(addr)) = r {
                return Ok(addr);
            }
        }
        Err(TransportError::Timeout)
    }

    /// Send hole-punch datagrams to a peer's candidates, so this device's NAT lets the
    /// peer's QUIC packets in. Receivers ignore them.
    pub fn punch(&self, targets: &[SocketAddr]) {
        let pkt = [PUNCH_MAGIC, b'N', b'C', b'P'];
        for t in targets {
            let _ = self.demux.send_raw(*t, &pkt);
        }
    }

    /// Punch datagrams received so far (diagnostics).
    pub fn punches_received(&self) -> u64 {
        self.side.punches_received.load(Ordering::Relaxed)
    }

    /// Open (or join) the relay session for this peer and bind this side of it. Returns the
    /// session address both devices then use as each other's address.
    pub async fn relay_bind(&self, ticket: &RelayTicket) -> Result<SocketAddr, TransportError> {
        let port = match ask_relay(
            &self.demux,
            &self.side,
            ticket.relay,
            &Msg::Allocate {
                ticket: ticket.token.clone(),
            },
        )
        .await?
        {
            Msg::Allocated { port } => port,
            _ => return Err(TransportError::Protocol),
        };
        let session = SocketAddr::new(ticket.relay.ip(), port);
        match ask_relay(
            &self.demux,
            &self.side,
            session,
            &Msg::Bind {
                ticket: ticket.token.clone(),
            },
        )
        .await?
        {
            Msg::Bound => Ok(session),
            _ => Err(TransportError::Protocol),
        }
    }

    /// Connect to `peer` through the relay: bind this side, then the dialer (lower id) dials
    /// the session address while the other side waits for the inbound connection. TLS is
    /// end-to-end and pinned as on a direct path; the relay only forwards ciphertext. While
    /// the relayed connection lives, this side re-binds every `REBIND_EVERY`.
    pub async fn connect_relayed(
        self: &Arc<Self>,
        peer: &PeerInfo,
        ticket: &RelayTicket,
        wait: Duration,
    ) -> Result<(), TransportError> {
        if self.is_connected(peer.device_id) {
            return Ok(());
        }
        let session = self.relay_bind(ticket).await?;
        self.relay_paths.write().insert(peer.device_id, session);
        let deadline = tokio::time::Instant::now() + wait;
        if self.should_dial(peer.device_id) {
            // The other side may bind a little later: retry until the deadline.
            let via = PeerInfo {
                candidates: vec![session],
                ..peer.clone()
            };
            loop {
                match self.connect(&via).await {
                    Ok(()) if self.is_connected(peer.device_id) => break,
                    _ if tokio::time::Instant::now() >= deadline => {
                        return Err(TransportError::Unreachable(peer.device_id));
                    }
                    _ => tokio::time::sleep(Duration::from_millis(500)).await,
                }
            }
        } else {
            while !self.is_connected(peer.device_id) {
                if tokio::time::Instant::now() >= deadline {
                    return Err(TransportError::Unreachable(peer.device_id));
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        }
        // Keep the binding fresh while this peer is reached through the session.
        let me = self.clone();
        let (id, t) = (peer.device_id, ticket.clone());
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(REBIND_EVERY).await;
                if me.cancel.is_cancelled()
                    || me.relay_path(id) != Some(session)
                    || !me.is_connected(id)
                {
                    break;
                }
                let _ = ask_relay(
                    &me.demux,
                    &me.side,
                    session,
                    &Msg::Bind {
                        ticket: t.token.clone(),
                    },
                )
                .await;
            }
        });
        Ok(())
    }

    /// While `peer` is reached through the relay, try its direct candidates once (the dialer
    /// side; the other side keeps punching). On success the direct connection replaces the
    /// relayed one, which closes after [`crate::SUPERSEDED_GRACE`]. Returns whether the
    /// peer is now reached directly.
    pub async fn try_direct(self: &Arc<Self>, peer: &PeerInfo) -> Result<bool, TransportError> {
        let Some(session) = self.relay_path(peer.device_id) else {
            return Ok(self.is_connected(peer.device_id));
        };
        if !self.should_dial(peer.device_id) {
            return Ok(false);
        }
        let direct = PeerInfo {
            candidates: peer
                .candidates
                .iter()
                .copied()
                .filter(|c| *c != session)
                .collect(),
            ..peer.clone()
        };
        if direct.candidates.is_empty() || !self.dialing.lock().insert(peer.device_id) {
            return Ok(false);
        }
        let r = self.dial(&direct).await;
        self.dialing.lock().remove(&peer.device_id);
        match r {
            Ok(()) => {
                tracing::info!(peer = %peer.device_id, addr = ?self.peer_addr(peer.device_id), "relayed peer upgraded to a direct path");
                Ok(true)
            }
            Err(TransportError::Timeout | TransportError::Unreachable(_)) => Ok(false),
            Err(e) => Err(e),
        }
    }

    /// The relay session address used for this peer, if it is reached through a relay.
    pub fn relay_path(&self, peer: DeviceId) -> Option<SocketAddr> {
        let session = self.relay_paths.read().get(&peer).copied()?;
        self.peer_addr(peer)
            .filter(|a| *a == session)
            .map(|_| session)
    }
}
