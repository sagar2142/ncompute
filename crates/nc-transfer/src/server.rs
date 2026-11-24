//! Holder side: serves manifests, chunks, and bandwidth probes to pinned peers.

use crate::{MAX_BATCH, MAX_PROBE_BYTES, UploadLimiter};
use async_trait::async_trait;
use nc_cas::{Cas, CasError, Compression};
use nc_core::{DeviceId, Hash32};
use nc_proto::v1::{self, Channel, Envelope, StreamHello, envelope};
use nc_proto::{read_msg, write_msg};
use nc_transport::StreamHandler;
use parking_lot::Mutex;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Serves checkpoint/artifact chunks from the local CAS, and bandwidth probes.
///
/// Peers reach this only after pinned mutual TLS (they share a room with this device). A
/// chunk is addressed by the BLAKE3 hash of its content, so a peer can only ask for data
/// whose hash it already knows from a manifest.
pub struct TransferServer {
    cas: Arc<Cas>,
    probe_interval: Duration,
    last_probe: Mutex<HashMap<DeviceId, Instant>>,
    upload: Arc<UploadLimiter>,
    images: Option<Arc<dyn ImageProvider>>,
}

/// Answers image catalog queries (ADR-0017): which of the wanted images this device can
/// give, exporting them into the CAS on demand. The archive itself is then served as an
/// ordinary manifest tree.
#[async_trait]
pub trait ImageProvider: Send + Sync {
    async fn offers(&self, peer: DeviceId, wants: Vec<v1::ImageWant>) -> Vec<v1::ImageOffer>;
}

impl TransferServer {
    /// Probes are served at most once per peer per `PROBE_INTERVAL` by default.
    pub const PROBE_INTERVAL: Duration = Duration::from_secs(120);

    pub fn new(cas: Arc<Cas>) -> Self {
        Self {
            cas,
            probe_interval: Self::PROBE_INTERVAL,
            last_probe: Mutex::new(HashMap::new()),
            upload: Arc::new(UploadLimiter::unlimited()),
            images: None,
        }
    }

    /// Offer job images to peers.
    pub fn with_images(mut self, p: Arc<dyn ImageProvider>) -> Self {
        self.images = Some(p);
        self
    }

    /// Share the owner's upload cap (the agent updates it when the policy changes).
    pub fn with_upload_limiter(mut self, l: Arc<UploadLimiter>) -> Self {
        self.upload = l;
        self
    }

    pub fn with_probe_interval(mut self, d: Duration) -> Self {
        self.probe_interval = d;
        self
    }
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
        if let Err(e) = self.serve(peer, &mut send, &mut recv).await {
            tracing::debug!(%peer, error = %e, "transfer request ended with error");
        }
        let _ = send.finish();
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

impl TransferServer {
    async fn serve(
        &self,
        peer: DeviceId,
        send: &mut quinn::SendStream,
        recv: &mut quinn::RecvStream,
    ) -> anyhow::Result<()> {
        let req: Envelope = read_msg(recv).await?;
        let id = req.request_id;
        match req.body {
            Some(envelope::Body::FetchManifest(f)) => {
                let hash = Hash32::from_slice(&f.manifest_hash)?;
                let cas = self.cas.clone();
                let manifest_bytes =
                    match tokio::task::spawn_blocking(move || cas.get_chunk(&hash)).await? {
                        Ok(b) => b,
                        Err(e) => {
                            write_msg(send, &error(id, "MISSING", e.to_string())).await?;
                            return Ok(());
                        }
                    };
                let offer = Envelope {
                    request_id: id,
                    body: Some(envelope::Body::TransferOffer(v1::TransferOffer {
                        kind: v1::TransferKind::Checkpoint as i32,
                        manifest_hash: f.manifest_hash,
                        manifest_bytes,
                        job_id: String::new(),
                        execution_epoch: 0,
                    })),
                };
                write_msg(send, &offer).await?;
                // The receiver may still name chunks here (single-source path); an empty
                // want, or a closed stream, ends the exchange.
                let want: Envelope = match read_msg(recv).await {
                    Ok(w) => w,
                    Err(_) => return Ok(()),
                };
                let Some(envelope::Body::TransferWant(w)) = want.body else {
                    anyhow::bail!("expected TransferWant")
                };
                self.stream_chunks(id, w.chunk_hashes, send).await
            }
            Some(envelope::Body::FetchChunks(f)) => {
                if f.chunk_hashes.len() > MAX_BATCH {
                    write_msg(
                        send,
                        &error(
                            id,
                            "INVALID",
                            format!("at most {MAX_BATCH} chunks per request"),
                        ),
                    )
                    .await?;
                    return Ok(());
                }
                self.stream_chunks(id, f.chunk_hashes, send).await
            }
            Some(envelope::Body::BandwidthProbe(p)) => {
                let allowed = {
                    let mut last = self.last_probe.lock();
                    let now = Instant::now();
                    let ok = last
                        .get(&peer)
                        .is_none_or(|t| now.duration_since(*t) >= self.probe_interval);
                    if ok {
                        last.insert(peer, now);
                    }
                    ok
                };
                if !allowed {
                    write_msg(
                        send,
                        &error(id, "RATE_LIMITED", "probe interval not elapsed"),
                    )
                    .await?;
                    return Ok(());
                }
                let bytes = p.bytes.min(MAX_PROBE_BYTES);
                write_msg(
                    send,
                    &Envelope {
                        request_id: id,
                        body: Some(envelope::Body::ProbeData(v1::ProbeData { bytes })),
                    },
                )
                .await?;
                let block = vec![0u8; crate::limit::PIECE];
                let mut left = bytes as usize;
                while left > 0 {
                    let n = left.min(block.len());
                    self.upload.write_all(send, &block[..n]).await?;
                    left -= n;
                }
                Ok(())
            }
            Some(envelope::Body::ImageCatalogQuery(q)) => {
                let wants: Vec<v1::ImageWant> = q.wants.into_iter().take(32).collect();
                let offers = match &self.images {
                    Some(p) => p.offers(peer, wants).await,
                    None => Vec::new(),
                };
                write_msg(
                    send,
                    &Envelope {
                        request_id: id,
                        body: Some(envelope::Body::ImageCatalog(v1::ImageCatalog { offers })),
                    },
                )
                .await?;
                Ok(())
            }
            _ => {
                write_msg(send, &error(id, "UNSUPPORTED", "unknown transfer request")).await?;
                Ok(())
            }
        }
    }

    async fn stream_chunks(
        &self,
        id: u64,
        hashes: Vec<Vec<u8>>,
        send: &mut quinn::SendStream,
    ) -> anyhow::Result<()> {
        for raw in hashes {
            let h = Hash32::from_slice(&raw)?;
            let cas = self.cas.clone();
            let (c, raw_len, payload) =
                match tokio::task::spawn_blocking(move || cas.read_stored(&h)).await? {
                    Ok(x) => x,
                    Err(CasError::Missing(_)) => {
                        write_msg(
                            send,
                            &error(id, "MISSING", format!("chunk {h} not held here")),
                        )
                        .await?;
                        return Ok(());
                    }
                    Err(e) => return Err(e.into()),
                };
            let header = Envelope {
                request_id: id,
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
            self.upload.write_all(send, &payload).await?;
        }
        Ok(())
    }
}
