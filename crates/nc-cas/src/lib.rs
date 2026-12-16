//! Content-addressed store (`docs/architecture/07-storage-and-checkpoints.md` §1).
//!
//! - **Chunking**: FastCDC (min 256 KiB / avg 1 MiB / max 4 MiB), streamed, so files of
//!   any size are ingested with bounded memory, and unchanged regions of consecutive
//!   checkpoints deduplicate even when offsets shift.
//! - **Address**: BLAKE3 of the raw chunk bytes.
//! - **Storage**: `objects/ab/cd/<hex>`, a 16-byte header (magic, compression, raw length)
//!   followed by the payload (zstd level 3 when it saves ≥ 5%, raw otherwise).
//! - **Atomicity**: write to `tmp/`, fsync, rename. A crash never leaves a partial object
//!   under a valid name.
//! - **Verification**: every read that crosses a trust boundary re-hashes.
//! - **Garbage collection** ([`Cas::gc`]): mark and sweep from a set of manifests to keep
//!   (the control plane's retention list) plus every manifest stored or received within a
//!   grace period (a checkpoint not yet registered, a transfer in progress). An object is
//!   deleted only when no root references it **and** it was last written or deduplicated
//!   before the grace period: every dedup hit refreshes the object's mtime, so a chunk that
//!   a new checkpoint is reusing is never swept from under it.

pub mod files;

use nc_core::{
    Hash32,
    workspace::{validate_path, validate_paths},
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeSet, HashSet};
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, RwLock};
use std::time::{Duration, SystemTime};

pub const MIN_CHUNK: u32 = 256 * 1024;
pub const AVG_CHUNK: u32 = 1024 * 1024;
pub const MAX_CHUNK: u32 = 4 * 1024 * 1024;
/// Chunks of one parallel batch while storing files: at most this many, and about this many bytes.
const BATCH_CHUNKS: usize = 64;
const BATCH_BYTES: usize = 16 * 1024 * 1024;
const MAGIC: &[u8; 4] = b"NCO1";
const HEADER: usize = 16;

