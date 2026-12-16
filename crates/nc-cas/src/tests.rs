use super::*;

fn pseudo_random(n: usize, seed: u64) -> Vec<u8> {
    let mut x = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
    (0..n)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x as u8
        })
        .collect()
}

#[test]
fn ingest_materialize_roundtrip_and_verify() {
    let store = tempfile::tempdir().unwrap();
    let src = tempfile::tempdir().unwrap();
    let cas = Cas::open(store.path()).unwrap();
    fs::create_dir_all(src.path().join("sub")).unwrap();
    let big = pseudo_random(9 * 1024 * 1024, 1);
    fs::write(src.path().join("model.bin"), &big).unwrap();
    fs::write(src.path().join("sub/state.json"), br#"{"step": 7}"#).unwrap();
    fs::write(src.path().join("empty"), b"").unwrap();

    let (m, stats) = cas
        .ingest_dir(src.path(), serde_json::json!({"seq": 1}))
        .unwrap();
    assert_eq!(stats.files, 3);
    assert_eq!(stats.logical_bytes, big.len() as u64 + 11);
    assert!(
        stats.chunks >= 3,
        "9 MiB must split into several CDC chunks"
    );
    let h = cas.put_manifest(&m).unwrap();
    assert_eq!(h, m.hash());
    let m2 = cas.get_manifest(&h).unwrap();
    assert_eq!(m2, m);
    assert_eq!(cas.verify(&m).unwrap(), m.total_size());

    let out = tempfile::tempdir().unwrap();
    cas.materialize(&m, out.path()).unwrap();
    assert_eq!(fs::read(out.path().join("model.bin")).unwrap(), big);
    assert_eq!(
        fs::read(out.path().join("sub/state.json")).unwrap(),
        br#"{"step": 7}"#
    );
    assert!(out.path().join("empty").is_file());
}

#[test]
fn consecutive_checkpoints_deduplicate() {
    let store = tempfile::tempdir().unwrap();
    let cas = Cas::open(store.path()).unwrap();
    let a = tempfile::tempdir().unwrap();
    let mut data = pseudo_random(16 * 1024 * 1024, 7);
    fs::write(a.path().join("weights"), &data).unwrap();
    let (_, s1) = cas.ingest_dir(a.path(), serde_json::Value::Null).unwrap();
    // Change 4 KiB in the middle and insert 100 bytes near the start (shifts offsets).
    for b in &mut data[8 * 1024 * 1024..8 * 1024 * 1024 + 4096] {
        *b ^= 0xFF;
    }
    data.splice(1000..1000, std::iter::repeat_n(0xAB, 100));
    fs::write(a.path().join("weights"), &data).unwrap();
    let (_, s2) = cas.ingest_dir(a.path(), serde_json::Value::Null).unwrap();
    assert!(
        s2.new_chunks <= 4,
        "only chunks around the edits should be new (got {} of {})",
        s2.new_chunks,
        s2.chunks
    );
    assert!(
        s2.new_stored_bytes * 3 < s1.new_stored_bytes,
        "dedup must avoid most of the second write"
    );
}

#[test]
fn corruption_is_detected() {
    let store = tempfile::tempdir().unwrap();
    let cas = Cas::open(store.path()).unwrap();
    let (h, _) = cas.put_chunk(&pseudo_random(100_000, 3)).unwrap();
    let p = cas.path(&h);
    let mut bytes = fs::read(&p).unwrap();
    let last = bytes.len() - 1;
    bytes[last] ^= 1;
    fs::write(&p, bytes).unwrap();
    assert!(matches!(cas.get_chunk(&h), Err(CasError::Corrupt(..))));
}

#[test]
fn stored_transfer_is_verified() {
    let a = tempfile::tempdir().unwrap();
    let b = tempfile::tempdir().unwrap();
    let ca = Cas::open(a.path()).unwrap();
    let cb = Cas::open(b.path()).unwrap();
    let (h, _) = ca.put_chunk(&vec![42u8; 1 << 20]).unwrap(); // compressible → zstd
    let (c, len, payload) = ca.read_stored(&h).unwrap();
    assert_eq!(c, Compression::Zstd);
    // Tampered payload is rejected; the genuine one accepted.
    let mut bad = payload.clone();
    bad[10] ^= 0xFF;
    assert!(cb.put_stored(&h, c, len, &bad).is_err());
    assert!(!cb.has(&h));
    cb.put_stored(&h, c, len, &payload).unwrap();
    assert_eq!(cb.get_chunk(&h).unwrap(), vec![42u8; 1 << 20]);
}

#[test]
fn hostile_manifests_cannot_escape() {
    for bad in [
        "../evil",
        "/absolute",
        "a/../../b",
        "a\\b",
        "",
        "folder/name:stream",
        "folder/CON.txt",
    ] {
        let m = Manifest {
            format: "nc-manifest/1".into(),
            files: vec![FileEntry {
                path: bad.into(),
                size: 0,
                chunks: vec![],
            }],
            meta: serde_json::Value::Null,
        };
        assert!(
            Manifest::from_bytes(&m.canonical_bytes()).is_err(),
            "{bad:?} accepted"
        );
        let store = tempfile::tempdir().unwrap();
        let out = tempfile::tempdir().unwrap();
        assert!(
            Cas::open(store.path())
                .unwrap()
                .materialize(&m, out.path())
                .is_err()
        );
    }
}

#[test]
fn materialize_does_not_overwrite_existing_files() {
    let store = tempfile::tempdir().unwrap();
    let src = tempfile::tempdir().unwrap();
    let dest = tempfile::tempdir().unwrap();
    let cas = Cas::open(store.path()).unwrap();
    fs::write(src.path().join("data.json"), b"new").unwrap();
    let (manifest, _) = cas.ingest_dir(src.path(), serde_json::Value::Null).unwrap();
    fs::write(dest.path().join("data.json"), b"existing").unwrap();
    assert!(cas.materialize(&manifest, dest.path()).is_err());
    assert_eq!(
        fs::read(dest.path().join("data.json")).unwrap(),
        b"existing"
    );
}

/// Make every file under `root` look `age` old (GC decides by mtime).
fn age_all(root: &Path, age: Duration) {
    let t = SystemTime::now() - age;
    let mut stack = vec![root.to_path_buf()];
    while let Some(d) = stack.pop() {
        for e in fs::read_dir(&d).unwrap().flatten() {
            let p = e.path();
            if p.is_dir() {
                stack.push(p);
            } else {
                fs::File::options()
                    .write(true)
                    .open(&p)
                    .unwrap()
                    .set_modified(t)
                    .unwrap();
            }
        }
    }
}

/// Ingest a single-file tree and store its manifest.
fn checkpoint(cas: &Cas, data: &[u8]) -> (Hash32, Manifest) {
    let src = tempfile::tempdir().unwrap();
    fs::write(src.path().join("model.bin"), data).unwrap();
    let (m, _) = cas.ingest_dir(src.path(), serde_json::json!({})).unwrap();
    (cas.put_manifest(&m).unwrap(), m)
}

const HOUR: Duration = Duration::from_secs(3600);

#[test]
fn gc_keeps_roots_and_sweeps_the_rest() {
    let store = tempfile::tempdir().unwrap();
    let cas = Cas::open(store.path()).unwrap();
    let (a, ma) = checkpoint(&cas, &pseudo_random(3 << 20, 11));
    let (b, mb) = checkpoint(&cas, &pseudo_random(3 << 20, 12));
    fs::write(store.path().join("tmp").join("leftover"), b"x").unwrap();
    let before = cas.usage().unwrap();
    age_all(store.path(), 2 * HOUR);

    let st = cas.gc(&HashSet::from([a]), HOUR).unwrap();
    assert_eq!(st.manifests_kept, 1);
    assert_eq!(st.objects_kept, ma.chunk_set().len() as u64 + 1);
    assert_eq!(st.objects_deleted, mb.chunk_set().len() as u64 + 1);
    assert_eq!(st.tmp_deleted, 1);
    assert_eq!(st.bytes_kept + st.bytes_freed, before);
    assert_eq!(cas.usage().unwrap(), st.bytes_kept);
    assert!(cas.holds(&a) && cas.verify(&ma).is_ok());
    assert!(!cas.holds(&b));
    // B's marker went with it; A's stays while A is kept.
    let markers: Vec<Hash32> = cas.manifests().unwrap().into_iter().map(|x| x.0).collect();
    assert_eq!(markers, vec![a]);
    // Dropping A from the keep set frees everything.
    let st = cas.gc(&HashSet::new(), HOUR).unwrap();
    assert_eq!(st.objects_kept, 0);
    assert_eq!(cas.usage().unwrap(), 0);
}

/// The size kept in memory is what counting the files gives, after writes and sweeps, and a sweep
/// leaves no empty folders behind.
#[test]
fn usage_stays_right_without_counting_again() {
    let store = tempfile::tempdir().unwrap();
    let cas = Cas::open(store.path()).unwrap();
    let counted = || Cas::open(store.path()).unwrap().usage().unwrap();
    let (a, _) = checkpoint(&cas, &pseudo_random(3 << 20, 31));
    assert_eq!(cas.usage().unwrap(), counted());
    let written = cas.written();
    let (b, _) = checkpoint(&cas, &pseudo_random(3 << 20, 32));
    assert_eq!(cas.usage().unwrap(), counted());
    assert!(cas.written() > written);
    // Stored again: nothing new.
    let (written, used) = (cas.written(), cas.usage().unwrap());
    assert_eq!(checkpoint(&cas, &pseudo_random(3 << 20, 32)).0, b);
    assert_eq!((cas.written(), cas.usage().unwrap()), (written, used));
    age_all(store.path(), 2 * HOUR);
    cas.gc(&HashSet::from([a]), HOUR).unwrap();
    assert_eq!(cas.usage().unwrap(), counted());
    assert!(cas.holds(&a) && cas.usage().unwrap() < used);

    cas.gc(&HashSet::new(), Duration::ZERO).unwrap();
    cas.gc(&HashSet::new(), Duration::ZERO).unwrap();
    assert_eq!(cas.usage().unwrap(), 0);
    let left = fs::read_dir(store.path().join("objects")).unwrap().count();
    assert_eq!(left, 0, "folders left behind");
    // And it still stores.
    let (c, _) = checkpoint(&cas, &pseudo_random(1 << 20, 33));
    assert!(cas.holds(&c));
    assert_eq!(cas.usage().unwrap(), counted());
}

#[test]
fn gc_grace_protects_recent_unregistered_checkpoints() {
    let store = tempfile::tempdir().unwrap();
    let cas = Cas::open(store.path()).unwrap();
    let (a, _) = checkpoint(&cas, &pseudo_random(2 << 20, 21));
    // Nothing is kept by the control plane yet, but A was stored just now.
    let st = cas.gc(&HashSet::new(), HOUR).unwrap();
    assert_eq!(st.objects_deleted, 0);
    assert!(cas.holds(&a));
}

#[test]
fn gc_never_sweeps_a_chunk_a_new_checkpoint_is_reusing() {
    let store = tempfile::tempdir().unwrap();
    let cas = Cas::open(store.path()).unwrap();
    let shared = pseudo_random(4 << 20, 31);
    let (old, _) = checkpoint(&cas, &shared);
    age_all(store.path(), 2 * HOUR);
    // A new checkpoint with the same content is ingested (all chunks deduplicated), and GC
    // runs before its manifest is stored. `old` is no longer kept.
    let src = tempfile::tempdir().unwrap();
    fs::write(src.path().join("model.bin"), &shared).unwrap();
    let (m, stats) = cas
        .ingest_dir(src.path(), serde_json::json!({ "seq": 2 }))
        .unwrap();
    assert_eq!(stats.new_chunks, 0);
    let st = cas.gc(&HashSet::new(), HOUR).unwrap();
    assert!(
        !cas.holds(&old),
        "the old manifest object is unreferenced and old"
    );
    assert_eq!(
        st.objects_kept,
        m.chunk_set().len() as u64,
        "dedup hits were refreshed"
    );
    let new = cas.put_manifest(&m).unwrap();
    assert!(cas.holds(&new));
    assert_eq!(cas.verify(&m).unwrap(), shared.len() as u64);
}

/// A manifest hashes the same whatever order its `meta` keys were inserted in (serde_json
/// may preserve insertion order when a dependency enables it), and a manifest received as
/// bytes is stored under exactly the hash it was requested by.
#[test]
fn manifest_hash_is_independent_of_meta_key_order() {
    let file = FileEntry {
        path: "image.tar".into(),
        size: 3,
        chunks: vec![Hash32([7u8; 32])],
    };
    let mut a = serde_json::Map::new();
    a.insert("seq".into(), serde_json::json!(2));
    a.insert("job".into(), serde_json::json!({ "z": 1, "a": 2 }));
    let mut b = serde_json::Map::new();
    b.insert("job".into(), serde_json::json!({ "a": 2, "z": 1 }));
    b.insert("seq".into(), serde_json::json!(2));
    let ma = Manifest {
        format: "nc-manifest/1".into(),
        files: vec![file.clone()],
        meta: serde_json::Value::Object(a),
    };
    let mb = Manifest {
        format: "nc-manifest/1".into(),
        files: vec![file],
        meta: serde_json::Value::Object(b),
    };
    assert_eq!(ma.canonical_bytes(), mb.canonical_bytes());
    assert_eq!(ma.hash(), mb.hash());
    let text = String::from_utf8(ma.canonical_bytes()).unwrap();
    assert!(
        text.find("\"job\"").unwrap() < text.find("\"seq\"").unwrap(),
        "{text}"
    );

    // Received bytes are kept verbatim, even if not in canonical order.
    let dir = tempfile::tempdir().unwrap();
    let cas = Cas::open(dir.path()).unwrap();
    let raw = br#"{"format":"nc-manifest/1","files":[],"meta":{"seq":1,"job":"x"}}"#;
    let h = Hash32(*blake3::hash(raw).as_bytes());
    cas.put_manifest_bytes(&h, raw).unwrap();
    assert!(cas.get_manifest(&h).is_ok());
    assert!(
        cas.put_manifest_bytes(&Hash32([0u8; 32]), raw).is_err(),
        "a wrong hash is refused"
    );
}

/// Storing and copying use several threads: order, content and counts stay exact.
#[test]
fn many_files_keep_their_order_and_content() {
    let d = tempfile::tempdir().unwrap();
    let src = d.path().join("src");
    let mut expected = std::collections::BTreeMap::new();
    for i in 0..300u64 {
        let rel = format!("pkg{}/mod{i}.py", i % 7);
        // Every third file has the same content; some are empty, some take several chunks.
        let data = match i % 50 {
            0 => Vec::new(),
            1 => pseudo_random(3 * 1024 * 1024, i),
            n if n % 3 == 0 => b"same content".to_vec(),
            _ => pseudo_random(500, i),
        };
        std::fs::create_dir_all(src.join(&rel).parent().unwrap()).unwrap();
        std::fs::write(src.join(&rel), &data).unwrap();
        expected.insert(rel, data);
    }
    let cas = std::sync::Arc::new(Cas::open(d.path().join("cas")).unwrap());
    let (m, stats) = cas.ingest_dir(&src, serde_json::json!({})).unwrap();
    assert_eq!(stats.files, 300);
    assert_eq!(stats.new_chunks, m.chunk_set().len() as u64);
    assert_eq!(
        stats.logical_bytes,
        expected.values().map(|v| v.len() as u64).sum::<u64>()
    );
    // The same tree stored again gives the same manifest and nothing new.
    let (again, second) = cas.ingest_dir(&src, serde_json::json!({})).unwrap();
    assert_eq!((again.hash(), second.new_chunks), (m.hash(), 0));
    let out = d.path().join("out");
    cas.materialize(&m, &out).unwrap();
    for f in &m.files {
        assert_eq!(std::fs::read(out.join(&f.path)).unwrap(), expected[&f.path]);
        let mut streamed = Vec::new();
        cas.read_file(f).read_to_end(&mut streamed).unwrap();
        assert_eq!(streamed, expected[&f.path]);
    }
    // One missing chunk fails the copy and the stream.
    let big = m.files.iter().find(|f| f.chunks.len() > 1).unwrap();
    std::fs::remove_file(cas.path(&big.chunks[1])).unwrap();
    assert!(matches!(
        cas.materialize(&m, &d.path().join("out2")),
        Err(CasError::Missing(_))
    ));
    assert!(cas.read_file(big).read_to_end(&mut Vec::new()).is_err());
}

/// `cargo test -p nc-cas --release -- --ignored --nocapture small_files_speed`
#[test]
#[ignore = "a measurement"]
#[allow(clippy::print_stderr)]
fn small_files_speed() {
    let d = tempfile::tempdir().unwrap();
    let src = d.path().join("src");
    for i in 0..3000u64 {
        let p = src.join(format!("p{}/f{i}", i % 100));
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, pseudo_random(12_000, i)).unwrap();
    }
    std::fs::write(src.join("big"), pseudo_random(300 * 1024 * 1024, 1)).unwrap();
    let cas = Cas::open(d.path().join("cas")).unwrap();
    let t = std::time::Instant::now();
    let (m, _) = cas.ingest_dir(&src, serde_json::json!({})).unwrap();
    eprintln!("store 3000 small files + 300 MiB: {:?}", t.elapsed());
    let t = std::time::Instant::now();
    cas.materialize(&m, &d.path().join("out")).unwrap();
    eprintln!("copy them out: {:?}", t.elapsed());
}

