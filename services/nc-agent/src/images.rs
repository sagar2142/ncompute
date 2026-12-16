//! Job environments (worker images) from the installer and peers (ADR-0017).
//!
//! A device needs the standard job images in its engine before it can run work, and a new
//! device has neither a registry account nor, necessarily, fast Internet. The installer
//! supplies CPU Python and its egress proxy so a new group has a runnable environment. Additional images come
//! from devices it already shares a room with, over the pinned peer fabric.
//!
//! - The desktop app ships `images.lock.json`: every standard image's reference and image
//!   id (a content digest) from the release build. Only exactly those images are accepted.
//! - A device holding an image offers it: on the first query it exports it (`docker save`)
//!   straight into its content-addressed store, then answers with the archive's manifest hash.
//!   Without enough free disk space it does not start, and its answer says so.
//! - A device missing an image asks its connected peers, fetches the archive from every
//!   holder at once (BLAKE3-verified, resumable chunks), checks the archive's index against
//!   the lock **before** loading it (id, and no names other than the locked reference),
//!   loads it, and checks the loaded image id again.

use crate::environments::{DISK_RESERVE, free_space};
use crate::state::{AppState, Shared};
use nc_core::job::PYTORCH_CUDA_IMAGE;
use nc_core::{DeviceId, Hash32};
use nc_proto::v1;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};
use tokio_util::sync::CancellationToken;

/// Exports nobody asked for in this long are no longer protected from collection.
const EXPORT_KEEP: Duration = Duration::from_secs(24 * 3600);
const SYNC_EVERY: Duration = Duration::from_secs(20);
/// After a failed transfer or a verification failure, wait this long before retrying.
const RETRY_AFTER: Duration = Duration::from_secs(120);
const BUNDLED_IMAGES: &[(&str, &str)] = &[
    ("ncompute/worker-python:3.12-cpu", "python-worker.tar"),
    (nc_executor::EGRESS_IMAGE, "egress-proxy.tar"),
];

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct LockedImage {
    /// e.g. `ncompute/worker-python:3.12-cpu`
    pub reference: String,
    /// Image id (`sha256:…`): the digest of the image index, which pins every layer.
    pub id: String,
    /// Needs an NVIDIA GPU (fetched only where one is shared).
    #[serde(default)]
    pub gpu: bool,
    /// Archive size in bytes, for display before the transfer starts.
    #[serde(default)]
    pub size: u64,
    #[serde(default)]
    pub archive_sha256: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImageLock {
    pub version: u32,
    pub images: Vec<LockedImage>,
}

impl ImageLock {
    pub fn load(path: &Path) -> anyhow::Result<Self> {
        let l: Self = serde_json::from_slice(&std::fs::read(path)?)?;
        anyhow::ensure!(
            l.version == 1,
            "unsupported image lock version {}",
            l.version
        );
        for i in &l.images {
            anyhow::ensure!(
                i.id.starts_with("sha256:") && i.id.len() == 71,
                "{}: bad image id",
                i.reference
            );
        }
        Ok(l)
    }
}

#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum ImageState {
    Ready,
    /// Not needed on this device (e.g. the GPU image without a shared GPU).
    NotNeeded,
    Waiting {
        detail: String,
    },
    /// A peer is exporting it; the transfer starts once it is ready.
    Preparing {
        from: String,
    },
    Downloading {
        done: u64,
        total: u64,
        from: Vec<String>,
    },
    Loading,
    Failed {
        detail: String,
    },
}

#[derive(Debug, Clone, Serialize)]
pub struct ImageView {
    pub reference: String,
    pub gpu: bool,
    pub size: u64,
    #[serde(flatten)]
    pub state: ImageState,
}

#[derive(Debug, Clone)]
enum Export {
    Preparing,
    Ready {
        manifest: Hash32,
        size: u64,
        used: Instant,
    },
    Failed {
        at: Instant,
        problem: String,
    },
}

/// Getting an image takes up to this many times its archive's size on the disk: the archive as
/// it arrives, the checked file, and the engine's copy, packed and unpacked (the CUDA image of
/// 3.1 GB unpacks to about twice that).
const FETCH_SPACE: u64 = 5;

fn gb(bytes: u64) -> String {
    format!("{:.1} GB", bytes as f64 / 1e9)
}

/// What to tell the owner when `need` bytes do not fit into `free` (`None`: not measured yet).
fn too_little_space(need: u64, free: Option<u64>) -> Option<String> {
    let free = free.filter(|f| *f < need)?;
    Some(format!(
        "not enough free disk space ({} needed, {} free)",
        gb(need),
        gb(free)
    ))
}