#[derive(Debug, thiserror::Error)]
pub enum CasError {
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
    #[error("object {0} not found")]
    Missing(Hash32),
    #[error("object {0} is corrupt: {1}")]
    Corrupt(Hash32, String),
    #[error("invalid manifest: {0}")]
    InvalidManifest(String),
    #[error("chunking: {0}")]
    Chunking(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Compression {
    None,
    Zstd,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileEntry {
    /// Portable relative path using `/` separators.
    pub path: String,
    pub size: u64,
    pub chunks: Vec<Hash32>,
}

/// A tree of files as chunk lists. Canonical JSON (sorted files, BTreeMap meta) → stable hash.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Manifest {
    pub format: String,
    pub files: Vec<FileEntry>,
    #[serde(default)]
    pub meta: serde_json::Value,
}

/// JSON with object keys sorted at every level, independent of serde_json's features.
fn canonical_json(v: serde_json::Value) -> serde_json::Value {
    match v {
        serde_json::Value::Object(map) => {
            let mut entries: Vec<(String, serde_json::Value)> = map.into_iter().collect();
            entries.sort_by(|a, b| a.0.cmp(&b.0));
            serde_json::Value::Object(
                entries
                    .into_iter()
                    .map(|(k, v)| (k, canonical_json(v)))
                    .collect(),
            )
        }
        serde_json::Value::Array(items) => {
            serde_json::Value::Array(items.into_iter().map(canonical_json).collect())
        }
        other => other,
    }
}

impl Manifest {
    pub fn total_size(&self) -> u64 {
        self.files.iter().map(|f| f.size).sum()
    }
    pub fn chunk_set(&self) -> BTreeSet<Hash32> {
        self.files
            .iter()
            .flat_map(|f| f.chunks.iter().copied())
            .collect()
    }
    /// Canonical bytes (what the manifest hash covers).
    pub fn canonical_bytes(&self) -> Vec<u8> {
        // Files are sorted at creation; `meta` keys are sorted here at every level. Do not rely
        // on serde_json's map type: a dependency can turn on its `preserve_order` feature for
        // the whole build (bson does), and then the same manifest would hash differently on
        // two builds of the agent.
        let mut c = self.clone();
        c.meta = canonical_json(std::mem::take(&mut c.meta));
        serde_json::to_vec(&c).unwrap_or_default()
    }
    pub fn hash(&self) -> Hash32 {
        Hash32(*blake3::hash(&self.canonical_bytes()).as_bytes())
    }
    pub fn from_bytes(b: &[u8]) -> Result<Self, CasError> {
        let m: Manifest =
            serde_json::from_slice(b).map_err(|e| CasError::InvalidManifest(e.to_string()))?;
        m.validate()?;
        Ok(m)
    }

    fn validate(&self) -> Result<(), CasError> {
        if self.format != "nc-manifest/1" {
            return Err(CasError::InvalidManifest(format!(
                "unknown format {}",
                self.format
            )));
        }
        validate_paths(self.files.iter().map(|f| f.path.as_str()))
            .map_err(CasError::InvalidManifest)?;
        self.files
            .iter()
            .try_fold(0u64, |total, file| total.checked_add(file.size))
            .ok_or_else(|| CasError::InvalidManifest("total size overflow".into()))?;
        Ok(())
    }
}

/// Statistics of one ingest (for checkpoint metrics: size and dedup).
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct IngestStats {
    pub files: u64,
    pub logical_bytes: u64,
    pub chunks: u64,
    /// Chunks that were not already present (actually written).
    pub new_chunks: u64,
    pub new_stored_bytes: u64,
}

/// Result of one [`Cas::gc`] pass.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct GcStats {
    /// Manifests that acted as roots (kept, or within the grace period) and are present.
    pub manifests_kept: u64,
    pub objects_kept: u64,
    /// Stored bytes still in use after the pass (headers included).
    pub bytes_kept: u64,
    pub objects_deleted: u64,
    pub bytes_freed: u64,
    /// Temporary files left by interrupted writes.
    pub tmp_deleted: u64,
}

#[derive(Debug)]
pub struct Cas {
    root: PathBuf,
    tmp_seq: AtomicU64,
    /// Writers (and dedup touches) share it; the sweep takes it exclusively, so an object
    /// cannot be touched between the sweep's age check and its delete.
    gc_lock: RwLock<()>,
    /// Stored bytes of all objects, or [`UNKNOWN`]. Counted once and then kept up to date:
    /// counting opens every folder of the store (seconds of work for tens of thousands of
    /// objects). Writers add to it under the shared lock, a sweep sets it.
    used: AtomicU64,
    /// Objects written since this store was opened.
    written: AtomicU64,
}

const UNKNOWN: u64 = u64::MAX;

impl Cas {
    pub fn open(root: impl Into<PathBuf>) -> Result<Self, CasError> {
        let root = root.into();
        fs::create_dir_all(root.join("objects"))?;
        fs::create_dir_all(root.join("tmp"))?;
        fs::create_dir_all(root.join("manifests"))?;
        Ok(Self {
            root,
            tmp_seq: AtomicU64::new(0),
            gc_lock: RwLock::new(()),
            used: AtomicU64::new(UNKNOWN),
            written: AtomicU64::new(0),
        })
    }

    fn shared(&self) -> std::sync::RwLockReadGuard<'_, ()> {
        self.gc_lock.read().unwrap_or_else(|e| e.into_inner())
    }

    fn marker(&self, h: &Hash32) -> PathBuf {
        self.root.join("manifests").join(h.to_hex())
    }

    /// Mark an existing object as just used (see the module docs on garbage collection).
    fn touch(path: &Path) {
        if let Ok(f) = fs::File::options().write(true).open(path) {
            let _ = f.set_modified(SystemTime::now());
        }
    }

    fn path(&self, h: &Hash32) -> PathBuf {
        let hex = h.to_hex();
        self.root
            .join("objects")
            .join(&hex[0..2])
            .join(&hex[2..4])
            .join(hex)
    }

    pub fn has(&self, h: &Hash32) -> bool {
        self.path(h).is_file()
    }

