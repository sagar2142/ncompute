//! Checkpoint / artifact transfer over the QUIC fabric (`02-protocols.md`, transfer).
//!
//! Pull model: the receiver sends `FetchManifest`; the holder answers `TransferOffer`
//! with the manifest bytes; the receiver verifies the manifest hash, works out which chunks
//! it already has (dedup + resume), sends `TransferWant`, and the holder streams each
//! `ChunkHeader` + stored bytes. The receiver re-verifies every chunk (BLAKE3) before keeping
//! it. Memory is bounded by one chunk at a time.

use async_trait::async_trait;
use nc_cas::{Cas, Compression};
use nc_core::{DeviceId, Hash32};
use nc_proto::v1::{self, Channel, Envelope, StreamHello, envelope};
use nc_proto::{read_msg, write_msg};
use nc_transport::{Fabric, StreamHandler, priority};
use serde::Serialize;
use std::sync::Arc;
use std::time::{Duration, Instant};

const MAX_STORED: u64 = 2 * nc_cas::MAX_CHUNK as u64 + 64;

#[derive(Debug, Clone, Default, Serialize)]
pub struct FetchStats {
    pub manifest_hash: String,
    pub logical_bytes: u64,
    pub chunks_total: u64,
    pub chunks_already_present: u64,
    pub chunks_fetched: u64,
    pub bytes_on_wire: u64,
    pub ms: u64,
    pub from: String,
}

/// Serves checkpoint/artifact chunks to pinned peers from the local CAS.
pub struct TransferServer {
    pub cas: Arc<Cas>,
}

#[async_trait]
impl StreamHandler for TransferServer {
    async fn handle(
        &self,
        peer: DeviceId,
        hello: StreamHello,
        mut send: quinn::SendStream,
        mut recv: quinn::RecvStream,
    ) {
        if !matches!(hello.channel(), Channel::Checkpoint | Channel::Artifact) {
            return nc_transport::RefuseHandler
                .handle(peer, hello, send, recv)
                .await;
        }
        if let Err(e) = self.serve(&mut send, &mut recv).await {
            tracing::warn!(%peer, error = %e, "transfer serve failed");
        }
        let _ = send.finish();
    }
}

impl TransferServer {
    async fn serve(
        &self,
        send: &mut quinn::SendStream,
        recv: &mut quinn::RecvStream,
    ) -> anyhow::Result<()> {
        let req: Envelope = read_msg(recv).await?;
        let Some(envelope::Body::FetchManifest(f)) = req.body else {
            anyhow::bail!("expected FetchManifest")
        };
        let hash = Hash32::from_slice(&f.manifest_hash)?;
        let cas = self.cas.clone();
        let manifest_bytes = tokio::task::spawn_blocking(move || cas.get_chunk(&hash)).await??;
        let offer = Envelope {
            request_id: req.request_id,
            body: Some(envelope::Body::TransferOffer(v1::TransferOffer {
                kind: v1::TransferKind::Checkpoint as i32,
                manifest_hash: f.manifest_hash.clone(),
                manifest_bytes,
                job_id: String::new(),
                execution_epoch: 0,
            })),
        };
        write_msg(send, &offer).await?;
        let want: Envelope = read_msg(recv).await?;
        let Some(envelope::Body::TransferWant(w)) = want.body else {
            anyhow::bail!("expected TransferWant")
        };
        for raw in w.chunk_hashes {
            let h = Hash32::from_slice(&raw)?;
            let cas = self.cas.clone();
            let (c, raw_len, payload) =
                tokio::task::spawn_blocking(move || cas.read_stored(&h)).await??;
            let header = Envelope {
                request_id: req.request_id,
                body: Some(envelope::Body::ChunkHeader(v1::ChunkHeader {
                    hash: raw,
                    raw_len,
                    stored_len: payload.len() as u64,
                    compression: match c {
                        Compression::None => v1::Compression::None as i32,
                        Compression::Zstd => v1::Compression::Zstd as i32,
                    },
                })),
            };
            write_msg(send, &header).await?;
            send.write_all(&payload).await?;
        }
        Ok(())
    }
}

