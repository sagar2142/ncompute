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
    for bad in ["../evil", "/etc/passwd", "a/../../b", "a\\b", ""] {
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