    fn write_object(
        &self,
        h: &Hash32,
        compression: Compression,
        raw_len: u64,
        payload: &[u8],
    ) -> Result<u64, CasError> {
        let dest = self.path(h);
        if dest.is_file() {
            Self::touch(&dest);
            return Ok(0);
        }
        let n = self.tmp_seq.fetch_add(1, Ordering::Relaxed);
        let tmp = self
            .root
            .join("tmp")
            .join(format!("{}-{}-{n}", h.to_hex(), std::process::id()));
        {
            let mut f = fs::File::create(&tmp)?;
            let mut header = [0u8; HEADER];
            header[0..4].copy_from_slice(MAGIC);
            header[4] = match compression {
                Compression::None => 0,
                Compression::Zstd => 1,
            };
            header[8..16].copy_from_slice(&raw_len.to_le_bytes());
            f.write_all(&header)?;
            f.write_all(payload)?;
            f.sync_all()?;
        }
        if let Some(parent) = dest.parent() {
            fs::create_dir_all(parent)?;
        }
        match fs::rename(&tmp, &dest) {
            Ok(()) => {
                let n = (HEADER + payload.len()) as u64;
                self.written.fetch_add(1, Ordering::Relaxed);
                // Two writers of one new object may both count it; the next sweep corrects that.
                if self.used.load(Ordering::Relaxed) != UNKNOWN {
                    self.used.fetch_add(n, Ordering::Relaxed);
                }
                Ok(n)
            }
            Err(_) if dest.is_file() => {
                let _ = fs::remove_file(&tmp); // a concurrent writer won the race
                Ok(0)
            }
            Err(e) => Err(e.into()),
        }
    }

    /// Store raw bytes; returns (hash, bytes newly written; 0 if already present).
    pub fn put_chunk(&self, data: &[u8]) -> Result<(Hash32, u64), CasError> {
        let _g = self.shared();
        self.put_chunk_locked(data)
    }

    fn put_chunk_locked(&self, data: &[u8]) -> Result<(Hash32, u64), CasError> {
        let h = Hash32(*blake3::hash(data).as_bytes());
        let dest = self.path(&h);
        if dest.is_file() {
            Self::touch(&dest);
            return Ok((h, 0));
        }
        let z = zstd::bulk::compress(data, 3)?;
        let written = if z.len() * 100 < data.len() * 95 {
            self.write_object(&h, Compression::Zstd, data.len() as u64, &z)?
        } else {
            self.write_object(&h, Compression::None, data.len() as u64, data)?
        };
        Ok((h, written))
    }

    /// Stored form (for network transfer without re-compressing): (compression, raw_len, payload).
    pub fn read_stored(&self, h: &Hash32) -> Result<(Compression, u64, Vec<u8>), CasError> {
        let mut f = fs::File::open(self.path(h)).map_err(|_| CasError::Missing(*h))?;
        let mut header = [0u8; HEADER];
        f.read_exact(&mut header)?;
        if &header[0..4] != MAGIC {
            return Err(CasError::Corrupt(*h, "bad magic".into()));
        }
        let compression = match header[4] {
            0 => Compression::None,
            1 => Compression::Zstd,
            x => return Err(CasError::Corrupt(*h, format!("unknown compression {x}"))),
        };
        let raw_len = u64::from_le_bytes(header[8..16].try_into().unwrap_or_default());
        let mut payload = Vec::new();
        f.read_to_end(&mut payload)?;
        Ok((compression, raw_len, payload))
    }

    fn decode(
        h: &Hash32,
        compression: Compression,
        raw_len: u64,
        payload: &[u8],
    ) -> Result<Vec<u8>, CasError> {
        if raw_len > u64::from(MAX_CHUNK) * 4 {
            return Err(CasError::Corrupt(*h, "declared size too large".into()));
        }
        let raw = match compression {
            Compression::None => payload.to_vec(),
            Compression::Zstd => zstd::bulk::decompress(payload, raw_len as usize)
                .map_err(|e| CasError::Corrupt(*h, e.to_string()))?,
        };
        if raw.len() as u64 != raw_len || blake3::hash(&raw).as_bytes() != &h.0 {
            return Err(CasError::Corrupt(*h, "hash mismatch".into()));
        }
        Ok(raw)
    }

    /// Read + verify a chunk.
    pub fn get_chunk(&self, h: &Hash32) -> Result<Vec<u8>, CasError> {
        let (c, len, payload) = self.read_stored(h)?;
        Self::decode(h, c, len, &payload)
    }