pub struct Images {
    pub lock: Option<ImageLock>,
    bundled: HashMap<&'static str, PathBuf>,
    bundle_failures: Mutex<HashMap<String, (Instant, String)>>,
    tmp: PathBuf,
    /// Serving side: image id → archive in the CAS.
    exports: Mutex<HashMap<String, Export>>,
    /// Fetching side: reference → state.
    states: Mutex<HashMap<String, ImageState>>,
    failed_at: Mutex<HashMap<String, Instant>>,
    pub wake: tokio::sync::Notify,
    install: Arc<tokio::sync::Mutex<()>>,
}

impl Images {
    pub fn new(lock: Option<ImageLock>, lock_path: Option<&Path>, tmp: PathBuf) -> Self {
        Self {
            lock,
            bundled: BUNDLED_IMAGES
                .iter()
                .filter_map(|&(reference, archive)| {
                    let path = lock_path?.with_file_name(archive);
                    path.is_file().then_some((reference, path))
                })
                .collect(),
            bundle_failures: Mutex::new(HashMap::new()),
            tmp,
            exports: Mutex::new(HashMap::new()),
            states: Mutex::new(HashMap::new()),
            failed_at: Mutex::new(HashMap::new()),
            wake: tokio::sync::Notify::new(),
            install: Arc::default(),
        }
    }

    fn set(&self, reference: &str, st: ImageState) {
        self.states.lock().insert(reference.to_string(), st);
    }

    pub fn is_ready(&self, reference: &str) -> bool {
        matches!(self.states.lock().get(reference), Some(ImageState::Ready))
    }

    pub fn views(&self) -> Vec<ImageView> {
        let Some(lock) = &self.lock else {
            return Vec::new();
        };
        let states = self.states.lock();
        lock.images
            .iter()
            .map(|i| ImageView {
                reference: i.reference.clone(),
                gpu: i.gpu,
                size: i.size,
                state: states
                    .get(&i.reference)
                    .cloned()
                    .unwrap_or(ImageState::Waiting {
                        detail: "checking".into(),
                    }),
            })
            .collect()
    }

    /// Archives recently offered to peers stay out of garbage collection.
    pub fn protected(&self) -> Vec<Hash32> {
        self.exports
            .lock()
            .values()
            .filter_map(|e| match e {
                Export::Ready { manifest, used, .. } if used.elapsed() < EXPORT_KEEP => {
                    Some(*manifest)
                }
                _ => None,
            })
            .collect()
    }
}

/// Image names a device offers to peers (the standard job images and the egress proxy).
const STANDARD_PREFIXES: &[&str] = &["ncompute/worker-", "ncompute/egress-proxy:"];

/// Serving side, plugged into the transfer server.
pub struct Provider(pub Weak<AppState>);

#[async_trait::async_trait]
impl nc_transfer::ImageProvider for Provider {
    async fn offers(&self, peer: DeviceId, wants: Vec<v1::ImageWant>) -> Vec<v1::ImageOffer> {
        let Some(s) = self.0.upgrade() else {
            return Vec::new();
        };
        let Some(sb) = s.executor.sandbox() else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for w in wants {
            // Only standard job images are ever offered.
            if !STANDARD_PREFIXES.iter().any(|p| w.reference.starts_with(p)) {
                continue;
            }
            // Only the exact image the asker pins; never another build under the same name.
            if sb.image_id(&w.reference).await.as_deref() != Some(w.id.as_str()) {
                continue;
            }
            let state = s.images.exports.lock().get(&w.id).cloned();
            let offer = match state {
                Some(Export::Ready { manifest, size, .. }) if s.cas.holds(&manifest) => {
                    if let Some(Export::Ready { used, .. }) = s.images.exports.lock().get_mut(&w.id)
                    {
                        *used = Instant::now();
                    }
                    v1::ImageOffer {
                        reference: w.reference,
                        id: w.id,
                        manifest_hash: manifest.to_hex(),
                        size,
                        ..Default::default()
                    }
                }
                Some(Export::Preparing) => v1::ImageOffer {
                    reference: w.reference,
                    id: w.id,
                    preparing: true,
                    ..Default::default()
                },
                Some(Export::Failed { at, problem }) if at.elapsed() < RETRY_AFTER => {
                    v1::ImageOffer {
                        reference: w.reference,
                        id: w.id,
                        problem,
                        ..Default::default()
                    }
                }
                _ => {
                    s.images
                        .exports
                        .lock()
                        .insert(w.id.clone(), Export::Preparing);
                    tracing::info!(%peer, image = %w.reference, "exporting job image for a peer");
                    tokio::spawn(export(s.clone(), w.reference.clone(), w.id.clone()));
                    v1::ImageOffer {
                        reference: w.reference,
                        id: w.id,
                        preparing: true,
                        ..Default::default()
                    }
                }
            };
            out.push(offer);
        }
        out
    }
}

