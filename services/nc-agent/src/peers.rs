//! Peer fabric lifecycle: start the QUIC endpoint once the device has an id, advertise
//! candidates in heartbeats, pin exactly the peers the control plane authorizes, keep
//! connections up (lower DeviceId dials), and measure links (bandwidth probes).
//!
//! Reaching peers behind NATs (ADR-0014), in order of preference:
//! 1. **Direct**: host candidates and the server-reflexive candidate learned by STUN from
//!    the fabric's own socket. The dialer (lower id) sends QUIC Initials; the other side
//!    sends punch datagrams to the dialer's candidates so its NAT lets them in.
//! 2. **Relay**: after `RELAY_AFTER` without a connection, if the control plane offered a
//!    ticket and this device's owner allows relaying, both sides bind a relay session and
//!    connect through it. TLS stays end-to-end and pinned; the relay forwards ciphertext.

use crate::state::Shared;
use nc_api::control::{LinkReport, PeerView};
use nc_core::DeviceId;
use nc_core::net::LinkEstimate;
use nc_identity::Fingerprint;
use nc_transport::RelayTicket;
use nc_transport::{Fabric, PeerInfo};
use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;
use std::time::Instant;
use tokio_util::sync::CancellationToken;

/// Start the fabric if registered and not yet running.
fn ensure_fabric(s: &Shared, device_id: DeviceId) -> anyhow::Result<Option<Arc<Fabric>>> {
    let control = s.control.read();
    if control.device_id != Some(device_id) {
        return Ok(None);
    }
    let mut slot = s.fabric.write();
    if let Some(f) = slot.clone() {
        return Ok(Some(f));
    }
    let bind: SocketAddr = s.config.quic_bind.parse()?;
    let fabric = Fabric::bind(s.identity.clone(), device_id, bind)?;
    fabric.spawn_accept(Arc::new(crate::tunnel::PeerHandler {
        transfer: nc_transfer::TransferServer::new(s.cas.clone())
            .with_upload_limiter(s.upload.clone())
            .with_images(Arc::new(crate::images::Provider(Arc::downgrade(s)))),
        state: Arc::downgrade(s),
    }));
    tracing::info!(addr = %fabric.local_addr()?, "peer fabric listening (QUIC)");
    *slot = Some(fabric.clone());
    Ok(Some(fabric))
}

/// Without a direct connection for this long, fall back to the relay.
pub const RELAY_AFTER: Duration = Duration::from_secs(8);
/// Minimum time between relay attempts for one peer.
pub const RELAY_RETRY: Duration = Duration::from_secs(20);
/// Refresh the server-reflexive address this often (NAT mappings change).
pub const STUN_EVERY: Duration = Duration::from_secs(300);
/// While a peer is reached through the relay, look for a direct path this often.
pub const UPGRADE_EVERY: Duration = Duration::from_secs(60);

#[derive(Debug, Default)]
pub struct Reach {
    /// This socket's address as the STUN server saw it.
    pub srflx: Option<SocketAddr>,
    last_stun: Option<Instant>,
    down_since: HashMap<DeviceId, Instant>,
    relay_attempt: HashMap<DeviceId, Instant>,
    upgrade_attempt: HashMap<DeviceId, Instant>,
}

/// QUIC candidates to advertise: the bound address if specific, otherwise this machine's
/// non-loopback IPv4 interface addresses (private ranges first), plus the server-reflexive
/// address from STUN.
pub fn candidates(s: &Shared) -> Vec<String> {
    let mut c = host_candidates(s);
    if let Some(x) = s.reach.lock().srflx.map(|a| a.to_string())
        && !c.contains(&x)
    {
        c.push(x);
    }
    c
}

fn host_candidates(s: &Shared) -> Vec<String> {
    let Some(f) = s.fabric.read().clone() else {
        return Vec::new();
    };
    let Ok(local) = f.local_addr() else {
        return Vec::new();
    };
    if !local.ip().is_unspecified() {
        return vec![local.to_string()];
    }
    let nets = sysinfo::Networks::new_with_refreshed_list();
    let mut ips: Vec<IpAddr> = nets
        .values()
        .flat_map(|d| d.ip_networks().iter().map(|n| n.addr))
        .filter(|ip| match ip {
            IpAddr::V4(v4) => !v4.is_loopback() && !v4.is_link_local() && !v4.is_unspecified(),
            IpAddr::V6(_) => false,
        })
        .collect();
    ips.sort_by_key(|ip| match ip {
        IpAddr::V4(v4) if v4.is_private() => 0,
        _ => 1,
    });
    ips.dedup();
    ips.into_iter()
        .take(4)
        .map(|ip| SocketAddr::new(ip, local.port()).to_string())
        .collect()
}

async fn resolve(addr: &str) -> Option<SocketAddr> {
    if let Ok(a) = addr.parse() {
        return Some(a);
    }
    tokio::net::lookup_host(addr)
        .await
        .ok()?
        .find(SocketAddr::is_ipv4)
}