    /// Accept a chunk received from a peer in stored form. Verified before it is kept.
    pub fn put_stored(
        &self,
        h: &Hash32,
        compression: Compression,
        raw_len: u64,
        payload: &[u8],
    ) -> Result<u64, CasError> {
        let _g = self.shared();
        let dest = self.path(h);
        if dest.is_file() {
            Self::touch(&dest);
            return Ok(0);
        }
        Self::decode(h, compression, raw_len, payload)?;
        self.write_object(h, compression, raw_len, payload)
    }

    /// Cut `src` into chunks as the next file of `i`. Files are read and cut in order here;
    /// hashing, compressing and storing a batch of chunks (usually most of the time) uses
    /// several cores.
    fn ingest_file(&self, i: &mut Ingest, path: String, src: impl Read) -> Result<(), CasError> {
        i.files.push(FileEntry {
            path,
            size: 0,
            chunks: Vec::new(),
        });
        for c in fastcdc::v2020::StreamCDC::new(src, MIN_CHUNK, AVG_CHUNK, MAX_CHUNK) {
            let c = c.map_err(|e| CasError::Chunking(e.to_string()))?;
            i.batch_bytes += c.data.len();
            i.batch.push((i.files.len() - 1, c.data));
            if i.batch_bytes >= BATCH_BYTES || i.batch.len() >= BATCH_CHUNKS {
                self.store_batch(i)?;
            }
        }
        Ok(())
    }

    /// Store the chunks of the batch and append them to their files, in order.
    fn store_batch(&self, i: &mut Ingest) -> Result<(), CasError> {
        let stored = parallel(i.batch.as_slice(), |(_, data)| self.put_chunk_locked(data))?;
        // Equal chunks of one batch may be written side by side; they count as new once.
        let mut seen = HashSet::new();
        for ((file, data), (h, written)) in i.batch.drain(..).zip(stored) {
            let e = &mut i.files[file];
            e.size += data.len() as u64;
            e.chunks.push(h);
            i.stats.chunks += 1;
            if written > 0 && seen.insert(h) {
                i.stats.new_chunks += 1;
                i.stats.new_stored_bytes += written;
            }
        }
        i.batch_bytes = 0;
        Ok(())
    }

    fn ingest_done(
        &self,
        mut i: Ingest,
        meta: serde_json::Value,
    ) -> Result<(Manifest, IngestStats), CasError> {
        self.store_batch(&mut i)?;
        i.stats.files = i.files.len() as _;
        i.stats.logical_bytes = i.files.iter().map(|e| e.size).sum();
        Ok((
            Manifest {
                format: "nc-manifest/1".into(),
                files: i.files,
                meta,
            },
            i.stats,
        ))
    }

    /// Chunk every regular file under `dir` into the store and return the manifest.
    pub fn ingest_dir(
        &self,
        dir: &Path,
        meta: serde_json::Value,
    ) -> Result<(Manifest, IngestStats), CasError> {
        self.ingest_open_dir(&files::open_root(dir)?, meta)
    }

    pub fn ingest_open_dir(
        &self,
        dir: &files::Dir,
        meta: serde_json::Value,
    ) -> Result<(Manifest, IngestStats), CasError> {
        let _g = self.shared();
        let mut files = Vec::new();
        collect_files(dir, "", &mut files)?;
        validate_paths(files.iter().map(String::as_str)).map_err(CasError::InvalidManifest)?;
        files.sort();
        let mut i = Ingest::default();
        for rel in files {
            let f = files::open_regular(dir, &rel)?;
            self.ingest_file(&mut i, rel, f)?;
        }
        self.ingest_done(i, meta)
    }

    /// Store what `src` gives as the only file of a new tree, named `path`: no copy of it on
    /// the disk is needed first. An error of `src` is an error here, never a shorter file.
    pub fn ingest_reader(
        &self,
        path: &str,
        src: impl Read,
        meta: serde_json::Value,
    ) -> Result<(Manifest, IngestStats), CasError> {
        validate_paths([path]).map_err(CasError::InvalidManifest)?;
        let _g = self.shared();
        let mut i = Ingest::default();
        self.ingest_file(&mut i, path.into(), src)?;
        self.ingest_done(i, meta)
    }