async fn export(s: Shared, reference: String, id: String) {
    let r = export_inner(&s, &reference, &id).await;
    let mut ex = s.images.exports.lock();
    match r {
        Ok((manifest, size)) => {
            tracing::info!(image = %reference, size, manifest = %manifest.to_hex(), "job image ready for peers");
            ex.insert(
                id,
                Export::Ready {
                    manifest,
                    size,
                    used: Instant::now(),
                },
            );
        }
        Err(e) => {
            tracing::warn!(image = %reference, error = %e, "could not export job image");
            ex.insert(
                id,
                Export::Failed {
                    at: Instant::now(),
                    problem: e.to_string(),
                },
            );
        }
    }
}

async fn export_inner(s: &Shared, reference: &str, id: &str) -> anyhow::Result<(Hash32, u64)> {
    let sb = s
        .executor
        .sandbox()
        .ok_or_else(|| anyhow::anyhow!("engine not running"))?;
    if let Some(size) = sb.image_size(reference).await
        && let Some(problem) = too_little_space(size + DISK_RESERVE, free_space(s))
    {
        anyhow::bail!(problem);
    }
    let archive = sb.export_image(reference);
    let cas = s.cas.clone();
    let meta = serde_json::json!({ "kind": "image", "image": reference, "id": id });
    let id = id.to_string();
    tokio::task::spawn_blocking(move || -> anyhow::Result<(Hash32, u64)> {
        let (m, stats) = cas.ingest_reader(ARCHIVE, archive, meta)?;
        // The name could have moved to another build while we exported: check what we got.
        let mut stored = cas.read_file(&m.files[0]);
        let got = index_of(&mut stored, |f, n| {
            std::io::copy(&mut f.by_ref().take(n), &mut std::io::sink()).map(drop)
        })?;
        anyhow::ensure!(got.id == id, "image changed while exporting");
        Ok((cas.put_manifest(&m)?, stats.logical_bytes))
    })
    .await?
}

/// The only file of an exported image's tree.
const ARCHIVE: &str = "image.tar";

