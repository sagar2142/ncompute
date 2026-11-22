//! Bandwidth probe: how fast does data actually arrive from a peer?

use nc_core::DeviceId;
use nc_proto::v1::{self, Channel, Envelope, envelope};
use nc_proto::{read_msg, write_msg};
use nc_transport::{Fabric, priority};
use serde::Serialize;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Largest probe a holder will send.
pub const MAX_PROBE_BYTES: u32 = 8 * 1024 * 1024;

#[derive(Debug, Clone, Serialize)]
pub struct ProbeResult {
    pub peer: String,
    pub bytes: u64,
    pub ms: f64,
    /// Goodput from the peer to this device. Includes one round trip, so it slightly
    /// underestimates on high-latency links (conservative for scheduling).
    pub mbps: f64,
}

/// Ask `peer` for `bytes` (≤ 8 MiB) at artifact priority and time their arrival. The result
/// also feeds the link monitor, so the scheduler sees it.
pub async fn probe(
    fabric: &Arc<Fabric>,
    peer: DeviceId,
    bytes: u32,
) -> anyhow::Result<ProbeResult> {
    let bytes = bytes.min(MAX_PROBE_BYTES);
    let (mut send, mut recv, id) = fabric
        .open(peer, Channel::Artifact, priority::ARTIFACT)
        .await?;
    let t0 = Instant::now();
    write_msg(
        &mut send,
        &Envelope {
            request_id: id,
            body: Some(envelope::Body::BandwidthProbe(v1::BandwidthProbe { bytes })),
        },
    )
    .await?;
    let _ = send.finish();
    let hdr: Envelope =
        tokio::time::timeout(Duration::from_secs(10), read_msg(&mut recv)).await??;
    let n = match hdr.body {
        Some(envelope::Body::ProbeData(d)) => u64::from(d.bytes.min(bytes)),
        Some(envelope::Body::Error(e)) => anyhow::bail!("{}: {}", e.code, e.message),
        _ => anyhow::bail!("expected ProbeData"),
    };
    let mut buf = vec![0u8; 64 * 1024];
    let mut got = 0u64;
    let deadline = Duration::from_secs(60);
    while got < n {
        let k = tokio::time::timeout(deadline, recv.read(&mut buf))
            .await??
            .ok_or_else(|| anyhow::anyhow!("probe stream ended after {got} of {n} bytes"))?;
        got += k as u64;
    }
    let elapsed = t0.elapsed();
    fabric.record_transfer(peer, got, elapsed);
    let s = elapsed.as_secs_f64().max(1e-6);
    Ok(ProbeResult {
        peer: peer.to_string(),
        bytes: got,
        ms: s * 1000.0,
        mbps: got as f64 * 8.0 / s / 1e6,
    })
}
