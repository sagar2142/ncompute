//! Checkpoint store housekeeping (`07-storage-and-checkpoints.md` §1.4).
//!
//! - **Garbage collection.** The control plane says, in every heartbeat response, which
//!   checkpoints this device is a registered holder of (`retain`). Everything else in the
//!   store is collected once it is older than [`GRACE`] (a checkpoint not yet registered or
//!   a transfer in progress stays). Without a recent retention list nothing is collected:
//!   an offline device never deletes data the room may still need.
//! - **Owner cap.** With `storage.max_bytes` set, replicas are evicted oldest first until
//!   the store fits. Checkpoints of jobs running (or held) on this device are never evicted.
//! - **Only when it can matter.** A pass reads the whole store, so one that would find nothing
//!   new is skipped: same retention list, nothing stored since, nothing left over ([`due`]).
//! - **Reporting.** Retained checkpoints this device no longer holds completely (evicted, or
//!   lost) go to the control plane with the next heartbeat, so it stops offering this device
//!   as a restore source.

use crate::state::Shared;
use chrono::{DateTime, Utc};
use nc_cas::{Cas, GcStats};
use nc_core::{Hash32, JobId};
use serde::Serialize;
use std::collections::HashSet;
use std::time::{Duration, Instant, SystemTime};
use tokio_util::sync::CancellationToken;

pub const GC_EVERY: Duration = Duration::from_secs(300);
/// Objects written, deduplicated or received within this window are never collected.
pub const GRACE: Duration = Duration::from_secs(3600);
/// Objects get older than [`GRACE`] without anything else changing: collect at least this often.
pub const FULL_EVERY: Duration = Duration::from_secs(1800);
/// A retention list older than this is not used for collection.
pub const RETAIN_MAX_AGE: Duration = Duration::from_secs(600);

#[derive(Debug, Default)]
pub struct StoreState {
    /// Last retention list from the control plane, and when it arrived.
    pub retain: Option<(Instant, HashSet<Hash32>)>,
    /// Manifests (hex) to report as no longer held; cleared once a heartbeat carried them.
    pub dropped: HashSet<String>,
    pub last: Option<StoreReport>,
    /// What the last pass worked from.
    pub pass: Option<Pass>,
}

/// What a collection pass worked from, to tell whether another one could find anything new.
#[derive(Debug)]
pub struct Pass {
    at: Instant,
    keep: HashSet<Hash32>,
    /// Room for the store under the owner's cap.
    quota: Option<u64>,
    /// [`Cas::written`] when the pass started.
    written: u64,
    /// It fitted the cap and held everything it should.
    settled: bool,
}

/// Whether a pass with these inputs could do anything the last one did not.
fn due(
    last: Option<&Pass>,
    now: Instant,
    keep: &HashSet<Hash32>,
    quota: Option<u64>,
    written: u64,
) -> bool {
    last.is_none_or(|p| {
        !p.settled
            || now.duration_since(p.at) >= FULL_EVERY
            || p.quota != quota
            || p.written != written
            || p.keep != *keep
    })
}

#[derive(Debug, Clone, Serialize)]
pub struct StoreReport {
    pub at: DateTime<Utc>,
    pub usage_bytes: u64,
    /// Package environments unpacked on the engine's disk (they count towards the cap).
    #[serde(default)]
    pub environments_bytes: u64,
    /// Owner's cap (`storage.max_bytes`); `None` = no cap.
    pub quota_bytes: Option<u64>,
    pub retained: usize,
    pub gc: GcStats,
    /// Manifests (hex) evicted to fit the cap in this pass.
    pub evicted: Vec<String>,
    /// Still above the cap after evicting everything allowed (recent or in-use data).
    pub over_quota: bool,
}

/// Record the retention list from a heartbeat response.
pub fn set_retain(s: &Shared, retain: Option<&[String]>) {
    let Some(list) = retain else { return };
    let set = list
        .iter()
        .filter_map(|h| Hash32::from_hex(h).ok())
        .collect();
    s.store.lock().retain = Some((Instant::now(), set));
}

pub async fn gc_loop(s: Shared, cancel: CancellationToken) {
    // First pass shortly after start (a retention list arrives with the first heartbeat).
    let mut wait = Duration::from_secs(60);
    loop {
        tokio::select! {
            _ = cancel.cancelled() => break,
            _ = tokio::time::sleep(wait) => {}
        }
        wait = GC_EVERY;
        crate::environments::collect(&s, environments_over_cap(&s).await).await;
        if let Err(e) = run_once(&s).await {
            tracing::warn!(error = %e, "checkpoint store collection failed");
        }
    }
}