fn scratch(tmp: &Path) -> std::io::Result<PathBuf> {
    let d = tmp.join(format!("image-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&d)?;
    Ok(d)
}

/// Fetching side: keep the locked images this device needs present in its engine.
pub async fn sync_loop(s: Shared, cancel: CancellationToken) {
    if s.images.lock.is_none() {
        return;
    }
    loop {
        if let Err(e) = sync_once(&s).await {
            tracing::debug!(error = %e, "job image sync");
        }
        tokio::select! {
            _ = cancel.cancelled() => break,
            _ = tokio::time::sleep(SYNC_EVERY) => {}
            _ = s.images.wake.notified() => {}
        }
    }
}

fn needed(s: &AppState, i: &LockedImage) -> bool {
    if !i.gpu {
        return true;
    }
    let policy = s.policy.read();
    let gpu_engine = s.executor.engine_info().is_some_and(|e| e.gpu_capable);
    gpu_engine
        && policy.workloads.allow_gpu
        && policy.gpus.iter().any(|g| g.shared)
        && s.inventory
            .read()
            .gpus
            .iter()
            .any(|g| g.vendor == nc_core::hardware::GpuVendor::Nvidia)
}

async fn sync_once(s: &Shared) -> anyhow::Result<()> {
    let _installing = s.images.install.lock().await;
    let Some(lock) = &s.images.lock else {
        return Ok(());
    };
    let Some(sb) = s.executor.sandbox() else {
        for i in &lock.images {
            s.images.set(
                &i.reference,
                ImageState::Waiting {
                    detail: "waiting for the engine".into(),
                },
            );
        }
        return Ok(());
    };
    let mut missing = Vec::new();
    for i in &lock.images {
        if sb.image_id(&i.reference).await.as_deref() == Some(i.id.as_str()) {
            s.images.set(&i.reference, ImageState::Ready);
            s.executor.mark_image(&i.reference);
        } else if s
            .images
            .failed_at
            .lock()
            .get(&i.reference)
            .is_some_and(|t| t.elapsed() < RETRY_AFTER)
        {
            continue;
        } else if needed(s, i) {
            missing.push(i.clone());
        } else {
            s.images.set(&i.reference, ImageState::NotNeeded);
        }
    }
    let mut needs_peer = Vec::new();
    let mut bundle_errors = HashMap::new();
    for img in missing {
        let Some(archive) = s.images.bundled.get(img.reference.as_str()) else {
            needs_peer.push(img);
            continue;
        };
        let recent_failure = s
            .images
            .bundle_failures
            .lock()
            .get(&img.reference)
            .filter(|(at, _)| at.elapsed() < RETRY_AFTER)
            .cloned();
        let detail = if let Some((_, error)) = recent_failure {
            error
        } else {
            s.images.set(&img.reference, ImageState::Loading);
            match load_verified_image(&sb, archive, &img).await {
                Ok(()) => {
                    s.images.bundle_failures.lock().remove(&img.reference);
                    image_loaded(s, &img);
                    continue;
                }
                Err(e) => {
                    tracing::warn!(image = %img.reference, error = %e, "could not install bundled job image");
                    let detail = format!("Could not install the bundled image: {e}");
                    s.images
                        .bundle_failures
                        .lock()
                        .insert(img.reference.clone(), (Instant::now(), detail.clone()));
                    detail
                }
            }
        };
        bundle_errors.insert(img.reference.clone(), detail);
        needs_peer.push(img);
    }
    let missing = needs_peer;
    if missing.is_empty() {
        return Ok(());
    }
    let waiting = |img: &LockedImage, detail: &str| {
        if let Some(detail) = bundle_errors.get(&img.reference) {
            return ImageState::Failed {
                detail: detail.clone(),
            };
        }
        ImageState::Waiting {
            detail: detail.into(),
        }
    };
    let wait = |detail: &str| {
        for i in &missing {
            s.images.set(&i.reference, waiting(i, detail));
        }
    };
    let Some(fabric) = s.fabric.read().clone() else {
        wait("join a group to get job environments from its devices");
        return Ok(());
    };
    let peers: Vec<(DeviceId, String)> = s
        .peer_names
        .read()
        .iter()
        .filter(|(id, _)| fabric.is_connected(**id))
        .map(|(id, n)| (*id, n.clone()))
        .collect();
    if peers.is_empty() {
        wait("waiting for another device in your group to come online");
        return Ok(());
    }
    let wants: Vec<v1::ImageWant> = missing
        .iter()
        .map(|i| v1::ImageWant {
            reference: i.reference.clone(),
            id: i.id.clone(),
        })
        .collect();
    let mut offers: HashMap<String, Vec<(DeviceId, String, v1::ImageOffer)>> = HashMap::new();
    for (peer, name) in &peers {
        match nc_transfer::image_catalog(&fabric, *peer, wants.clone()).await {
            Ok(list) => {
                for o in list {
                    if wants
                        .iter()
                        .any(|w| w.id == o.id && w.reference == o.reference)
                    {
                        offers
                            .entry(o.id.clone())
                            .or_default()
                            .push((*peer, name.clone(), o));
                    }
                }
            }
            Err(e) => tracing::debug!(%peer, error = %e, "image catalog"),
        }
    }
    for img in &missing {
        let list = offers.remove(&img.id).unwrap_or_default();
        // Holders may have exported different (equally valid) archives: use the manifest
        // most of them offer.
        let mut by_manifest: HashMap<String, Vec<(DeviceId, String)>> = HashMap::new();
        for (p, n, o) in &list {
            if !o.preparing && !o.manifest_hash.is_empty() {
                by_manifest
                    .entry(o.manifest_hash.clone())
                    .or_default()
                    .push((*p, n.clone()));
            }
        }
        let Some((manifest, holders)) = by_manifest.into_iter().max_by_key(|(_, h)| h.len()) else {
            let preparing = list.iter().find(|(_, _, o)| o.preparing);
            let problem = list.iter().find(|(_, _, o)| !o.problem.is_empty());
            let state = match (preparing, problem) {
                (Some((_, n, _)), _) => ImageState::Preparing { from: n.clone() },
                (None, Some((_, n, o))) => {
                    waiting(img, &format!("{n} cannot send it: {}", o.problem))
                }
                (None, None) => waiting(img, "no device in your group has this environment yet"),
            };
            s.images.set(&img.reference, state);
            continue;
        };
        let size = list
            .iter()
            .find(|(_, _, o)| o.manifest_hash == manifest)
            .map_or(img.size, |(_, _, o)| o.size);
        let got = match too_little_space(size * FETCH_SPACE, free_space(s)) {
            Some(problem) => Err(anyhow::anyhow!(problem)),
            None => fetch_and_load(s, &sb, img, &manifest, &holders, size).await,
        };
        match got {
            Ok(()) => image_loaded(s, img),
            Err(e) => {
                tracing::warn!(image = %img.reference, error = %e, "could not get job image");
                s.images
                    .failed_at
                    .lock()
                    .insert(img.reference.clone(), Instant::now());
                s.images.set(
                    &img.reference,
                    ImageState::Failed {
                        detail: e.to_string(),
                    },
                );
            }
        }
    }
    Ok(())
}

#[derive(Deserialize)]
pub struct ImportCuda {
    path: PathBuf,
}

const CUDA_RELEASE_PART_BYTES: u64 = 1900 * 1024 * 1024;
const CUDA_MAX_ARCHIVE_BYTES: u64 = 16 * 1024 * 1024 * 1024;

fn cuda_archive_sources(first: &Path, size: u64, part_bytes: u64) -> Vec<(PathBuf, u64)> {
    if first.extension() != Some(std::ffi::OsStr::new("001")) {
        return vec![(first.to_owned(), size)];
    }
    (0..size.div_ceil(part_bytes))
        .map(|index| {
            let path = first.with_extension(format!("{:03}", index + 1));
            let expected = (size - index * part_bytes).min(part_bytes);
            (path, expected)
        })
        .collect()
}

pub async fn import_cuda(
    axum::extract::State(s): axum::extract::State<Shared>,
    axum::Json(req): axum::Json<ImportCuda>,
) -> Result<axum::http::StatusCode, crate::api::AppError> {
    use crate::api::AppError;
    let img = s
        .images
        .lock
        .as_ref()
        .and_then(|lock| {
            lock.images
                .iter()
                .find(|i| i.reference == PYTORCH_CUDA_IMAGE && i.gpu)
        })
        .cloned()
        .ok_or_else(|| AppError::invalid("This app build does not have a pinned CUDA runtime."))?;
    let sb = s.executor.sandbox().ok_or_else(|| {
        AppError::unavailable("Start the job engine before importing the runtime.")
    })?;
    let expected = img.archive_sha256.clone().ok_or_else(|| {
        AppError::invalid("This build needs the checksum for its matching CUDA archive.")
    })?;
    if !req.path.is_absolute() || !(1..=CUDA_MAX_ARCHIVE_BYTES).contains(&img.size) {
        return Err(AppError::invalid(
            "Select the matching Ncompute CUDA runtime archive.",
        ));
    }
    let sources = cuda_archive_sources(&req.path, img.size, CUDA_RELEASE_PART_BYTES);
    for (path, expected_bytes) in &sources {
        if !tokio::fs::metadata(path)
            .await
            .is_ok_and(|metadata| metadata.is_file() && metadata.len() == *expected_bytes)
        {
            return Err(AppError::invalid(format!(
                "Missing or incomplete runtime file: {}. Keep all downloaded parts in the same folder.",
                path.file_name().unwrap_or_default().to_string_lossy()
            )));
        }
    }
    let installing = s.images.install.clone().try_lock_owned().map_err(|_| {
        AppError::unavailable(
            "The engine is already preparing a job environment. Try again when it finishes.",
        )
    })?;
    s.images.set(&img.reference, ImageState::Loading);
    tokio::spawn(async move {
        let _installing = installing;
        let result: anyhow::Result<()> = async {
            tokio::fs::create_dir_all(&s.images.tmp).await?;
            let temp = tempfile::tempdir_in(&s.images.tmp)?;
            let staged = temp.path().join("runtime.tar");
            let mut dest = tokio::fs::File::create(&staged).await?;
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            let mut digest = ring::digest::Context::new(&ring::digest::SHA256);
            let mut buffer = vec![0; 1024 * 1024];
            for (path, expected_bytes) in sources {
                let mut source = tokio::fs::File::open(path).await?.take(expected_bytes + 1);
                let mut written = 0u64;
                loop {
                    let read = source.read(&mut buffer).await?;
                    if read == 0 {
                        break;
                    }
                    written += read as u64;
                    anyhow::ensure!(
                        written <= expected_bytes,
                        "The runtime file grew while reading it."
                    );
                    digest.update(&buffer[..read]);
                    dest.write_all(&buffer[..read]).await?;
                }
                anyhow::ensure!(
                    written == expected_bytes,
                    "The runtime file changed while reading it."
                );
            }
            anyhow::ensure!(
                hex::encode(digest.finish()) == expected,
                "The runtime archive checksum does not match this app build."
            );
            dest.sync_all().await?;
            drop(dest);
            load_verified_image(&sb, &staged, &img).await
        }
        .await;
        match result {
            Ok(()) => image_loaded(&s, &img),
            Err(error) => {
                tracing::warn!(image = %img.reference, %error, "runtime archive import failed");
                s.images
                    .failed_at
                    .lock()
                    .insert(img.reference.clone(), Instant::now());
                s.images.set(
                    &img.reference,
                    ImageState::Failed {
                        detail: error.to_string(),
                    },
                );
            }
        }
    });
    Ok(axum::http::StatusCode::ACCEPTED)
}

fn image_loaded(s: &Shared, img: &LockedImage) {
    s.images.set(&img.reference, ImageState::Ready);
    s.images.failed_at.lock().remove(&img.reference);
    s.executor.mark_image(&img.reference);
    s.heartbeat_now.notify_one();
}

async fn fetch_and_load(
    s: &Shared,
    sb: &nc_executor::Sandbox,
    img: &LockedImage,
    manifest_hex: &str,
    holders: &[(DeviceId, String)],
    size: u64,
) -> anyhow::Result<()> {
    let fabric = s
        .fabric
        .read()
        .clone()
        .ok_or_else(|| anyhow::anyhow!("not connected"))?;
    let hash = Hash32::from_hex(manifest_hex)?;
    let names: Vec<String> = holders.iter().map(|(_, n)| n.clone()).collect();
    let ids: Vec<DeviceId> = holders.iter().map(|(d, _)| *d).collect();
    tracing::info!(image = %img.reference, from = ?names, size, "getting job image from peers");
    s.images.set(
        &img.reference,
        ImageState::Downloading {
            done: 0,
            total: size,
            from: names.clone(),
        },
    );
    // Progress from the chunks that have arrived.
    let progress = {
        let s = s.clone();
        let reference = img.reference.clone();
        let names = names.clone();
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_secs(1)).await;
                let Ok(m) = s.cas.get_manifest(&hash) else {
                    continue;
                };
                let total = m.total_size().max(1);
                let chunks = m.chunk_set().len().max(1) as u64;
                let missing = s.cas.missing(&m).len() as u64;
                let done = total.saturating_mul(chunks - missing.min(chunks)) / chunks;
                s.images.set(
                    &reference,
                    ImageState::Downloading {
                        done,
                        total,
                        from: names.clone(),
                    },
                );
            }
        })
    };
    let t0 = Instant::now();
    let fetched = nc_transfer::fetch(&fabric, &s.cas, &ids, manifest_hex).await;
    // Wait for the progress task to be gone, or its last update could land after the
    // state below and show "downloading" while the image loads.
    progress.abort();
    let _ = progress.await;
    let st = fetched?;
    tracing::info!(image = %img.reference, bytes = st.bytes_on_wire, ms = t0.elapsed().as_millis() as u64, "job image transferred");

    s.images.set(&img.reference, ImageState::Loading);
    let dir = scratch(&s.images.tmp)?;
    let r = async {
        let cas = s.cas.clone();
        let d = dir.clone();
        let tar = tokio::task::spawn_blocking(move || -> anyhow::Result<PathBuf> {
            let m = cas.get_manifest(&hash)?;
            anyhow::ensure!(
                m.files.len() == 1 && m.files[0].path == ARCHIVE,
                "unexpected archive layout"
            );
            cas.materialize(&m, &d)?;
            Ok(d.join(ARCHIVE))
        })
        .await??;
        load_verified_image(sb, &tar, img).await
    }
    .await;
    let _ = std::fs::remove_dir_all(&dir);
    r
}

