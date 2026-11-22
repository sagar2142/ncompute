//! Peer fabric lifecycle: start the QUIC endpoint once the device has an id, advertise
//! candidates in heartbeats, pin exactly the peers the control plane authorizes, keep
//! connections up (lower DeviceId dials), and measure links (bandwidth probes).

use crate::state::Shared;
use nc_api::control::{LinkReport, PeerView};
use nc_core::DeviceId;
use nc_core::net::LinkEstimate;
use nc_identity::Fingerprint;
use nc_transport::{Fabric, PeerInfo};
use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;
use std::time::Instant;
use tokio_util::sync::CancellationToken;

/// Start the fabric if registered and not yet running.
fn ensure_fabric(s: &Shared) -> anyhow::Result<Option<Arc<Fabric>>> {
    if let Some(f) = s.fabric.read().clone() {
        return Ok(Some(f));
    }
    let Some(device_id) = s.control.read().device_id else {
        return Ok(None);
    };
    let bind: SocketAddr = s.config.quic_bind.parse()?;
    let fabric = Fabric::bind(s.identity.clone(), device_id, bind)?;
    fabric.spawn_accept(Arc::new(nc_transfer::TransferServer::new(s.cas.clone())));
    tracing::info!(addr = %fabric.local_addr()?, "peer fabric listening (QUIC)");
    *s.fabric.write() = Some(fabric.clone());
    Ok(Some(fabric))
}

/// QUIC candidates to advertise: the bound address if specific, otherwise this machine's
/// non-loopback IPv4 interface addresses (private ranges first).
pub fn candidates(s: &Shared) -> Vec<String> {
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

/// Apply the authorized peer list from a heartbeat response.
pub fn apply(s: &Shared, peers: &[PeerView]) {
    let Ok(Some(fabric)) = ensure_fabric(s) else {
        return;
    };
    let infos: Vec<PeerInfo> = peers
        .iter()
        .filter_map(|p| {
            Some(PeerInfo {
                device_id: p.device_id,
                fingerprint: Fingerprint::from_hex(&p.fingerprint).ok()?,
                candidates: p.candidates.iter().filter_map(|c| c.parse().ok()).collect(),
            })
        })
        .collect();
    fabric.set_peers(&infos);
    *s.peer_names.write() = peers
        .iter()
        .map(|p| (p.device_id, p.name.clone()))
        .collect();
    for info in infos {
        if fabric.should_dial(info.device_id)
            && !fabric.is_connected(info.device_id)
            && !info.candidates.is_empty()
        {
            let f = fabric.clone();
            tokio::spawn(async move {
                if let Err(e) = f.connect(&info).await {
                    tracing::debug!(peer = %info.device_id, error = %e, "peer dial failed; will retry");
                }
            });
        }
    }
}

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
    let mut probed: HashMap<DeviceId, Instant> = HashMap::new();
    loop {
        tokio::select! {
            _ = cancel.cancelled() => break,
            _ = tick.tick() => {}
        }
        let fabric = match ensure_fabric(&s) {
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
                    relayed: false,
                    age_s: st.last_sample_age_s.unwrap_or(0.0),
                },
            })
        })
        .collect()
}