/// Bytes above the owner's cap, when unpacked environments are part of the reason: they go
/// before stored data does, because their archives refill them in seconds.
async fn environments_over_cap(s: &Shared) -> u64 {
    let quota = s.policy.read().storage.max_bytes;
    let environments = s.environments.bytes();
    if quota == 0 || environments == 0 {
        return 0;
    }
    let cas = s.cas.clone();
    let stored = tokio::task::spawn_blocking(move || cas.usage())
        .await
        .ok()
        .and_then(Result::ok)
        .unwrap_or(0);
    (stored + environments).saturating_sub(quota)
}

/// One collection pass. `Ok(None)` when there is no recent retention list or nothing new to do.
pub async fn run_once(s: &Shared) -> anyhow::Result<Option<StoreReport>> {
    let mut keep = match &s.store.lock().retain {
        Some((at, set)) if at.elapsed() < RETAIN_MAX_AGE => set.clone(),
        _ => {
            tracing::debug!("no recent retention list from the control plane; not collecting");
            return Ok(None);
        }
    };
    // Job image archives peers asked for recently (ADR-0017).
    keep.extend(s.images.protected());
    let quota = Some(s.policy.read().storage.max_bytes).filter(|b| *b > 0);
    let protected: HashSet<JobId> = s.executor.local_jobs().into_iter().collect();
    let cas = s.cas.clone();
    // What the unpacked environments take is not available to the store.
    let environments = s.environments.bytes();
    let for_store = quota.map(|q| q.saturating_sub(environments));
    let written = cas.written();
    if !due(
        s.store.lock().pass.as_ref(),
        Instant::now(),
        &keep,
        for_store,
        written,
    ) {
        return Ok(None);
    }
    let mut pass = Pass {
        at: Instant::now(),
        keep: keep.clone(),
        quota: for_store,
        written,
        settled: false,
    };
    let mut report =
        tokio::task::spawn_blocking(move || collect(&cas, keep, for_store, &protected, GRACE))
            .await??;
    report.0.quota_bytes = quota;
    report.0.environments_bytes = environments;
    {
        let mut st = s.store.lock();
        st.dropped.extend(report.1.iter().cloned());
        st.last = Some(report.0.clone());
        pass.settled = !report.0.over_quota && report.1.is_empty();
        st.pass = Some(pass);
    }
    let r = &report.0;
    if r.gc.objects_deleted > 0 || !r.evicted.is_empty() {
        tracing::info!(
            freed = r.gc.bytes_freed,
            deleted = r.gc.objects_deleted,
            evicted = r.evicted.len(),
            usage = r.usage_bytes,
            "checkpoint store collected"
        );
    }
    if r.over_quota {
        tracing::warn!(
            usage = r.usage_bytes,
            quota = ?r.quota_bytes,
            "checkpoint store above the owner's storage cap (only recent or in-use data left)"
        );
    }
    Ok(Some(report.0))
}