async fn load_verified_image(
    sb: &nc_executor::Sandbox,
    tar: &Path,
    img: &LockedImage,
) -> anyhow::Result<()> {
    let path = tar.to_owned();
    let pinned = img.clone();
    tokio::task::spawn_blocking(move || verify_archive(&path, &pinned)).await??;
    sb.load_image(tar).await?;
    let got = sb.image_id(&img.reference).await;
    if got.as_deref() != Some(img.id.as_str()) {
        let _ = sb.remove_image(&img.reference).await;
        anyhow::bail!(
            "loaded image id {got:?} does not match the pinned {}",
            img.id
        );
    }
    tracing::info!(image = %img.reference, id = %img.id, "job image verified and loaded");
    Ok(())
}

/// What an image archive (`docker save`, OCI layout) declares at its top level.
#[derive(Debug, PartialEq)]
pub struct ArchiveIndex {
    pub id: String,
    pub names: Vec<String>,
}

/// Normalise `docker.io/library/x:t` / `docker.io/ns/x:t` to the short form.
fn short_ref(r: &str) -> String {
    let r = r.strip_prefix("docker.io/").unwrap_or(r);
    r.strip_prefix("library/").unwrap_or(r).to_string()
}

/// The archive must hold exactly the pinned image and name nothing but its reference.
pub fn verify_archive(tar: &Path, img: &LockedImage) -> anyhow::Result<()> {
    let idx = archive_index(tar)?;
    anyhow::ensure!(
        idx.id == img.id,
        "archive holds {} but {} is pinned to {}",
        idx.id,
        img.reference,
        img.id
    );
    for n in &idx.names {
        anyhow::ensure!(
            short_ref(n) == short_ref(&img.reference),
            "archive would also name {n}"
        );
    }
    Ok(())
}

