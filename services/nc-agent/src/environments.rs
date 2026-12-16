//! Package environments and large shared objects on this computer (ADR-0029, ADR-0033,
//! ADR-0035).
//!
//! An installed environment is one archive in the content store (`env.tar`), shared with the
//! group like any object. Here it is unpacked once into a volume on the engine's own disk and
//! mounted read-only into every job that lists the same packages: thousands of small files
//! never cross the Windows folder share, and the next job starts without any copying.
//!
//! - The archive comes from a group member's job, so it is rewritten on the way in: plain
//!   files and folders with clean relative paths only, owned by root, without special modes.
//! - `environments.json` lists the volumes that were filled completely. Anything else with
//!   this agent's label (an interrupted fill) is removed by [`collect`].
//! - A volume not used for [`KEEP_UNUSED`], or above the owner's storage cap, is removed; the
//!   archive in the store refills it in seconds.
//! - A large object a job reads (an AI model, say) is kept the same way. Through the Windows
//!   folder share a job reads it at some 80 MB/s, memory-mapped at 8 MB/s, and every time
//!   again. From the engine's disk it is read once and then comes out of memory, which the
//!   engine gives back when something else needs it. Its volume also goes when the group
//!   no longer keeps the object.

use crate::state::Shared;
use bytes::Bytes;
use chrono::{DateTime, Utc};
use nc_cas::{FileEntry, Manifest};
use nc_core::Hash32;
use nc_core::environment::ENV_ARCHIVE;
use nc_executor::Sandbox;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use tokio::sync::mpsc;

pub const KEEP_UNUSED: chrono::Duration = chrono::Duration::days(7);
/// Above the storage cap, only volumes idle for this long are removed: a job that is being
/// placed again should find its environment.
const IDLE_BEFORE_EVICTION: chrono::Duration = chrono::Duration::minutes(10);

/// Objects from this size on are kept on the engine's disk; smaller ones are copied faster than
/// a volume is made.
const LARGE_OBJECT: u64 = 16 << 20;
/// Room to leave on the disk: a copy that only saves time must not fill it.
pub const DISK_RESERVE: u64 = 2 << 30;
/// On these systems the engine runs in a virtual machine and reaches this computer's folders
/// through a share. On Linux it reads them directly, at full speed.
const SLOW_SHARE: bool = cfg!(any(windows, target_os = "macos"));

/// What a volume holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Content {
    /// An installed package environment: one archive, unpacked.
    Packages,
    /// A shared object: its files as they are.
    Object,
}

impl Content {
    fn key(self, hash: &str) -> String {
        match self {
            Self::Packages => hash.to_string(),
            Self::Object => format!("{OBJECT}{hash}"),
        }
    }
    fn label(self) -> &'static str {
        match self {
            Self::Packages => "env",
            Self::Object => "obj",
        }
    }
}

/// Starts the key of an object's entry; the manifest hash follows.
const OBJECT: &str = "object:";

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Entry {
    volume: String,
    bytes: u64,
    last_used: DateTime<Utc>,
    #[serde(skip)]
    users: usize,
}

pub struct Environments {
    path: PathBuf,
    entries: Mutex<BTreeMap<String, Entry>>,
    /// One fill at a time; held by `collect` too, so it never sees a volume being filled.
    filling: Arc<tokio::sync::Mutex<()>>,
}

/// A job uses the volume: it is kept while this lives.
pub struct InUse {
    s: Shared,
    key: String,
    pub volume: String,
}

impl Drop for InUse {
    fn drop(&mut self) {
        let e = &self.s.environments;
        if let Some(x) = e.entries.lock().get_mut(&self.key) {
            x.users = x.users.saturating_sub(1);
            x.last_used = Utc::now();
        }
        e.save();
    }
}

impl Environments {
    pub fn new(data_dir: &Path) -> Self {
        let path = data_dir.join("environments.json");
        let entries = std::fs::read(&path)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        Self {
            path,
            entries: Mutex::new(entries),
            filling: Arc::default(),
        }
    }

    fn save(&self) {
        let Ok(b) = serde_json::to_vec(&*self.entries.lock()) else {
            return;
        };
        let tmp = self.path.with_extension("tmp");
        if std::fs::write(&tmp, b).is_ok() {
            let _ = std::fs::rename(&tmp, &self.path);
        }
    }

    fn take(&self, key: &str) -> Option<String> {
        let mut entries = self.entries.lock();
        let e = entries.get_mut(key)?;
        e.users += 1;
        e.last_used = Utc::now();
        Some(e.volume.clone())
    }