/// Pull `manifest_hash` from one of `holders` into the local CAS.
pub async fn fetch(
    fabric: &Arc<Fabric>,
    cas: &Arc<Cas>,
    holders: &[DeviceId],
    manifest_hash: &str,
) -> anyhow::Result<FetchStats> {
    let hash = Hash32::from_hex(manifest_hash)?;
    let mut last_err = anyhow::anyhow!("no holder available");
    for h in holders {
        if *h == fabric.self_id() {
            let manifest = cas.get_manifest(&hash)?;
            if cas.missing(&manifest).is_empty() {
                return Ok(FetchStats {
                    manifest_hash: manifest_hash.into(),
                    from: "local".into(),
                    ..Default::default()
                });
            }
            continue;
        }
        if !fabric.is_connected(*h) {
            // Peers sharing a room connect via heartbeats; give a just-joined peer a moment.
            for _ in 0..20 {
                if fabric.is_connected(*h) {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(250)).await;
            }
        }
        match fetch_from(fabric, cas, *h, hash).await {
            Ok(s) => return Ok(s),
            Err(e) => {
                tracing::warn!(holder = %h, error = %e, "fetch from holder failed; trying next");
                last_err = e;
            }
        }
    }
    Err(last_err)
}

async fn fetch_from(
    fabric: &Arc<Fabric>,
    cas: &Arc<Cas>,
    peer: DeviceId,
    hash: Hash32,
) -> anyhow::Result<FetchStats> {
    let t0 = Instant::now();
    let (mut send, mut recv, id) = fabric
        .open(peer, Channel::Checkpoint, priority::CHECKPOINT_MIGRATION)
        .await?;
    write_msg(
        &mut send,
        &Envelope {
            request_id: id,
            body: Some(envelope::Body::FetchManifest(v1::FetchManifest {
                manifest_hash: hash.0.to_vec(),
            })),
        },
    )
    .await?;
    let offer: Envelope = read_msg(&mut recv).await?;
    let Some(envelope::Body::TransferOffer(o)) = offer.body else {
        anyhow::bail!("expected TransferOffer")
    };
    if blake3::hash(&o.manifest_bytes).as_bytes() != &hash.0 {
        anyhow::bail!("manifest hash mismatch from {peer}");
    }
    let manifest = nc_cas::Manifest::from_bytes(&o.manifest_bytes)?;
    let (manifest_store, cas2) = (manifest.clone(), cas.clone());
    tokio::task::spawn_blocking(move || cas2.put_manifest(&manifest_store)).await??;
    let missing = cas.missing(&manifest);
    let total = manifest.chunk_set().len() as u64;
    write_msg(
        &mut send,
        &Envelope {
            request_id: id,
            body: Some(envelope::Body::TransferWant(v1::TransferWant {
                chunk_hashes: missing.iter().map(|h| h.0.to_vec()).collect(),
            })),
        },
    )
    .await?;
    let mut wire = 0u64;
    for _ in 0..missing.len() {
        let hdr: Envelope = read_msg(&mut recv).await?;
        let Some(envelope::Body::ChunkHeader(c)) = hdr.body else {
            anyhow::bail!("expected ChunkHeader")
        };
        if c.stored_len > MAX_STORED {
            anyhow::bail!("chunk too large ({} B)", c.stored_len);
        }
        let mut buf = vec![0u8; c.stored_len as usize];
        recv.read_exact(&mut buf).await?;
        wire += c.stored_len;
        let h = Hash32::from_slice(&c.hash)?;
        if !missing.contains(&h) {
            anyhow::bail!("peer sent an unrequested chunk");
        }
        let compression = if c.compression == v1::Compression::Zstd as i32 {
            Compression::Zstd
        } else {
            Compression::None
        };
        let cas2 = cas.clone();
        tokio::task::spawn_blocking(move || cas2.put_stored(&h, compression, c.raw_len, &buf))
            .await??;
    }
    let _ = send.finish();
    let elapsed = t0.elapsed();
    fabric.record_transfer(peer, wire, elapsed);
    Ok(FetchStats {
        manifest_hash: hash.to_hex(),
        logical_bytes: manifest.total_size(),
        chunks_total: total,
        chunks_already_present: total - missing.len() as u64,
        chunks_fetched: missing.len() as u64,
        bytes_on_wire: wire,
        ms: elapsed.as_millis() as u64,
        from: peer.to_string(),
    })
}