pub fn archive_index(tar: &Path) -> anyhow::Result<ArchiveIndex> {
    index_of(&mut std::fs::File::open(tar)?, |f, n| {
        f.seek(SeekFrom::Current(n as i64)).map(drop)
    })
}

/// What the archive read from `tar` declares; `skip` passes over bytes nobody needs.
fn index_of<R: Read>(
    tar: &mut R,
    skip: impl Fn(&mut R, u64) -> std::io::Result<()>,
) -> anyhow::Result<ArchiveIndex> {
    // The legacy manifest.json may carry tags as well.
    let [index, legacy] = read_tar_members(tar, skip, ["index.json", "manifest.json"])?;
    let index = index.ok_or_else(|| anyhow::anyhow!("not an OCI image archive (no index.json)"))?;
    let v: serde_json::Value = serde_json::from_slice(&index)?;
    let manifests = v["manifests"]
        .as_array()
        .ok_or_else(|| anyhow::anyhow!("index.json without manifests"))?;
    anyhow::ensure!(manifests.len() == 1, "archive must hold exactly one image");
    let id = manifests[0]["digest"]
        .as_str()
        .ok_or_else(|| anyhow::anyhow!("index.json: no digest"))?
        .to_string();
    let mut names = Vec::new();
    if let Some(n) = manifests[0]["annotations"]["io.containerd.image.name"].as_str() {
        names.push(n.to_string());
    }
    if let Some(m) = legacy {
        let v: serde_json::Value = serde_json::from_slice(&m)?;
        for e in v.as_array().into_iter().flatten() {
            for t in e["RepoTags"].as_array().into_iter().flatten() {
                if let Some(t) = t.as_str() {
                    names.push(t.to_string());
                }
            }
        }
    }
    Ok(ArchiveIndex { id, names })
}