    /// Store the manifest itself as an object; returns its hash (identity of the tree).
    ///
    /// Also records the manifest as a GC root candidate: it stays a root for the grace period
    /// even if no retention list names it yet.
    /// Store a manifest received from a peer exactly as sent, under the hash of those bytes
    /// (verified here). Re-encoding it could change the bytes, and so the hash it is known by.
    pub fn put_manifest_bytes(&self, h: &Hash32, bytes: &[u8]) -> Result<Manifest, CasError> {
        if blake3::hash(bytes).as_bytes() != &h.0 {
            return Err(CasError::InvalidManifest(
                "manifest bytes do not match their hash".into(),
            ));
        }
        let m = Manifest::from_bytes(bytes)?;
        let _g = self.shared();
        self.write_object(h, Compression::None, bytes.len() as u64, bytes)?;
        let marker = self.marker(h);
        if marker.is_file() {
            Self::touch(&marker);
        } else {
            fs::write(&marker, b"")?;
        }
        Ok(m)
    }

    pub fn put_manifest(&self, m: &Manifest) -> Result<Hash32, CasError> {
        let _g = self.shared();
        let bytes = m.canonical_bytes();
        let h = Hash32(*blake3::hash(&bytes).as_bytes());
        self.write_object(&h, Compression::None, bytes.len() as u64, &bytes)?;
        let marker = self.marker(&h);
        if marker.is_file() {
            Self::touch(&marker);
        } else {
            fs::write(&marker, b"")?;
        }
        Ok(h)
    }

    /// Manifests stored here (from their markers), with the time each was last stored.
    pub fn manifests(&self) -> Result<Vec<(Hash32, SystemTime)>, CasError> {
        let mut out = Vec::new();
        for e in fs::read_dir(self.root.join("manifests"))? {
            let e = e?;
            let Ok(h) = Hash32::from_hex(&e.file_name().to_string_lossy()) else {
                continue;
            };
            let at = e.metadata()?.modified()?;
            out.push((h, at));
        }
        Ok(out)
    }

    /// The manifest and every chunk it names are present (not re-hashed).
    pub fn holds(&self, h: &Hash32) -> bool {
        match self.get_manifest(h) {
            Ok(m) => m.chunk_set().iter().all(|c| self.has(c)),
            Err(_) => false,
        }
    }

    /// Mark and sweep. Roots: `keep`, plus every manifest stored within `grace`. Objects not
    /// reachable from a root and not written or deduplicated within `grace` are deleted, as
    /// are markers of manifests that are no longer roots and leftover temporary files.
    pub fn gc(&self, keep: &HashSet<Hash32>, grace: Duration) -> Result<GcStats, CasError> {
        let _g = self.gc_lock.write().unwrap_or_else(|e| e.into_inner());
        // Counted again if this pass ends early.
        self.used.store(UNKNOWN, Ordering::Relaxed);
        let now = SystemTime::now();
        let old = |t: SystemTime| now.duration_since(t).is_ok_and(|age| age >= grace);
        let mut stats = GcStats::default();

        let mut roots: HashSet<Hash32> = keep.clone();
        for (h, at) in self.manifests()? {
            if !old(at) {
                roots.insert(h);
            } else if !keep.contains(&h) {
                let _ = fs::remove_file(self.marker(&h));
            }
        }
        let mut live: HashSet<Hash32> = HashSet::new();
        for h in &roots {
            // A root whose manifest is gone or unreadable protects nothing.
            if let Ok(m) = self.get_manifest(h) {
                stats.manifests_kept += 1;
                live.insert(*h);
                live.extend(m.chunk_set());
            }
        }

        let objects = self.root.join("objects");
        let mut stack = vec![objects.clone()];
        while let Some(dir) = stack.pop() {
            let mut empty = true;
            for e in fs::read_dir(&dir)? {
                let e = e?;
                let p = e.path();
                let md = e.metadata()?;
                if md.is_dir() {
                    stack.push(p);
                    empty = false;
                    continue;
                }
                let reachable = Hash32::from_hex(&e.file_name().to_string_lossy())
                    .is_ok_and(|h| live.contains(&h));
                // A delete that fails (a scanner holding the file) is retried next pass.
                if reachable || !old(md.modified()?) || fs::remove_file(&p).is_err() {
                    stats.objects_kept += 1;
                    stats.bytes_kept += md.len();
                    empty = false;
                } else {
                    stats.objects_deleted += 1;
                    stats.bytes_freed += md.len();
                }
            }
            // Folders left empty would be opened again by every later pass.
            if empty && dir != objects {
                let _ = fs::remove_dir(&dir);
            }
        }
        for e in fs::read_dir(self.root.join("tmp"))? {
            let e = e?;
            if old(e.metadata()?.modified()?) && fs::remove_file(e.path()).is_ok() {
                stats.tmp_deleted += 1;
            }
        }
        self.used.store(stats.bytes_kept, Ordering::Relaxed);
        Ok(stats)
    }