/// GC, then evict to fit `quota`. Returns the report and the manifests (hex) to report as
/// no longer held.
pub fn collect(
    cas: &Cas,
    mut keep: HashSet<Hash32>,
    quota: Option<u64>,
    protected: &HashSet<JobId>,
    grace: Duration,
) -> anyhow::Result<(StoreReport, Vec<String>)> {
    let retained = keep.len();
    let mut gc = cas.gc(&keep, grace)?;
    let mut evicted = Vec::new();
    if let Some(q) = quota.filter(|q| gc.bytes_kept > *q) {
        let now = SystemTime::now();
        let recent: HashSet<Hash32> = cas
            .manifests()?
            .into_iter()
            .filter(|(_, at)| now.duration_since(*at).map_or(true, |age| age < grace))
            .map(|(h, _)| h)
            .collect();
        // Oldest first; recent ones cannot be freed yet, in-use ones must stay.
        let mut candidates: Vec<(String, Hash32)> = keep
            .iter()
            .filter(|h| !recent.contains(h))
            .filter_map(|h| {
                let m = cas.get_manifest(h).ok()?;
                if m.meta.get("kind").and_then(|k| k.as_str()) == Some("image") {
                    return None; // an image a peer is fetching; it goes once unused
                }
                let job = m.meta.get("job").and_then(|j| j.as_str());
                if job.is_some_and(|j| protected.iter().any(|p| p.to_string() == j)) {
                    return None;
                }
                let created = m
                    .meta
                    .get("created_at")
                    .and_then(|c| c.as_str())
                    .unwrap_or("")
                    .to_string();
                Some((created, *h))
            })
            .collect();
        candidates.sort();
        for (_, h) in candidates {
            if gc.bytes_kept <= q {
                break;
            }
            keep.remove(&h);
            evicted.push(h.to_hex());
            let more = cas.gc(&keep, grace)?;
            gc.objects_deleted += more.objects_deleted;
            gc.bytes_freed += more.bytes_freed;
            gc.tmp_deleted += more.tmp_deleted;
            gc.objects_kept = more.objects_kept;
            gc.bytes_kept = more.bytes_kept;
            gc.manifests_kept = more.manifests_kept;
        }
    }
    let mut not_held: Vec<String> = keep
        .iter()
        .filter(|h| !cas.holds(h))
        .map(|h| h.to_hex())
        .collect();
    not_held.extend(evicted.iter().cloned());
    let report = StoreReport {
        at: Utc::now(),
        usage_bytes: gc.bytes_kept,
        environments_bytes: 0,
        quota_bytes: quota,
        retained,
        over_quota: quota.is_some_and(|q| gc.bytes_kept > q),
        gc,
        evicted,
    };
    Ok((report, not_held))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn checkpoint(cas: &Cas, job: JobId, created: &str, seed: u8, mib: usize) -> Hash32 {
        let src = tempfile::tempdir().unwrap();
        // Distinct, incompressible-enough content per seed.
        let data: Vec<u8> = (0..mib << 20)
            .map(|i| {
                (i as u32)
                    .wrapping_mul(2_654_435_761)
                    .rotate_left(u32::from(seed)) as u8
            })
            .collect();
        std::fs::write(src.path().join("model.bin"), data).unwrap();
        let meta = serde_json::json!({ "job": job, "created_at": created });
        let (m, _) = cas.ingest_dir(src.path(), meta).unwrap();
        cas.put_manifest(&m).unwrap()
    }

    #[test]
    fn a_pass_that_could_find_nothing_new_is_skipped() {
        let (now, keep) = (Instant::now(), HashSet::from([Hash32([1; 32])]));
        let pass = |settled| Pass {
            at: now,
            keep: keep.clone(),
            quota: Some(100),
            written: 5,
            settled,
        };
        let calm = pass(true);
        assert!(due(None, now, &keep, Some(100), 5), "the first pass runs");
        assert!(!due(Some(&calm), now, &keep, Some(100), 5));
        assert!(due(Some(&calm), now, &HashSet::new(), Some(100), 5));
        assert!(due(Some(&calm), now, &keep, Some(50), 5), "a lower cap");
        assert!(due(Some(&calm), now, &keep, Some(100), 6), "stored more");
        // Still over the cap, or something missing to report again.
        assert!(due(Some(&pass(false)), now, &keep, Some(100), 5));
        // Leftovers grow older than the grace period.
        assert!(due(Some(&calm), now + FULL_EVERY, &keep, Some(100), 5));
    }

    #[test]
    fn evicts_oldest_unprotected_replicas_to_fit_the_cap() {
        let dir = tempfile::tempdir().unwrap();
        let cas = Cas::open(dir.path()).unwrap();
        let (local, remote) = (JobId::new(), JobId::new());
        let a = checkpoint(&cas, remote, "2026-11-01T00:00:00Z", 1, 2);
        let b = checkpoint(&cas, remote, "2026-11-02T00:00:00Z", 2, 2);
        let mine = checkpoint(&cas, local, "2026-10-01T00:00:00Z", 3, 2);
        let keep = HashSet::from([a, b, mine]);
        let usage = cas.usage().unwrap();
        // Room for two of the three checkpoints. Grace 0: nothing counts as recent.
        let quota = usage * 2 / 3 + 4096;
        let (r, dropped) = collect(
            &cas,
            keep,
            Some(quota),
            &HashSet::from([local]),
            Duration::ZERO,
        )
        .unwrap();
        // The oldest *unprotected* one went; the local job's older checkpoint stayed.
        assert_eq!(r.evicted, vec![a.to_hex()]);
        assert_eq!(dropped, vec![a.to_hex()]);
        assert!(!r.over_quota && r.usage_bytes <= quota);
        assert!(!cas.holds(&a) && cas.holds(&b) && cas.holds(&mine));
    }

    #[test]
    fn reports_retained_checkpoints_it_does_not_hold() {
        let dir = tempfile::tempdir().unwrap();
        let cas = Cas::open(dir.path()).unwrap();
        let a = checkpoint(&cas, JobId::new(), "2026-11-01T00:00:00Z", 1, 1);
        let ghost = Hash32([7; 32]);
        let (r, dropped) = collect(
            &cas,
            HashSet::from([a, ghost]),
            None,
            &HashSet::new(),
            Duration::ZERO,
        )
        .unwrap();
        assert_eq!(dropped, vec![ghost.to_hex()]);
        assert!(r.evicted.is_empty() && !r.over_quota);
        assert!(cas.holds(&a));
    }

    #[test]
    fn never_evicts_in_use_data_even_over_the_cap() {
        let dir = tempfile::tempdir().unwrap();
        let cas = Cas::open(dir.path()).unwrap();
        let job = JobId::new();
        let a = checkpoint(&cas, job, "2026-11-01T00:00:00Z", 1, 2);
        let (r, dropped) = collect(
            &cas,
            HashSet::from([a]),
            Some(1024),
            &HashSet::from([job]),
            Duration::ZERO,
        )
        .unwrap();
        assert!(r.over_quota && r.evicted.is_empty() && dropped.is_empty());
        assert!(cas.holds(&a));
    }
}