/// Read small top-level members of a tar file (ustar/PAX), skipping over the rest.
fn read_tar_members<R: Read, const N: usize>(
    f: &mut R,
    skip: impl Fn(&mut R, u64) -> std::io::Result<()>,
    want: [&str; N],
) -> anyhow::Result<[Option<Vec<u8>>; N]> {
    let mut found = [const { None }; N];
    let mut header = [0u8; 512];
    let mut pax_name: Option<String> = None;
    while found.iter().any(Option::is_none) {
        if f.read_exact(&mut header).is_err() || header.iter().all(|b| *b == 0) {
            break;
        }
        let field = |a: usize, b: usize| {
            let raw = &header[a..b];
            let end = raw.iter().position(|c| *c == 0).unwrap_or(raw.len());
            String::from_utf8_lossy(&raw[..end]).into_owned()
        };
        let size = if header[124] & 0x80 != 0 {
            // base-256 (GNU) for large files
            header[125..136]
                .iter()
                .fold(0u64, |acc, b| (acc << 8) | u64::from(*b))
        } else {
            u64::from_str_radix(field(124, 136).trim(), 8).unwrap_or(0)
        };
        let typ = header[156];
        let prefix = field(345, 500);
        let mut name = field(0, 100);
        if !prefix.is_empty() {
            name = format!("{prefix}/{name}");
        }
        if let Some(p) = pax_name.take() {
            name = p;
        }
        let padded = size.div_ceil(512) * 512;
        if typ == b'x' {
            anyhow::ensure!(size < 1 << 20, "oversized PAX header");
            let mut buf = vec![0u8; size as usize];
            f.read_exact(&mut buf)?;
            skip(f, padded - size)?;
            for rec in String::from_utf8_lossy(&buf).lines() {
                if let Some((_, kv)) = rec.split_once(' ')
                    && let Some(v) = kv.strip_prefix("path=")
                {
                    pax_name = Some(v.to_string());
                }
            }
            continue;
        }
        let name = name.trim_start_matches("./");
        let member = want.iter().position(|w| *w == name);
        if let Some(i) = member.filter(|i| found[*i].is_none() && (typ == b'0' || typ == 0)) {
            anyhow::ensure!(size <= 4 << 20, "{name} is too large");
            let mut buf = vec![0u8; size as usize];
            f.read_exact(&mut buf)?;
            found[i] = Some(buf);
            skip(f, padded - size)?;
        } else {
            skip(f, padded)?;
        }
    }
    Ok(found)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn runtime_parts_follow_the_locked_size() {
        assert_eq!(
            cuda_archive_sources(Path::new("runtime.tar.001"), 10, 4),
            vec![
                (PathBuf::from("runtime.tar.001"), 4),
                (PathBuf::from("runtime.tar.002"), 4),
                (PathBuf::from("runtime.tar.003"), 2),
            ]
        );
        assert_eq!(
            cuda_archive_sources(Path::new("runtime.tar"), 10, 4),
            vec![(PathBuf::from("runtime.tar"), 10)]
        );
    }

    fn tar_with(entries: &[(&str, &[u8])]) -> tempfile::NamedTempFile {
        let mut out = Vec::new();
        for (name, data) in entries {
            let mut h = [0u8; 512];
            h[..name.len()].copy_from_slice(name.as_bytes());
            h[100..107].copy_from_slice(b"0000644");
            let size = format!("{:011o}", data.len());
            h[124..135].copy_from_slice(size.as_bytes());
            h[156] = b'0';
            h[257..262].copy_from_slice(b"ustar");
            out.extend_from_slice(&h);
            out.extend_from_slice(data);
            out.resize(out.len().div_ceil(512) * 512, 0);
        }
        out.extend_from_slice(&[0u8; 1024]);
        let f = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(f.path(), out).unwrap();
        f
    }

    fn locked() -> LockedImage {
        LockedImage {
            reference: "ncompute/worker-python:3.12-cpu".into(),
            id: format!("sha256:{}", "a".repeat(64)),
            gpu: false,
            size: 0,
            archive_sha256: None,
        }
    }

    fn index(id: &str, name: &str) -> Vec<u8> {
        serde_json::to_vec(&serde_json::json!({
            "schemaVersion": 2,
            "manifests": [{ "digest": id, "annotations": { "io.containerd.image.name": name } }]
        }))
        .unwrap()
    }

    #[test]
    fn accepts_the_pinned_image_under_its_own_name() {
        let img = locked();
        let t = tar_with(&[
            ("blobs/sha256/aaaa", b"layer bytes"),
            (
                "index.json",
                &index(&img.id, "docker.io/ncompute/worker-python:3.12-cpu"),
            ),
            (
                "manifest.json",
                br#"[{"RepoTags":["ncompute/worker-python:3.12-cpu"]}]"#,
            ),
        ]);
        verify_archive(t.path(), &img).unwrap();

        // The same archive as a stream, which cannot jump over the layers.
        let mut read = std::fs::File::open(t.path()).unwrap();
        let streamed = index_of(&mut read, |f, n| {
            std::io::copy(&mut f.by_ref().take(n), &mut std::io::sink()).map(drop)
        });
        assert_eq!(streamed.unwrap(), archive_index(t.path()).unwrap());
    }

    #[test]
    fn a_full_disk_is_named_before_any_copy_starts() {
        assert_eq!(too_little_space(5_100_000_000, Some(5_100_000_000)), None);
        assert_eq!(too_little_space(5_100_000_000, None), None);
        assert_eq!(
            too_little_space(5_100_000_000, Some(3_240_000_000)).as_deref(),
            Some("not enough free disk space (5.1 GB needed, 3.2 GB free)")
        );
    }

    #[test]
    fn rejects_another_image_or_extra_names() {
        let img = locked();
        let other = format!("sha256:{}", "b".repeat(64));
        let t = tar_with(&[(
            "index.json",
            &index(&other, "docker.io/ncompute/worker-python:3.12-cpu"),
        )]);
        assert!(verify_archive(t.path(), &img).is_err());

        // Right image, but loading it would also (re)tag another image.
        let t = tar_with(&[
            (
                "index.json",
                &index(&img.id, "docker.io/ncompute/worker-python:3.12-cpu"),
            ),
            ("manifest.json", br#"[{"RepoTags":["python:3.12-slim"]}]"#),
        ]);
        assert!(verify_archive(t.path(), &img).is_err());

        let t = tar_with(&[("manifest.json", b"[]")]);
        assert!(verify_archive(t.path(), &img).is_err());
    }

    #[test]
    fn lock_file_is_validated() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("images.lock.json");
        std::fs::write(
            &p,
            serde_json::to_vec(&serde_json::json!({"version": 1, "images": [locked()]})).unwrap(),
        )
        .unwrap();
        assert_eq!(ImageLock::load(&p).unwrap().images, vec![locked()]);
        std::fs::write(
            &p,
            r#"{"version":1,"images":[{"reference":"x:1","id":"sha256:short"}]}"#,
        )
        .unwrap();
        assert!(ImageLock::load(&p).is_err());
    }
}
