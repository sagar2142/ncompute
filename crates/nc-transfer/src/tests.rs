//! In-process tests: real QUIC fabrics (pinned mutual TLS on loopback) and real CAS stores.

use super::*;
use nc_cas::Cas;
use nc_core::DeviceId;
use nc_identity::DeviceIdentity;
use nc_transport::{Fabric, PeerInfo};
use rand::{RngCore, SeedableRng};
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::Arc;

struct Node {
    fabric: Arc<Fabric>,
    info: PeerInfo,
    cas: Arc<Cas>,
    upload: Arc<UploadLimiter>,
    _dir: tempfile::TempDir,
}

fn node(name: &str, probe_interval: std::time::Duration) -> Node {
    let dir = tempfile::tempdir().unwrap();
    let id = Arc::new(DeviceIdentity::load_or_create(dir.path(), name).unwrap());
    let device_id = DeviceId::new();
    let fp = id.fingerprint();
    let fabric = Fabric::bind(id, device_id, SocketAddr::from((Ipv4Addr::LOCALHOST, 0))).unwrap();
    let cas = Arc::new(Cas::open(dir.path().join("cas")).unwrap());
    let upload = Arc::new(UploadLimiter::unlimited());
    fabric.spawn_accept(Arc::new(
        TransferServer::new(cas.clone())
            .with_probe_interval(probe_interval)
            .with_upload_limiter(upload.clone()),
    ));
    let info = PeerInfo {
        device_id,
        fingerprint: fp,
        candidates: vec![fabric.local_addr().unwrap()],
    };
    Node {
        fabric,
        info,
        cas,
        upload,
        _dir: dir,
    }
}

