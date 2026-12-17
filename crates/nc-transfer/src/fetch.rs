//! Receiver side: multi-source, verified, resumable fetch of a manifest tree.

use crate::{MAX_BATCH, MAX_STORED, TARGET_BATCH};
use nc_cas::{Cas, Compression};
use nc_core::{DeviceId, Hash32};
use nc_proto::v1::{self, Channel, Envelope, envelope};
use nc_proto::{read_msg, write_msg};
use nc_transport::{Fabric, priority};
use parking_lot::Mutex;
use serde::Serialize;
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy)]
pub struct FetchOptions {
    /// Concurrent requests per holder (keeps the link busy while chunks are verified).
    pub workers_per_holder: usize,
    /// First batch size per worker, in chunks; adapts toward `TARGET_BATCH` per request.
    pub initial_batch: usize,
    /// How long to wait for a holder that is not connected yet.
    pub connect_wait: Duration,
    /// QUIC stream priority (migration transfers outrank background replication).
    pub priority: i32,
    /// The most content to accept, for a manifest that only its holder vouches for.
    pub max_bytes: u64,
}

impl Default for FetchOptions {
    fn default() -> Self {
        Self {
            workers_per_holder: 2,
            initial_batch: 2,
            connect_wait: Duration::from_secs(5),
            priority: priority::CHECKPOINT_MIGRATION,
            max_bytes: u64::MAX,
        }
    }
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct HolderStats {
    pub device: String,
    pub chunks: u64,
    pub bytes_on_wire: u64,
    /// Failed or partial batches returned to the queue.
    pub requeued_batches: u64,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct FetchStats {
    pub manifest_hash: String,
    pub logical_bytes: u64,
    pub chunks_total: u64,
    pub chunks_already_present: u64,
    pub chunks_fetched: u64,
    pub bytes_on_wire: u64,
    pub ms: u64,
    /// Holders that contributed (comma-separated device ids), or `local`.
    pub from: String,
    pub holders: Vec<HolderStats>,
}

/// How far a fetch is, readable while it runs (`fetch_tracked`).
#[derive(Debug, Default)]
pub struct FetchProgress {
    bytes: AtomicU64,
    chunks: AtomicU64,
    stored: AtomicU64,
}

impl FetchProgress {
    /// Bytes of content this device has, and bytes in all; `None` until the manifest is here.
    /// Chunks are about the same size, so the first number is an estimate until the end.
    pub fn bytes(&self) -> Option<(u64, u64)> {
        let chunks = self.chunks.load(Ordering::Relaxed);
        let total = self.bytes.load(Ordering::Relaxed);
        if chunks == 0 {
            return None;
        }
        let stored = self.stored.load(Ordering::Relaxed).min(chunks);
        Some((
            (u128::from(total) * u128::from(stored) / u128::from(chunks)) as u64,
            total,
        ))
    }
}

/// Pull `manifest_hash` from `holders` into the local CAS with default options.
pub async fn fetch(
    fabric: &Arc<Fabric>,
    cas: &Arc<Cas>,
    holders: &[DeviceId],
    manifest_hash: &str,
) -> anyhow::Result<FetchStats> {
    fetch_with(fabric, cas, holders, manifest_hash, FetchOptions::default()).await
}

/// `fetch` that keeps `progress` up to date while it runs.
pub async fn fetch_tracked(
    fabric: &Arc<Fabric>,
    cas: &Arc<Cas>,
    holders: &[DeviceId],
    manifest_hash: &str,
    progress: Arc<FetchProgress>,
) -> anyhow::Result<FetchStats> {
    fetch_inner(
        fabric,
        cas,
        holders,
        manifest_hash,
        FetchOptions::default(),
        progress,
    )
    .await
}

async fn wait_connected(fabric: &Fabric, peer: DeviceId, wait: Duration) -> bool {
    let until = Instant::now() + wait;
    while !fabric.is_connected(peer) {
        if Instant::now() >= until {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    true
}

/// Read a verified artifact manifest without requesting any data chunks.
pub async fn fetch_manifest_only(
    fabric: &Arc<Fabric>,
    cas: &Arc<Cas>,
    holders: &[DeviceId],
    manifest_hash: &str,
) -> anyhow::Result<nc_cas::Manifest> {
    resolve_manifest(
        fabric,
        cas,
        holders,
        Hash32::from_hex(manifest_hash)?,
        &FetchOptions::default(),
    )
    .await
}

async fn resolve_manifest(
    fabric: &Arc<Fabric>,
    cas: &Arc<Cas>,
    holders: &[DeviceId],
    hash: Hash32,
    opt: &FetchOptions,
) -> anyhow::Result<nc_cas::Manifest> {
    if let Ok(manifest) = cas.get_manifest(&hash) {
        return Ok(manifest);
    }
    let mut last_err = anyhow::anyhow!("no holder reachable");
    for &holder in holders.iter().filter(|&&id| id != fabric.self_id()) {
        if !wait_connected(fabric, holder, opt.connect_wait).await {
            last_err = anyhow::anyhow!("holder {holder} not connected");
            continue;
        }
        match fetch_manifest(fabric, holder, hash, opt.priority).await {
            Ok(bytes) => {
                let cas = cas.clone();
                return Ok(tokio::task::spawn_blocking(move || {
                    cas.put_manifest_bytes(&hash, &bytes)
                })
                .await??);
            }
            Err(e) => last_err = e,
        }
    }
    Err(last_err)
}

pub async fn fetch_with(
    fabric: &Arc<Fabric>,
    cas: &Arc<Cas>,
    holders: &[DeviceId],
    manifest_hash: &str,
    opt: FetchOptions,
) -> anyhow::Result<FetchStats> {
    fetch_inner(fabric, cas, holders, manifest_hash, opt, Arc::default()).await
}

async fn fetch_inner(
    fabric: &Arc<Fabric>,
    cas: &Arc<Cas>,
    holders: &[DeviceId],
    manifest_hash: &str,
    opt: FetchOptions,
    progress: Arc<FetchProgress>,
) -> anyhow::Result<FetchStats> {
    let t0 = Instant::now();
    let hash = Hash32::from_hex(manifest_hash)?;
    let me = fabric.self_id();

    // 1. Manifest: local copy, else the first holder that answers.
    let mut remotes: Vec<DeviceId> = Vec::new();
    for h in holders {
        if *h != me && !remotes.contains(h) {
            remotes.push(*h);
        }
    }
    let manifest = resolve_manifest(fabric, cas, &remotes, hash, &opt).await?;
    anyhow::ensure!(
        manifest.total_size() <= opt.max_bytes,
        "{} bytes are offered, at most {} belong to it",
        manifest.total_size(),
        opt.max_bytes
    );
    let total = manifest.chunk_set().len() as u64;
    let missing = cas.missing(&manifest);
    let mut stats = FetchStats {
        manifest_hash: hash.to_hex(),
        logical_bytes: manifest.total_size(),
        chunks_total: total,
        chunks_already_present: total - missing.len() as u64,
        ..Default::default()
    };
    progress.bytes.store(stats.logical_bytes, Ordering::Relaxed);
    progress
        .stored
        .store(stats.chunks_already_present, Ordering::Relaxed);
    progress.chunks.store(total, Ordering::Relaxed);
    if missing.is_empty() {
        stats.from = "local".into();
        stats.ms = t0.elapsed().as_millis() as u64;
        return Ok(stats);
    }

    // 2. Workers on every reachable holder share one queue.
    let mut live = Vec::new();
    for h in &remotes {
        if wait_connected(fabric, *h, opt.connect_wait).await {
            live.push(*h);
        }
    }
    if live.is_empty() {
        anyhow::bail!(
            "{} chunks missing and no holder is reachable",
            missing.len()
        );
    }
    let want: HashSet<Hash32> = missing.iter().copied().collect();
    let shared = Arc::new(Shared {
        queue: Mutex::new(missing.into_iter().collect()),
        stats: Mutex::new(
            live.iter()
                .map(|h| {
                    (
                        *h,
                        HolderStats {
                            device: h.to_string(),
                            ..Default::default()
                        },
                    )
                })
                .collect(),
        ),
        want,
        failed: Mutex::new(HashSet::new()),
        room: Mutex::new(stats.logical_bytes),
        progress,
    });
    let mut tasks = tokio::task::JoinSet::new();
    for h in &live {
        for _ in 0..opt.workers_per_holder.max(1) {
            let (fabric, cas, shared, h) = (fabric.clone(), cas.clone(), shared.clone(), *h);
            tasks.spawn(async move { worker(&fabric, &cas, &shared, h, opt).await });
        }
    }
    while tasks.join_next().await.is_some() {}

    let left = shared.queue.lock().len();
    let holder_stats: HashMap<DeviceId, HolderStats> = std::mem::take(&mut *shared.stats.lock());
    let elapsed = t0.elapsed();
    for (h, s) in &holder_stats {
        if s.bytes_on_wire > 0 {
            fabric.record_transfer(*h, s.bytes_on_wire, elapsed);
        }
    }
    stats.holders = holder_stats.into_values().collect();
    stats.holders.sort_by_key(|h| std::cmp::Reverse(h.chunks));
    stats.chunks_fetched = stats.holders.iter().map(|h| h.chunks).sum();
    stats.bytes_on_wire = stats.holders.iter().map(|h| h.bytes_on_wire).sum();
    stats.from = stats
        .holders
        .iter()
        .filter(|h| h.chunks > 0)
        .map(|h| h.device.clone())
        .collect::<Vec<_>>()
        .join(",");
    stats.ms = elapsed.as_millis() as u64;
    if left > 0 || !cas.missing(&manifest).is_empty() {
        let why: Vec<String> = stats
            .holders
            .iter()
            .filter_map(|h| h.error.as_ref().map(|e| format!("{}: {e}", h.device)))
            .collect();
        anyhow::bail!(
            "{left} chunks could not be fetched from any holder ({})",
            why.join("; ")
        );
    }
    Ok(stats)
}

struct Shared {
    queue: Mutex<VecDeque<Hash32>>,
    stats: Mutex<HashMap<DeviceId, HolderStats>>,
    want: HashSet<Hash32>,
    /// Holders that failed; their workers stop taking work.
    failed: Mutex<HashSet<DeviceId>>,
    /// Content still to come, by the sizes in the manifest. Its list of chunks may say otherwise.
    room: Mutex<u64>,
    progress: Arc<FetchProgress>,
}

impl Shared {
    fn take(&self, n: usize) -> Vec<Hash32> {
        let mut q = self.queue.lock();
        let k = n.min(q.len());
        q.drain(..k).collect()
    }
    fn give_back(&self, chunks: impl IntoIterator<Item = Hash32>) {
        self.queue.lock().extend(chunks);
    }
}

async fn worker(
    fabric: &Arc<Fabric>,
    cas: &Arc<Cas>,
    shared: &Shared,
    holder: DeviceId,
    opt: FetchOptions,
) {
    let mut batch = opt.initial_batch.clamp(1, MAX_BATCH);
    loop {
        if shared.failed.lock().contains(&holder) {
            return;
        }
        let chunks = shared.take(batch);
        if chunks.is_empty() {
            return;
        }
        let t = Instant::now();
        let (done, result) = fetch_batch(fabric, cas, shared, holder, &chunks, opt.priority).await;
        let took = t.elapsed();
        shared
            .progress
            .stored
            .fetch_add(done.len() as u64, Ordering::Relaxed);
        {
            let mut st = shared.stats.lock();
            if let Some(s) = st.get_mut(&holder) {
                s.chunks += done.len() as u64;
                s.bytes_on_wire += done.iter().map(|(_, b)| b).sum::<u64>();
            }
        }
        let fetched: HashSet<Hash32> = done.iter().map(|(h, _)| *h).collect();
        if let Err(e) = result {
            // Everything not stored goes back for another holder; this holder stops.
            shared.give_back(chunks.into_iter().filter(|h| !fetched.contains(h)));
            shared.failed.lock().insert(holder);
            if let Some(s) = shared.stats.lock().get_mut(&holder) {
                s.requeued_batches += 1;
                s.error = Some(e.to_string());
            }
            tracing::warn!(%holder, error = %e, "holder failed during fetch; its chunks were requeued");
            return;
        }
        // Adapt: aim for requests of about TARGET_BATCH.
        if took < TARGET_BATCH / 2 {
            batch = (batch * 2).min(MAX_BATCH);
        } else if took > TARGET_BATCH * 2 {
            batch = (batch / 2).max(1);
        }
    }
}

/// Fetch one batch; returns the chunks stored (with wire bytes) and whether it completed.
async fn fetch_batch(
    fabric: &Arc<Fabric>,
    cas: &Arc<Cas>,
    shared: &Shared,
    holder: DeviceId,
    chunks: &[Hash32],
    prio: i32,
) -> (Vec<(Hash32, u64)>, anyhow::Result<()>) {
    let mut done = Vec::new();
    let r = async {
        let (mut send, mut recv, id) = fabric.open(holder, Channel::Checkpoint, prio).await?;
        write_msg(
            &mut send,
            &Envelope {
                request_id: id,
                body: Some(envelope::Body::FetchChunks(v1::FetchChunks {
                    chunk_hashes: chunks.iter().map(|h| h.0.to_vec()).collect(),
                })),
            },
        )
        .await?;
        let _ = send.finish();
        let mut expected: HashSet<Hash32> = chunks.iter().copied().collect();
        while !expected.is_empty() {
            let hdr: Envelope = read_msg(&mut recv).await?;
            let c = match hdr.body {
                Some(envelope::Body::ChunkHeader(c)) => c,
                Some(envelope::Body::Error(e)) => anyhow::bail!("{}: {}", e.code, e.message),
                _ => anyhow::bail!("expected ChunkHeader"),
            };
            if c.stored_len > MAX_STORED {
                anyhow::bail!("chunk too large ({} B)", c.stored_len);
            }
            let h = Hash32::from_slice(&c.hash)?;
            if !expected.remove(&h) || !shared.want.contains(&h) {
                anyhow::bail!("peer sent an unrequested chunk");
            }
            // It is stored as it comes.
            if c.stored_len > c.raw_len || c.raw_len > *shared.room.lock() {
                anyhow::bail!("peer sent more than the manifest says");
            }
            let mut buf = vec![0u8; c.stored_len as usize];
            recv.read_exact(&mut buf).await?;
            let compression = if c.compression == v1::Compression::Zstd as i32 {
                Compression::Zstd
            } else {
                Compression::None
            };
            let cas2 = cas.clone();
            // Verified (BLAKE3 of the decoded bytes) before it is kept.
            tokio::task::spawn_blocking(move || cas2.put_stored(&h, compression, c.raw_len, &buf))
                .await??;
            {
                let mut room = shared.room.lock();
                *room = room.saturating_sub(c.raw_len);
            }
            done.push((h, c.stored_len));
        }
        Ok(())
    }
    .await;
    (done, r)
}

async fn fetch_manifest(
    fabric: &Arc<Fabric>,
    holder: DeviceId,
    hash: Hash32,
    prio: i32,
) -> anyhow::Result<Vec<u8>> {
    let (mut send, mut recv, id) = fabric.open(holder, Channel::Checkpoint, prio).await?;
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
    let o = match offer.body {
        Some(envelope::Body::TransferOffer(o)) => o,
        Some(envelope::Body::Error(e)) => anyhow::bail!("{}: {}", e.code, e.message),
        _ => anyhow::bail!("expected TransferOffer"),
    };
    // Close the exchange: chunks come through FetchChunks from all holders.
    write_msg(
        &mut send,
        &Envelope {
            request_id: id,
            body: Some(envelope::Body::TransferWant(v1::TransferWant {
                chunk_hashes: vec![],
            })),
        },
    )
    .await?;
    let _ = send.finish();
    if blake3::hash(&o.manifest_bytes).as_bytes() != &hash.0 {
        anyhow::bail!("manifest hash mismatch from {holder}");
    }
    Ok(o.manifest_bytes)
}