    /// Objects written since this store was opened (not those it already had).
    pub fn written(&self) -> u64 {
        self.written.load(Ordering::Relaxed)
    }

    /// Stored bytes of all objects (headers included).
    pub fn usage(&self) -> Result<u64, CasError> {
        let known = || Some(self.used.load(Ordering::Relaxed)).filter(|n| *n != UNKNOWN);
        if let Some(n) = known() {
            return Ok(n);
        }
        let _g = self.gc_lock.write().unwrap_or_else(|e| e.into_inner());
        if let Some(n) = known() {
            return Ok(n); // counted while this call waited
        }
        let mut total = 0;
        let mut stack = vec![self.root.join("objects")];
        while let Some(dir) = stack.pop() {
            for e in fs::read_dir(&dir)? {
                let e = e?;
                let md = e.metadata()?;
                if md.is_dir() {
                    stack.push(e.path());
                } else {
                    total += md.len();
                }
            }
        }
        self.used.store(total, Ordering::Relaxed);
        Ok(total)
    }

    pub fn get_manifest(&self, h: &Hash32) -> Result<Manifest, CasError> {
        Manifest::from_bytes(&self.get_chunk(h)?)
    }

    /// Chunks of `m` this store lacks (drives dedup and resumable transfer).
    pub fn missing(&self, m: &Manifest) -> Vec<Hash32> {
        m.chunk_set().into_iter().filter(|h| !self.has(h)).collect()
    }

    /// Re-hash every chunk of the manifest.
    pub fn verify(&self, m: &Manifest) -> Result<u64, CasError> {
        let mut seen = HashSet::new();
        let mut bytes = 0u64;
        for f in &m.files {
            let mut size = 0u64;
            for h in &f.chunks {
                let len = if seen.insert(*h) {
                    self.get_chunk(h)?.len() as u64
                } else {
                    self.read_stored(h)?.1
                };
                size += len;
            }
            if size != f.size {
                return Err(CasError::InvalidManifest(format!(
                    "{}: size {} ≠ chunks {}",
                    f.path, f.size, size
                )));
            }
            bytes += size;
        }
        Ok(bytes)
    }

    /// Write the tree into `dest` (which must not escape; paths validated). Verifies chunks.
    pub fn materialize(&self, m: &Manifest, dest: &Path) -> Result<(), CasError> {
        fs::create_dir_all(dest)?;
        self.materialize_into(m, &files::open_root(dest)?)
    }

    /// Files are written by several threads and not flushed to the disk one by one: the copy is
    /// a job's working folder or a temporary file, rebuilt from the store after a power loss.
    pub fn materialize_into(&self, m: &Manifest, dest: &files::Dir) -> Result<(), CasError> {
        m.validate()?;
        let parents: BTreeSet<&Path> = m
            .files
            .iter()
            .filter_map(|f| Path::new(&f.path).parent())
            .filter(|p| !p.as_os_str().is_empty())
            .collect();
        for p in parents {
            dest.create_dir_all(p)?;
        }
        parallel(&m.files, |f| self.materialize_file(f, dest))?;
        Ok(())
    }