/// Time for another direct-path attempt to a relayed peer (records the attempt).
fn upgrade_due(s: &Shared, id: DeviceId) -> bool {
    let mut r = s.reach.lock();
    let due = r
        .upgrade_attempt
        .get(&id)
        .is_none_or(|t| t.elapsed() >= UPGRADE_EVERY);
    if due {
        r.upgrade_attempt.insert(id, Instant::now());
    }
    due
}

/// Apply the authorized peer list (and STUN servers) from a heartbeat response.
pub fn apply(s: &Shared, device_id: DeviceId, peers: &[PeerView], stun: &[String]) {
    let Ok(Some(fabric)) = ensure_fabric(s, device_id) else {
        return;
    };
    // Server-reflexive candidate, refreshed every STUN_EVERY.
    if let Some(server) = stun.first().cloned() {
        let due = {
            let mut r = s.reach.lock();
            let due = r.last_stun.is_none_or(|t| t.elapsed() >= STUN_EVERY);
            if due {
                r.last_stun = Some(Instant::now());
            }
            due
        };
        if due {
            let (s2, f) = (s.clone(), fabric.clone());
            tokio::spawn(async move {
                let Some(addr) = resolve(&server).await else {
                    return;
                };
                match f.stun(addr).await {
                    Ok(mapped) => {
                        tracing::info!(%mapped, "server-reflexive address (STUN)");
                        s2.reach.lock().srflx = Some(mapped);
                    }
                    Err(e) => tracing::debug!(error = %e, "STUN query failed"),
                }
            });
        }
    }
    let offered: Vec<(PeerInfo, String)> = peers
        .iter()
        .filter_map(|p| {
            Some((
                PeerInfo {
                    device_id: p.device_id,
                    fingerprint: Fingerprint::from_hex(&p.fingerprint).ok()?,
                    candidates: p.candidates.iter().filter_map(|c| c.parse().ok()).collect(),
                },
                p.name.clone(),
            ))
        })
        .collect();
    // Only keys this device trusts are pinned (first use, or verified by the owner).
    let strict = s.policy.read().network.require_verified_peers;
    let decision = s.trust.lock().decide(&offered, strict, chrono::Utc::now());
    for (id, name, pinned, new) in &decision.key_changes {
        s.notify(
            nc_core::health::Severity::Critical,
            format!(
                "the control plane offered a different key for {name}: not connecting. Compare safety codes with that device (Security) before accepting it."
            ),
        );
        s.db.audit_blocking(
            "peer.key_changed",
            serde_json::json!({ "device": id, "name": name, "pinned": pinned, "offered": new }),
        );
    }
    for (id, k) in decision.first_seen {
        let db = s.db.clone();
        s.runtime.spawn(async move {
            if let Err(e) = db.save_known_peer(id, &k).await {
                tracing::error!(error = %e, "could not persist a pinned peer key");
            }
        });
    }
    let infos = decision.allowed;
    fabric.set_peers(&infos);
    *s.peer_names.write() = peers
        .iter()
        .map(|p| (p.device_id, p.name.clone()))
        .collect();
    let tickets: HashMap<DeviceId, _> = peers
        .iter()
        .filter_map(|p| p.relay.clone().map(|t| (p.device_id, t)))
        .collect();
    let allow_relay = s.policy.read().network.allow_relay;
    for info in infos {
        let id = info.device_id;
        if fabric.is_connected(id) {
            s.reach.lock().down_since.remove(&id);
            // Relayed: keep looking for a direct path (a NAT mapping opened, a peer moved).
            if fabric.relay_path(id).is_some() && !s.force_relay && !info.candidates.is_empty() {
                if !fabric.should_dial(id) {
                    fabric.punch(&info.candidates);
                } else if upgrade_due(s, id) {
                    let (f, info) = (fabric.clone(), info.clone());
                    tokio::spawn(async move {
                        match f.try_direct(&info).await {
                            Ok(true) => {
                                tracing::info!(peer = %id, "relay no longer needed: direct path")
                            }
                            Ok(false) => tracing::debug!(peer = %id, "still no direct path"),
                            Err(e) => {
                                tracing::debug!(peer = %id, error = %e, "direct path attempt failed")
                            }
                        }
                    });
                }
            }
            continue;
        }
        let down_for = s
            .reach
            .lock()
            .down_since
            .entry(id)
            .or_insert_with(Instant::now)
            .elapsed();
        if !s.force_relay && !info.candidates.is_empty() {
            if fabric.should_dial(id) {
                let (f, info) = (fabric.clone(), info.clone());
                tokio::spawn(async move {
                    if let Err(e) = f.connect(&info).await {
                        tracing::debug!(peer = %info.device_id, error = %e, "peer dial failed; will retry");
                    }
                });
            } else {
                // Open our NAT for the dialer's Initials (no-op on open networks).
                fabric.punch(&info.candidates);
            }
        }
        let Some(t) = tickets.get(&id).cloned() else {
            continue;
        };
        if !allow_relay || !(s.force_relay || down_for >= RELAY_AFTER) {
            continue;
        }
        {
            let mut r = s.reach.lock();
            if r.relay_attempt
                .get(&id)
                .is_some_and(|at| at.elapsed() < RELAY_RETRY)
            {
                continue;
            }
            r.relay_attempt.insert(id, Instant::now());
        }
        let f = fabric.clone();
        tokio::spawn(async move {
            let Some(relay) = resolve(&t.addr).await else {
                tracing::warn!(addr = %t.addr, "relay address does not resolve");
                return;
            };
            let ticket = RelayTicket {
                relay,
                token: t.token,
            };
            match f
                .connect_relayed(&info, &ticket, Duration::from_secs(15))
                .await
            {
                Ok(()) => tracing::info!(peer = %id, %relay, "peer connected through relay"),
                Err(e) => {
                    tracing::debug!(peer = %id, error = %e, "relay connection failed; will retry")
                }
            }
        });
    }
}