/// Fully connected mesh with every node pinning every other.
async fn mesh(names: &[&str]) -> Vec<Node> {
    let nodes: Vec<Node> = names
        .iter()
        .map(|n| node(n, std::time::Duration::from_secs(120)))
        .collect();
    for n in &nodes {
        let others: Vec<PeerInfo> = nodes
            .iter()
            .filter(|o| o.info.device_id != n.info.device_id)
            .map(|o| o.info.clone())
            .collect();
        n.fabric.set_peers(&others);
    }
    for a in &nodes {
        for b in &nodes {
            if a.fabric.should_dial(b.info.device_id) {
                a.fabric.connect(&b.info).await.unwrap();
            }
        }
    }
    // The accepting side registers inbound connections asynchronously.
    for _ in 0..100 {
        let all = nodes.iter().all(|a| {
            nodes.iter().all(|b| {
                a.info.device_id == b.info.device_id || a.fabric.is_connected(b.info.device_id)
            })
        });
        if all {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    nodes
}

/// A checkpoint-like tree of `mib` MiB of incompressible data, ingested into each holder.
fn tree(mib: usize, holders: &[&Node]) -> (tempfile::TempDir, String, Vec<u8>) {
    let dir = tempfile::tempdir().unwrap();
    let mut data = vec![0u8; mib << 20];
    rand::rngs::StdRng::seed_from_u64(7).fill_bytes(&mut data);
    std::fs::write(dir.path().join("model.pt"), &data).unwrap();
    let mut hash = String::new();
    for h in holders {
        let (m, _) = h.cas.ingest_dir(dir.path(), serde_json::json!({})).unwrap();
        hash = h.cas.put_manifest(&m).unwrap().to_hex();
    }
    (dir, hash, data)
}

fn restored(n: &Node, hash: &str) -> Vec<u8> {
    let m = n
        .cas
        .get_manifest(&nc_core::Hash32::from_hex(hash).unwrap())
        .unwrap();
    let out = tempfile::tempdir().unwrap();
    n.cas.materialize(&m, out.path()).unwrap();
    std::fs::read(out.path().join("model.pt")).unwrap()
}

/// Remove (or corrupt) the object files of every other chunk of a holder's store.
fn damage(n: &Node, every: usize, corrupt: bool) -> usize {
    let mut files = Vec::new();
    let mut stack = vec![n.cas.root().join("objects")];
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(&d).unwrap().flatten() {
            let p = e.path();
            if p.is_dir() {
                stack.push(p);
            } else {
                files.push(p);
            }
        }
    }
    files.sort();
    let mut k = 0;
    // Only chunk objects (≥ 256 KiB); manifests are small.
    for f in files
        .iter()
        .filter(|f| std::fs::metadata(f).unwrap().len() > 200_000)
        .step_by(every)
    {
        if corrupt {
            let mut b = std::fs::read(f).unwrap();
            let mid = b.len() / 2;
            b[mid] ^= 0xff;
            std::fs::write(f, b).unwrap();
        } else {
            std::fs::remove_file(f).unwrap();
        }
        k += 1;
    }
    k
}

#[tokio::test]
async fn multi_source_fetch_splits_work_and_verifies() {
    let n = mesh(&["a", "b", "c"]).await;
    let (_src, hash, data) = tree(24, &[&n[0], &n[2]]);
    let holders = [n[0].info.device_id, n[2].info.device_id];
    let s = fetch(&n[1].fabric, &n[1].cas, &holders, &hash)
        .await
        .unwrap();
    assert_eq!(s.chunks_already_present, 0);
    assert_eq!(s.chunks_fetched, s.chunks_total);
    assert!(s.chunks_total >= 8, "{} chunks", s.chunks_total);
    // Both holders served part of the tree.
    let served: Vec<u64> = s.holders.iter().map(|h| h.chunks).collect();
    assert!(served.iter().all(|c| *c > 0), "{served:?}");
    assert_eq!(restored(&n[1], &hash), data);
    // Dedup / resume: a second fetch moves nothing.
    let again = fetch(&n[1].fabric, &n[1].cas, &holders, &hash)
        .await
        .unwrap();
    assert_eq!(again.from, "local");
    assert_eq!(again.bytes_on_wire, 0);
}

#[tokio::test]
async fn corrupt_or_incomplete_holder_is_routed_around() {
    let n = mesh(&["a", "b", "c"]).await;
    let (_src, hash, data) = tree(16, &[&n[0], &n[2]]);
    // C serves flipped bytes for some chunks; the receiver's BLAKE3 check rejects them.
    assert!(damage(&n[2], 2, true) > 0);
    let holders = [n[2].info.device_id, n[0].info.device_id];
    let s = fetch(&n[1].fabric, &n[1].cas, &holders, &hash)
        .await
        .unwrap();
    assert_eq!(restored(&n[1], &hash), data);
    let c = s
        .holders
        .iter()
        .find(|h| h.device == n[2].info.device_id.to_string())
        .unwrap();
    assert!(c.error.is_some(), "corrupt holder flagged: {c:?}");

    // A holder that lacks chunks (partial replica) answers MISSING; the rest comes from A.
    let n = mesh(&["a", "b", "c"]).await;
    let (_src, hash, data) = tree(16, &[&n[0], &n[2]]);
    assert!(damage(&n[2], 2, false) > 0);
    let s = fetch(
        &n[1].fabric,
        &n[1].cas,
        &[n[2].info.device_id, n[0].info.device_id],
        &hash,
    )
    .await
    .unwrap();
    assert_eq!(restored(&n[1], &hash), data);
    assert!(
        s.holders
            .iter()
            .any(|h| h.error.as_deref().is_some_and(|e| e.contains("MISSING")))
    );
}

#[tokio::test]
async fn fails_cleanly_when_no_holder_has_the_data() {
    let n = mesh(&["a", "b"]).await;
    let (_src, hash, _) = tree(4, &[&n[0]]);
    damage(&n[0], 1, false);
    let err = fetch(&n[1].fabric, &n[1].cas, &[n[0].info.device_id], &hash)
        .await
        .unwrap_err()
        .to_string();
    assert!(err.contains("could not be fetched"), "{err}");
}

#[tokio::test]
async fn probe_measures_and_is_rate_limited() {
    let n = mesh(&["a", "b"]).await;
    let r = probe(&n[1].fabric, n[0].info.device_id, 4 << 20)
        .await
        .unwrap();
    assert_eq!(r.bytes, 4 << 20);
    assert!(r.mbps > 1.0, "{r:?}");
    // Feeds the link monitor the scheduler reads.
    let snap = n[1].fabric.snapshot();
    let link = snap
        .iter()
        .find(|p| p.device_id == n[0].info.device_id)
        .unwrap();
    assert!(link.stats.throughput_mbps.is_some());
    // The holder serves one probe per peer per interval.
    let err = probe(&n[1].fabric, n[0].info.device_id, 1 << 20)
        .await
        .unwrap_err();
    assert!(err.to_string().contains("RATE_LIMITED"), "{err}");
    // Oversized requests are clamped by the holder.
    let r = probe(&n[0].fabric, n[1].info.device_id, u32::MAX)
        .await
        .unwrap();
    assert_eq!(r.bytes, u64::from(MAX_PROBE_BYTES));
}

#[tokio::test]
async fn owner_upload_cap_limits_chunks_and_probes() {
    let n = mesh(&["a", "b"]).await;
    // 40 Mbit/s = 5 MB/s. 4 MiB of incompressible data → ≥ ~0.74 s (minus the burst).
    n[0].upload.set_mbps(Some(40));
    let (_src, hash, data) = tree(4, &[&n[0]]);
    let t = std::time::Instant::now();
    let s = fetch(&n[1].fabric, &n[1].cas, &[n[0].info.device_id], &hash)
        .await
        .unwrap();
    let secs = t.elapsed().as_secs_f64();
    assert_eq!(restored(&n[1], &hash), data);
    let floor = s.bytes_on_wire as f64 / 5_000_000.0 - UploadLimiter::BURST.as_secs_f64();
    assert!(secs >= floor * 0.9, "{secs:.2} s for {} B", s.bytes_on_wire);
    // A probe from the capped holder measures the cap, not the loopback.
    // (4 MiB at 5 MB/s with a 100 ms burst allowance: at most ~45 Mbit/s.)
    let r = probe(&n[1].fabric, n[0].info.device_id, 4 << 20)
        .await
        .unwrap();
    assert!(
        r.mbps < 50.0,
        "probe saw {:.1} Mbit/s through a 40 Mbit/s cap",
        r.mbps
    );
    // The cap belongs to the holder: the other direction has none. (Its speed is not
    // asserted: under a loaded test run loopback can be slower than the cap.)
    assert_eq!(n[1].upload.bytes_per_sec(), None);
}

#[tokio::test]
async fn interrupted_transfer_resumes_with_only_the_missing_chunks() {
    let n = mesh(&["a", "b"]).await;
    // Slow the holder (40 Mbit/s) so the interruption lands mid-transfer.
    n[0].upload.set_mbps(Some(40));
    let (_src, hash, data) = tree(12, &[&n[0]]);
    let holder = [n[0].info.device_id];
    let cut = tokio::time::timeout(
        std::time::Duration::from_millis(1200),
        fetch(&n[1].fabric, &n[1].cas, &holder, &hash),
    )
    .await;
    assert!(cut.is_err(), "the first transfer was interrupted");
    n[0].upload.set_mbps(None);
    let s = fetch(&n[1].fabric, &n[1].cas, &holder, &hash)
        .await
        .unwrap();
    assert!(
        s.chunks_already_present > 0,
        "kept what arrived before the cut: {s:?}"
    );
    assert!(
        s.chunks_fetched > 0 && s.chunks_fetched < s.chunks_total,
        "{s:?}"
    );
    assert_eq!(s.chunks_already_present + s.chunks_fetched, s.chunks_total);
    assert_eq!(restored(&n[1], &hash), data, "byte-identical after resume");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_tracked_fetch_says_how_far_it_is() {
    let n = mesh(&["a", "b"]).await;
    let (_src, hash, data) = tree(16, &[&n[0]]);
    let progress = Arc::new(FetchProgress::default());
    assert_eq!(progress.bytes(), None);
    let seen = {
        let (progress, total) = (progress.clone(), data.len() as u64);
        tokio::spawn(async move {
            let mut last = 0;
            loop {
                if let Some((done, all)) = progress.bytes() {
                    assert!(done >= last && all >= total, "{last} → {done} of {all}");
                    last = done;
                    if done == all {
                        return;
                    }
                }
                tokio::time::sleep(std::time::Duration::from_millis(1)).await;
            }
        })
    };
    let holders = [n[0].info.device_id];
    fetch_tracked(&n[1].fabric, &n[1].cas, &holders, &hash, progress.clone())
        .await
        .unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(5), seen)
        .await
        .expect("reached the end")
        .unwrap();
    // Already here: complete at once.
    let again = Arc::new(FetchProgress::default());
    fetch_tracked(&n[1].fabric, &n[1].cas, &holders, &hash, again.clone())
        .await
        .unwrap();
    let (done, all) = again.bytes().unwrap();
    assert_eq!(done, all);
}

/// A holder vouches for nothing: it may offer too much, or a small size and many chunks.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_holder_cannot_fill_the_disk() {
    let n = mesh(&["a", "b"]).await;
    let holders = [n[0].info.device_id];
    let (_src, honest, data) = tree(16, &[&n[0]]);
    let limit = |max_bytes| FetchOptions {
        max_bytes,
        ..FetchOptions::default()
    };
    let e = fetch_with(
        &n[1].fabric,
        &n[1].cas,
        &holders,
        &honest,
        limit(data.len() as u64 - 1),
    )
    .await
    .unwrap_err();
    assert!(e.to_string().contains("are offered"), "{e}");

    let mut m = n[0]
        .cas
        .get_manifest(&nc_core::Hash32::from_hex(&honest).unwrap())
        .unwrap();
    m.files[0].size = 5 << 20;
    let lying = n[0].cas.put_manifest(&m).unwrap().to_hex();
    let e = fetch(&n[1].fabric, &n[1].cas, &holders, &lying)
        .await
        .unwrap_err();
    assert!(e.to_string().contains("more than the manifest says"), "{e}");

    let exact = limit(data.len() as u64);
    fetch_with(&n[1].fabric, &n[1].cas, &holders, &honest, exact)
        .await
        .unwrap();
    assert_eq!(restored(&n[1], &honest), data);
}

