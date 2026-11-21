//! Peer fabric lifecycle: start the QUIC endpoint once the device has an id, advertise
//! candidates in heartbeats, pin exactly the peers the control plane authorizes, and keep
//! connections up (lower DeviceId dials).

use crate::state::Shared;
use nc_api::control::PeerView;
use nc_identity::Fingerprint;
use nc_transport::{Fabric, PeerInfo};
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;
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
    fabric.spawn_accept(Arc::new(crate::transfer::TransferServer {
        cas: s.cas.clone(),
    }));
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

/// Background: start the fabric as soon as the device is registered.
pub async fn maintain(s: Shared, cancel: CancellationToken) {
    let mut tick = tokio::time::interval(Duration::from_secs(2));
    loop {
        tokio::select! {
            _ = cancel.cancelled() => break,
            _ = tick.tick() => {}
        }
        match ensure_fabric(&s) {
            Ok(Some(_)) => break, // running; heartbeats drive peer updates from here on
            Ok(None) => {}
            Err(e) => {
                tracing::error!(error = %e, bind = %s.config.quic_bind, "cannot start peer fabric");
                break;
            }
        }
    }
}