/// How often to look for a change of this computer's network address.
pub const NETWORK_CHECK_EVERY: Duration = Duration::from_secs(2);
/// After a network change, a peer must answer a ping within this long to keep its connection.
pub const NETWORK_RECHECK_DEADLINE: Duration = Duration::from_secs(2);

/// Bytes per bandwidth probe. Small enough to cost little (4 MiB per peer per 15 min),
/// large enough that the result reflects bandwidth rather than round-trip time.
pub const PROBE_BYTES: u32 = 4 << 20;
/// Re-measure each link this often.
pub const PROBE_EVERY: Duration = Duration::from_secs(15 * 60);

/// Background: start the fabric once the device is registered, then measure links. Probes
/// run one at a time, only while this device shares compute (it is then a possible
/// destination), at artifact priority, and the serving side rate-limits them.
pub async fn maintain(s: Shared, cancel: CancellationToken) {
    let mut tick = tokio::time::interval(Duration::from_secs(5));
    let mut net_tick = tokio::time::interval(NETWORK_CHECK_EVERY);
    let mut network = crate::host::lan_address();
    let mut probed: HashMap<DeviceId, Instant> = HashMap::new();
    loop {
        tokio::select! {
            _ = cancel.cancelled() => break,
            _ = tick.tick() => {}
            _ = net_tick.tick() => {
                // Network changed (other Wi-Fi, cable, new address): drop the connections that
                // died with the old path and dial again now, not after the idle timeout.
                let now = crate::host::lan_address();
                if now != network {
                    tracing::info!(from = ?network, to = ?now, "network changed");
                    network = now;
                    // The public address STUN reported belonged to the old network.
                    {
                        let mut r = s.reach.lock();
                        r.srflx = None;
                        r.last_stun = None; // ask STUN again on the next sync
                    }
                    if let Some(f) = s.fabric.read().clone() {
                        let hb = s.clone();
                        tokio::spawn(async move {
                            f.recheck_after_network_change(NETWORK_RECHECK_DEADLINE).await;
                            // Publish the new candidates and get the peer list to dial again.
                            hb.heartbeat_now.notify_one();
                        });
                    }
                }
                continue;
            }
        }
        let device_id = s.control.read().device_id;
        let Some(device_id) = device_id else { continue };
        let fabric = match ensure_fabric(&s, device_id) {
            Ok(Some(f)) => f,
            Ok(None) => continue,
            Err(e) => {
                tracing::error!(error = %e, bind = %s.config.quic_bind, "cannot start peer fabric");
                break;
            }
        };
        if !s.policy.read().enabled {
            continue;
        }
        let due = fabric.snapshot().into_iter().find(|p| {
            p.connected
                && p.stats.connected_for_s.is_some_and(|c| c >= 2.0)
                && probed
                    .get(&p.device_id)
                    .is_none_or(|t| t.elapsed() >= PROBE_EVERY)
        });
        if let Some(p) = due {
            probed.insert(p.device_id, Instant::now());
            match nc_transfer::probe(&fabric, p.device_id, PROBE_BYTES).await {
                Ok(r) => {
                    tracing::info!(peer = %p.device_id, mbps = format!("{:.0}", r.mbps), ms = format!("{:.0}", r.ms), "link probe")
                }
                Err(e) => tracing::debug!(peer = %p.device_id, error = %e, "link probe skipped"),
            }
        }
    }
}

/// Measured links from connected peers to this device, for heartbeats.
pub fn link_reports(s: &Shared) -> Vec<LinkReport> {
    let Some(f) = s.fabric.read().clone() else {
        return Vec::new();
    };
    f.snapshot()
        .into_iter()
        .filter(|p| p.connected)
        .filter_map(|p| {
            let st = &p.stats;
            let rtt = st.rtt_p50_ms.or(st.quic_rtt_ms)?;
            Some(LinkReport {
                peer: p.device_id,
                link: LinkEstimate {
                    rtt_ms: rtt,
                    rtt_p95_ms: st.rtt_p95_ms.unwrap_or(rtt),
                    jitter_ms: st.jitter_ms.unwrap_or(0.0),
                    loss: st.loss.unwrap_or(0.0),
                    throughput_mbps: st.throughput_mbps,
                    relayed: p.relayed,
                    age_s: st.last_sample_age_s.unwrap_or(0.0),
                },
            })
        })
        .collect()
}