    /// Unpacked bytes on this computer.
    pub fn bytes(&self) -> u64 {
        self.entries.lock().values().map(|e| e.bytes).sum()
    }

    /// Keys to remove now: unused for long, objects that are `gone` from this computer's store,
    /// or the least recently used ones `over` bytes above the cap.
    fn to_remove(&self, over: u64, now: DateTime<Utc>, gone: impl Fn(&str) -> bool) -> Vec<String> {
        let entries = self.entries.lock();
        let mut idle: Vec<_> = entries.iter().filter(|(_, e)| e.users == 0).collect();
        idle.sort_by_key(|(_, e)| e.last_used);
        let mut left = over;
        idle.into_iter()
            .filter(|(k, e)| {
                let idle_for = now - e.last_used;
                let released = || k.strip_prefix(OBJECT).is_some_and(&gone);
                let remove = idle_for > KEEP_UNUSED
                    || (idle_for > IDLE_BEFORE_EVICTION && (left > 0 || released()));
                if remove {
                    left = left.saturating_sub(e.bytes);
                }
                remove
            })
            .map(|(h, _)| h.clone())
            .collect()
    }
}

/// Whether the object `m` is kept on the engine's disk rather than copied into the job's folder:
/// it is large, the copy would help, and it fits under the owner's storage cap and on the disk.
pub async fn suits(s: &Shared, m: &Manifest) -> bool {
    let size = m.total_size();
    if !SLOW_SHARE || size < LARGE_OBJECT {
        return false;
    }
    let cap = s.policy.read().storage.max_bytes;
    if cap > 0 {
        let cas = s.cas.clone();
        let stored = tokio::task::spawn_blocking(move || cas.usage()).await;
        let Ok(Ok(stored)) = stored else { return false };
        if stored + s.environments.bytes() + size > cap {
            return false;
        }
    }
    free_space(s).is_none_or(|f| f >= size + DISK_RESERVE)
}

/// Free bytes on the disk of the agent's folder, once measured.
pub fn free_space(s: &Shared) -> Option<u64> {
    s.live
        .read()
        .as_ref()
        .map(|l| l.sample.storage.data_volume_available_bytes)
}