/// `cargo test -p nc-transfer --release -- --ignored --nocapture fetch_throughput`
/// Loopback, so it measures the receive pipeline (QUIC + BLAKE3 verify + fsync'd writes),
/// not a WAN link.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore]
#[allow(clippy::print_stdout)] // benchmark report
async fn fetch_throughput() {
    let shapes: [(&str, usize, usize); 4] = [
        ("1 holder, 1 request in flight (previous behaviour)", 1, 1),
        ("1 holder, 2 requests in flight (default)", 1, 2),
        ("1 holder, 4 requests in flight", 1, 4),
        ("2 holders, 2 requests each (default)", 2, 2),
    ];
    for (label, holders, workers) in shapes {
        let mut best = f64::MAX;
        for _ in 0..3 {
            let n = mesh(&["a", "b", "c"]).await;
            let hs: Vec<&Node> = if holders == 1 {
                vec![&n[0]]
            } else {
                vec![&n[0], &n[2]]
            };
            let (_src, hash, _) = tree(64, &hs);
            let ids: Vec<DeviceId> = hs.iter().map(|h| h.info.device_id).collect();
            let opt = FetchOptions {
                workers_per_holder: workers,
                ..FetchOptions::default()
            };
            let s = fetch_with(&n[1].fabric, &n[1].cas, &ids, &hash, opt)
                .await
                .unwrap();
            best = best.min(s.ms as f64);
        }
        println!(
            "{label:<52} 64 MiB in {best:>6.0} ms = {:>6.0} Mbit/s (best of 3)",
            64.0 * 8.0 * 1.048576 / (best / 1000.0)
        );
    }
}