/// A stream becomes the same tree as the same bytes in a file, and a stream that breaks is an
/// error: a shorter file would look complete.
#[test]
fn a_stream_is_stored_like_a_file() {
    struct Breaks;
    impl std::io::Read for Breaks {
        fn read(&mut self, _: &mut [u8]) -> std::io::Result<usize> {
            Err(std::io::Error::other("connection lost"))
        }
    }

    let dir = tempfile::tempdir().unwrap();
    let cas = Cas::open(dir.path().join("cas")).unwrap();
    // More than one batch of chunks, and not a multiple of anything.
    let data = pseudo_random(70 * 1024 * 1024 + 3, 9);
    let src = dir.path().join("src");
    fs::create_dir_all(&src).unwrap();
    fs::write(src.join("image.tar"), &data).unwrap();
    let meta = serde_json::json!({ "kind": "image" });
    let (file, _) = cas.ingest_dir(&src, meta.clone()).unwrap();
    let (stream, stats) = cas
        .ingest_reader("image.tar", data.as_slice(), meta.clone())
        .unwrap();
    assert_eq!(stream.hash(), file.hash());
    assert_eq!(stats.logical_bytes, data.len() as u64);

    let broken = std::io::Read::chain(&data[..5_000_000], Breaks);
    assert!(
        cas.ingest_reader("image.tar", broken, meta.clone())
            .is_err()
    );
    assert!(
        cas.ingest_reader("../image.tar", data.as_slice(), meta)
            .is_err()
    );
}