/// The volume with `content` of the manifest `manifest_hash` (already in the store), filled now
/// if this computer does not have it. `image` is any local image.
pub async fn acquire(
    s: &Shared,
    sandbox: &Sandbox,
    image: &str,
    content: Content,
    manifest_hash: &str,
) -> Result<InUse, String> {
    // In its own task: a job stopped meanwhile must not leave a half-filled volume.
    let (s, sandbox, image, hash) = (
        s.clone(),
        sandbox.clone(),
        image.to_string(),
        manifest_hash.to_string(),
    );
    tokio::spawn(async move {
        let _one = s.environments.filling.clone().lock_owned().await;
        let key = content.key(&hash);
        if let Some(volume) = s.environments.take(&key) {
            let found = InUse {
                s: s.clone(),
                key: key.clone(),
                volume,
            };
            if sandbox.has_volume(&found.volume).await {
                return Ok(found);
            }
            drop(found); // the engine was reset or replaced: unpack again
        }
        let t = std::time::Instant::now();
        let h = Hash32::from_hex(&hash).map_err(|e| e.to_string())?;
        let owner = s.executor.owner.clone();
        let volume = format!(
            "nc-{}-{}-{}",
            content.label(),
            owner.get(..8).unwrap_or(&owner),
            &hash[..24]
        );
        let (tx, rx) = mpsc::channel::<Bytes>(8);
        let cas = s.cas.clone();
        let unpack = tokio::task::spawn_blocking(move || -> Result<u64, String> {
            let m = cas.get_manifest(&h).map_err(|e| e.to_string())?;
            let mut out = std::io::BufWriter::with_capacity(1 << 20, Pipe(tx));
            if content == Content::Object {
                let bytes = tree(&m, |f| cas.read_file(f), &mut out).map_err(|e| e.to_string())?;
                out.flush().map_err(|e| e.to_string())?;
                return Ok(bytes);
            }
            let [f] = m.files.as_slice() else {
                return Err("the installed packages are in an unknown format".into());
            };
            if f.path != ENV_ARCHIVE {
                return Err("the installed packages are in an unknown format".into());
            }
            let bytes = rewrite(cas.read_file(f), &mut out).map_err(|e| e.to_string())?;
            out.flush().map_err(|e| e.to_string())?;
            Ok(bytes)
        });
        let stream =
            futures::stream::unfold(rx, |mut rx| async move { rx.recv().await.map(|b| (b, rx)) });
        let filled = sandbox.fill_volume(&owner, &volume, &image, stream).await;
        let read = unpack.await.map_err(|e| e.to_string())?;
        // The archive's own error explains more than the engine's "unexpected end".
        let what = match content {
            Content::Packages => "unpacking the packages",
            Content::Object => "copying the object to the engine's disk",
        };
        let bytes = match (read, filled) {
            (Ok(bytes), Ok(())) => bytes,
            (Ok(_), Err(e)) => return Err(format!("{what} failed: {e}")),
            (Err(e), filled) => {
                if filled.is_ok() {
                    let _ = sandbox.remove_volume(&volume).await;
                }
                return Err(format!("{what} failed: {e}"));
            }
        };
        tracing::info!(%volume, bytes, ms = t.elapsed().as_millis() as u64, "volume filled");
        s.environments.entries.lock().insert(
            key.clone(),
            Entry {
                volume: volume.clone(),
                bytes,
                last_used: Utc::now(),
                users: 1,
            },
        );
        s.environments.save();
        Ok(InUse {
            s: s.clone(),
            key,
            volume,
        })
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Remove volumes not needed any more, and `over` bytes' worth of idle ones when the owner's
/// storage cap is exceeded. Also removes what an interrupted fill left behind.
pub async fn collect(s: &Shared, over: u64) {
    let Some(sandbox) = s.executor.sandbox() else {
        return;
    };
    let Ok(_one) = s.environments.filling.try_lock() else {
        return; // being used right now; the next pass will do
    };
    let mut changed = false;
    let released = |hash: &str| Hash32::from_hex(hash).is_ok_and(|h| !s.cas.has(&h));
    for hash in s.environments.to_remove(over, Utc::now(), released) {
        let Some(volume) = s
            .environments
            .entries
            .lock()
            .get(&hash)
            .map(|e| e.volume.clone())
        else {
            continue;
        };
        let gone =
            sandbox.remove_volume(&volume).await.is_ok() || !sandbox.has_volume(&volume).await;
        if gone {
            tracing::info!(%volume, "volume removed from this computer");
            s.environments.entries.lock().remove(&hash);
            changed = true;
        }
    }
    if changed {
        s.environments.save();
    }
    if let Ok(volumes) = sandbox.list_volumes(&s.executor.owner).await {
        for v in volumes {
            let known = s
                .environments
                .entries
                .lock()
                .values()
                .any(|e| e.volume == v);
            if !known && sandbox.remove_volume(&v).await.is_ok() {
                tracing::info!(volume = %v, "removed an unfinished volume");
            }
        }
    }
}

struct Pipe(mpsc::Sender<Bytes>);

impl Write for Pipe {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0
            .blocking_send(Bytes::copy_from_slice(buf))
            .map_err(|_| std::io::Error::other("the engine stopped reading"))?;
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Write the files of a manifest as a tar archive. Returns their bytes. Like in a job's folder on
/// the share, every file is readable and may be executed.
fn tree<R: Read>(
    m: &Manifest,
    read: impl Fn(&FileEntry) -> R,
    to: impl Write,
) -> std::io::Result<u64> {
    let mut out = tar::Builder::new(to);
    let header = |kind, size| {
        let mut h = tar::Header::new_gnu();
        h.set_entry_type(kind);
        h.set_mode(0o755);
        h.set_uid(0);
        h.set_gid(0);
        h.set_mtime(0);
        h.set_size(size);
        h
    };
    let mut folders = BTreeSet::new();
    for f in &m.files {
        let parents = Path::new(&f.path).ancestors().skip(1);
        folders.extend(parents.filter(|p| !p.as_os_str().is_empty()));
    }
    for d in folders {
        out.append_data(
            &mut header(tar::EntryType::Directory, 0),
            d,
            std::io::empty(),
        )?;
    }
    for f in &m.files {
        let mut counted = Counted(read(f), 0);
        let mut h = header(tar::EntryType::Regular, f.size);
        out.append_data(&mut h, &f.path, (&mut counted).take(f.size))?;
        if counted.1 != f.size {
            return Err(std::io::Error::other(format!(
                "{}: file is shorter than declared",
                f.path
            )));
        }
    }
    out.into_inner()?.flush()?;
    Ok(m.total_size())
}

/// Counts what is read: an archive whose file ends early would be broken from there on.
struct Counted<R>(R, u64);

impl<R: Read> Read for Counted<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = self.0.read(buf)?;
        self.1 += n as u64;
        Ok(n)
    }
}

/// Copy a tar archive, keeping only what a package tree needs. Returns the files' bytes.
fn rewrite(from: impl Read, to: impl Write) -> std::io::Result<u64> {
    let refuse = |what: String| std::io::Error::new(std::io::ErrorKind::InvalidData, what);
    let mut archive = tar::Archive::new(from);
    let mut out = tar::Builder::new(to);
    let mut total = 0;
    for entry in archive.entries()? {
        let mut entry = entry?;
        let path = entry.path()?.into_owned();
        let clean: PathBuf = path
            .components()
            .filter(|c| !matches!(c, Component::CurDir))
            .collect();
        if clean
            .components()
            .any(|c| !matches!(c, Component::Normal(_)))
        {
            return Err(refuse(format!("unexpected path {}", path.display())));
        }
        if clean.as_os_str().is_empty() {
            continue; // the root folder itself
        }
        let old = entry.header();
        let kind = old.entry_type();
        if !kind.is_file() && !kind.is_dir() {
            return Err(refuse(format!(
                "{}: only files and folders are allowed",
                path.display()
            )));
        }
        let mut h = tar::Header::new_gnu();
        h.set_entry_type(if kind.is_dir() {
            tar::EntryType::Directory
        } else {
            tar::EntryType::Regular
        });
        let executable = kind.is_dir() || old.mode().unwrap_or(0) & 0o100 != 0;
        h.set_mode(if executable { 0o755 } else { 0o644 });
        h.set_uid(0);
        h.set_gid(0);
        h.set_mtime(old.mtime().unwrap_or(0));
        let size = if kind.is_dir() { 0 } else { entry.size() };
        h.set_size(size);
        total += size;
        out.append_data(&mut h, &clean, &mut entry)?;
    }
    out.into_inner()?.flush()?;
    Ok(total)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn archive(entries: &[(&str, tar::EntryType, u32, &[u8])]) -> Vec<u8> {
        let mut b = tar::Builder::new(Vec::new());
        for (path, kind, mode, data) in entries {
            let mut h = tar::Header::new_gnu();
            // Written raw: the builder refuses unsafe paths, a hostile archive does not.
            h.as_gnu_mut().unwrap().name[..path.len()].copy_from_slice(path.as_bytes());
            h.set_entry_type(*kind);
            h.set_mode(*mode);
            h.set_uid(1000);
            h.set_gid(1000);
            h.set_mtime(1_700_000_000);
            h.set_size(data.len() as u64);
            h.set_cksum();
            b.append(&h, *data).unwrap();
        }
        b.into_inner().unwrap()
    }

    #[test]
    fn only_plain_package_trees_are_unpacked() {
        use tar::EntryType as T;
        let mut out = Vec::new();
        let n = rewrite(
            archive(&[
                ("./", T::Directory, 0o777, b""),
                ("./pkg/", T::Directory, 0o700, b""),
                ("./pkg/a.py", T::Regular, 0o4600, b"x = 1\n"),
                ("pkg/tool", T::Regular, 0o700, b"#!"),
            ])
            .as_slice(),
            &mut out,
        )
        .unwrap();
        assert_eq!(n, 8);
        let mut a = tar::Archive::new(out.as_slice());
        let got: Vec<_> = a
            .entries()
            .unwrap()
            .map(|e| {
                let e = e.unwrap();
                let h = e.header();
                (
                    e.path().unwrap().to_string_lossy().replace('\\', "/"),
                    h.mode().unwrap(),
                    h.uid().unwrap(),
                    h.mtime().unwrap(),
                )
            })
            .collect();
        let t = 1_700_000_000;
        assert_eq!(
            got,
            [
                ("pkg".to_string(), 0o755, 0, t),
                ("pkg/a.py".into(), 0o644, 0, t),
                ("pkg/tool".into(), 0o755, 0, t)
            ]
        );
        for bad in [
            archive(&[("../x", T::Regular, 0o644, b"1")]),
            archive(&[("/etc/x", T::Regular, 0o644, b"1")]),
            archive(&[("a/../../x", T::Regular, 0o644, b"1")]),
            archive(&[("link", T::Symlink, 0o644, b"")]),
            archive(&[("hard", T::Link, 0o644, b"")]),
            archive(&[("dev", T::Char, 0o644, b"")]),
        ] {
            assert!(rewrite(bad.as_slice(), &mut Vec::new()).is_err());
        }
        // Long paths (past the 100 bytes of a plain header) survive.
        let long = format!("{}/f.py", "d".repeat(90));
        let mut b = tar::Builder::new(Vec::new());
        let mut h = tar::Header::new_gnu();
        h.set_size(1);
        h.set_mode(0o644);
        b.append_data(&mut h, format!("{long}{long}"), b"1".as_slice())
            .unwrap();
        let mut out = Vec::new();
        rewrite(b.into_inner().unwrap().as_slice(), &mut out).unwrap();
        let mut a = tar::Archive::new(out.as_slice());
        let e = a.entries().unwrap().next().unwrap().unwrap();
        assert_eq!(
            e.path().unwrap().to_string_lossy().replace('\\', "/"),
            format!("{long}{long}")
        );
    }

    #[test]
    fn an_object_goes_to_the_engine_file_by_file() {
        let file = |path: &str, size: u64| FileEntry {
            path: path.into(),
            size,
            chunks: vec![],
        };
        let long = format!("{}/weights.bin", "deep/".repeat(30));
        let m = Manifest {
            format: "nc-manifest/1".into(),
            files: vec![file("a/b/c.json", 2), file("empty", 0), file(&long, 5)],
            meta: serde_json::Value::Null,
        };
        let data = |f: &FileEntry| std::io::Cursor::new(vec![b'x'; f.size as usize]);
        let mut out = Vec::new();
        assert_eq!(tree(&m, data, &mut out).unwrap(), 7);
        let mut a = tar::Archive::new(out.as_slice());
        let mut got = BTreeMap::new();
        for e in a.entries().unwrap() {
            let mut e = e.unwrap();
            let (mode, uid) = (e.header().mode().unwrap(), e.header().uid().unwrap());
            assert_eq!((mode, uid), (0o755, 0));
            let dir = e.header().entry_type().is_dir();
            let path = e.path().unwrap().to_string_lossy().replace('\\', "/");
            let mut text = String::new();
            e.read_to_string(&mut text).unwrap();
            got.insert(path, if dir { "folder".into() } else { text });
        }
        assert_eq!(got["a"], "folder");
        assert_eq!(got["a/b"], "folder");
        assert_eq!(got["a/b/c.json"], "xx");
        assert_eq!(got["empty"], "");
        assert_eq!(got[&long], "xxxxx");
        // A file that ends early fails the copy instead of shifting everything after it.
        let short = |_: &FileEntry| std::io::Cursor::new(vec![b'x'; 1]);
        assert!(tree(&m, short, Vec::new()).is_err());
    }

    #[test]
    fn the_copy_of_an_object_goes_when_the_group_drops_the_object() {
        let d = tempfile::tempdir().unwrap();
        let e = Environments::new(d.path());
        let now = Utc::now();
        let entry = |minutes: i64, users: usize| Entry {
            volume: "v".into(),
            bytes: 100,
            last_used: now - chrono::Duration::minutes(minutes),
            users,
        };
        *e.entries.lock() = BTreeMap::from([
            (Content::Object.key("kept"), entry(60, 0)),
            (Content::Object.key("dropped"), entry(60, 0)),
            (Content::Object.key("dropped-in-use"), entry(60, 1)),
            (Content::Object.key("dropped-just-now"), entry(1, 0)),
            (Content::Packages.key("dropped"), entry(60, 0)),
        ]);
        let gone = |hash: &str| hash.starts_with("dropped");
        assert_eq!(e.to_remove(0, now, gone), ["object:dropped"]);
    }

    #[test]
    fn idle_environments_go_first_and_used_ones_stay() {
        let d = tempfile::tempdir().unwrap();
        let e = Environments::new(d.path());
        let now = Utc::now();
        let entry = |minutes: i64, users: usize| Entry {
            volume: "v".into(),
            bytes: 100,
            last_used: now - chrono::Duration::minutes(minutes),
            users,
        };
        *e.entries.lock() = BTreeMap::from([
            ("old".to_string(), entry(8 * 24 * 60, 0)),
            ("old-in-use".to_string(), entry(8 * 24 * 60, 1)),
            ("hour".to_string(), entry(60, 0)),
            ("day".to_string(), entry(24 * 60, 0)),
            ("now".to_string(), entry(1, 0)),
        ]);
        let kept = |_: &str| false;
        assert_eq!(e.bytes(), 500);
        assert_eq!(e.to_remove(0, now, kept), ["old"]);
        // 150 bytes over the cap: the unused one, then the least recently used.
        assert_eq!(e.to_remove(150, now, kept), ["old", "day"]);
        assert_eq!(e.to_remove(1000, now, kept), ["old", "day", "hour"]);
        // The list survives a restart; who uses it does not.
        e.save();
        let again = Environments::new(d.path());
        assert_eq!(again.entries.lock().len(), 5);
        assert!(again.entries.lock().values().all(|x| x.users == 0));
        assert_eq!(again.take("now").as_deref(), Some("v"));
        assert_eq!(again.take("missing"), None);
    }
}