    fn materialize_file(&self, f: &FileEntry, dest: &files::Dir) -> Result<(), CasError> {
        let mut out = files::create_regular(dest, Path::new(&f.path))?;
        let mut remaining = f.size;
        for h in &f.chunks {
            let chunk = self.get_chunk(h)?;
            remaining = remaining.checked_sub(chunk.len() as u64).ok_or_else(|| {
                CasError::InvalidManifest(format!("{}: file exceeds declared size", f.path))
            })?;
            out.write_all(&chunk)?;
        }
        if remaining != 0 {
            return Err(CasError::InvalidManifest(format!(
                "{}: file is shorter than declared",
                f.path
            )));
        }
        Ok(())
    }

    /// The content of one file as a stream: each chunk is read and verified as it is needed.
    pub fn read_file(self: &Arc<Self>, f: &FileEntry) -> FileReader {
        FileReader {
            cas: self.clone(),
            chunks: f.chunks.clone().into_iter(),
            current: std::io::Cursor::new(Vec::new()),
        }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }
}

/// Files being stored, and the chunks read but not stored yet (file index, bytes).
#[derive(Default)]
struct Ingest {
    files: Vec<FileEntry>,
    batch: Vec<(usize, Vec<u8>)>,
    batch_bytes: usize,
    stats: IngestStats,
}

/// A file of a manifest read straight from the store ([`Cas::read_file`]).
pub struct FileReader {
    cas: Arc<Cas>,
    chunks: std::vec::IntoIter<Hash32>,
    current: std::io::Cursor<Vec<u8>>,
}

impl Read for FileReader {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        loop {
            let n = self.current.read(buf)?;
            if n > 0 || buf.is_empty() {
                return Ok(n);
            }
            let Some(h) = self.chunks.next() else {
                return Ok(0);
            };
            let chunk = self.cas.get_chunk(&h).map_err(std::io::Error::other)?;
            self.current = std::io::Cursor::new(chunk);
        }
    }
}

/// Threads for hashing, compressing and copying: half the processors, at most 4, so the owner's
/// own programs keep room.
fn threads() -> usize {
    std::thread::available_parallelism().map_or(1, |n| (n.get() / 2).clamp(1, 4))
}

/// `f` of every item, on several threads, results in the items' order. The first error (in
/// time) stops the rest.
fn parallel<T: Sync, R: Send>(
    items: &[T],
    f: impl Fn(&T) -> Result<R, CasError> + Sync,
) -> Result<Vec<R>, CasError> {
    let n = threads().min(items.len());
    if n <= 1 {
        return items.iter().map(f).collect();
    }
    let (next, failed) = (AtomicUsize::new(0), AtomicBool::new(false));
    let parts = std::thread::scope(|scope| {
        let workers: Vec<_> = (0..n)
            .map(|_| {
                scope.spawn(|| {
                    let mut done = Vec::new();
                    while !failed.load(Ordering::Relaxed) {
                        let i = next.fetch_add(1, Ordering::Relaxed);
                        let Some(item) = items.get(i) else { break };
                        match f(item) {
                            Ok(r) => done.push((i, r)),
                            Err(e) => {
                                failed.store(true, Ordering::Relaxed);
                                return Err(e);
                            }
                        }
                    }
                    Ok(done)
                })
            })
            .collect();
        workers
            .into_iter()
            .map(|w| {
                w.join()
                    .unwrap_or_else(|_| Err(CasError::Chunking("a store thread panicked".into())))
            })
            .collect::<Vec<_>>()
    });
    let mut all = Vec::with_capacity(items.len());
    for p in parts {
        all.extend(p?);
    }
    all.sort_unstable_by_key(|(i, _)| *i);
    Ok(all.into_iter().map(|(_, r)| r).collect())
}

fn collect_files(dir: &files::Dir, base: &str, out: &mut Vec<String>) -> Result<(), CasError> {
    use files::DirExt;
    for e in dir.entries()? {
        let e = e?;
        let ft = e.file_type()?;
        if !ft.is_dir() && !ft.is_file() {
            continue;
        }
        let name = e
            .file_name()
            .into_string()
            .map_err(|_| CasError::InvalidManifest("filename is not UTF-8".into()))?;
        let rel = if base.is_empty() {
            name.clone()
        } else {
            format!("{base}/{name}")
        };
        validate_path(&rel).map_err(CasError::InvalidManifest)?;
        if ft.is_dir() {
            collect_files(&dir.open_dir_nofollow(&name)?, &rel, out)?;
        } else {
            out.push(rel);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;
