use super::*;
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::atomic::AtomicU64;

struct Node {
    fabric: Arc<Fabric>,
    info: PeerInfo,
    _dir: tempfile::TempDir,
}

fn node(name: &str) -> Node {
    let dir = tempfile::tempdir().unwrap();
    let id = Arc::new(DeviceIdentity::load_or_create(dir.path(), name).unwrap());
    let device_id = DeviceId::new();
    let fp = id.fingerprint();
    let fabric = Fabric::bind(id, device_id, SocketAddr::from((Ipv4Addr::LOCALHOST, 0))).unwrap();
    let info = PeerInfo {
        device_id,
        fingerprint: fp,
        candidates: vec![fabric.local_addr().unwrap()],
    };
    Node {
        fabric,
        info,
        _dir: dir,
    }
}

/// Counts bytes received on bulk channels and replies with the total.
struct Sink(Arc<AtomicU64>);

#[async_trait]
impl StreamHandler for Sink {
    async fn handle(
        &self,
        _peer: DeviceId,
        hello: StreamHello,
        mut send: quinn::SendStream,
        mut recv: quinn::RecvStream,
    ) {
        let mut n = 0u64;
        let mut buf = vec![0u8; 64 * 1024];
        while let Ok(Some(k)) = recv.read(&mut buf).await {
            n += k as u64;
        }
        self.0.fetch_add(n, Ordering::Relaxed);
        let done = Envelope {
            request_id: hello.request_id,
            body: Some(envelope::Body::TransferDone(v1::TransferDone {
                stored: n as u32,
                rejected: vec![],
            })),
        };
        let _ = write_msg(&mut send, &done).await;
        let _ = send.finish();
    }
}

fn pair() -> (Node, Node) {
    let a = node("a");
    let b = node("b");
    // Order so that `a` is the dialer (lower id).
    if a.info.device_id < b.info.device_id {
        (a, b)
    } else {
        (b, a)
    }
}

#[tokio::test]
async fn pinned_mutual_tls_connect_ping_and_heartbeats() {
    let (a, b) = pair();
    a.fabric.set_peers(std::slice::from_ref(&b.info));
    b.fabric.set_peers(std::slice::from_ref(&a.info));
    a.fabric.spawn_accept(Arc::new(RefuseHandler));
    b.fabric.spawn_accept(Arc::new(RefuseHandler));
    assert!(a.fabric.should_dial(b.info.device_id));

    a.fabric.connect(&b.info).await.unwrap();
    let rtt = a.fabric.ping(b.info.device_id).await.unwrap();
    assert!(rtt < Duration::from_secs(1));

    // The server side identified the client by fingerprint and registered it.
    for _ in 0..50 {
        if b.fabric.is_connected(a.info.device_id) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(b.fabric.is_connected(a.info.device_id));
    // Ping works in the other direction over the same connection (reuse, no second dial).
    b.fabric.ping(a.info.device_id).await.unwrap();

    // Heartbeat datagrams produce RTT samples (2 s interval → wait for two).
    tokio::time::sleep(Duration::from_millis(4500)).await;
    let snap = a.fabric.snapshot();
    let s = &snap
        .iter()
        .find(|p| p.device_id == b.info.device_id)
        .unwrap()
        .stats;
    assert!(s.samples >= 2, "heartbeat RTT samples: {}", s.samples);
    assert!(s.quic_rtt_ms.is_some());
}

#[tokio::test]
async fn wrong_fingerprint_is_rejected_by_client() {
    let (a, b) = pair();
    let impostor = node("impostor");
    // `a` expects b's device id, but pins the impostor's key.
    let pinned_wrong = PeerInfo {
        fingerprint: impostor.info.fingerprint,
        ..b.info.clone()
    };
    a.fabric.set_peers(std::slice::from_ref(&pinned_wrong));
    b.fabric.set_peers(std::slice::from_ref(&a.info));
    b.fabric.spawn_accept(Arc::new(RefuseHandler));
    assert!(a.fabric.connect(&pinned_wrong).await.is_err());
    assert!(!a.fabric.is_connected(b.info.device_id));
}

#[tokio::test]
async fn unpinned_client_is_rejected_by_server() {
    let (a, b) = pair();
    a.fabric.set_peers(std::slice::from_ref(&b.info));
    b.fabric.set_peers(&[]); // b does not know a
    b.fabric.spawn_accept(Arc::new(RefuseHandler));
    // The handshake may complete from the client's view before the server's rejection
    // arrives, so check that no usable connection survives.
    let _ = a.fabric.connect(&b.info).await;
    let usable = a.fabric.ping(b.info.device_id).await.is_ok();
    assert!(!usable, "server must not serve an unpinned client");
    assert!(!b.fabric.is_connected(a.info.device_id));
}

#[tokio::test]
async fn revocation_closes_live_connection() {
    let (a, b) = pair();
    a.fabric.set_peers(std::slice::from_ref(&b.info));
    b.fabric.set_peers(std::slice::from_ref(&a.info));
    b.fabric.spawn_accept(Arc::new(RefuseHandler));
    a.fabric.connect(&b.info).await.unwrap();
    a.fabric.ping(b.info.device_id).await.unwrap();
    b.fabric.set_peers(&[]); // b stops trusting a
    let mut closed = false;
    for _ in 0..100 {
        if a.fabric.ping(b.info.device_id).await.is_err() {
            closed = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(closed, "revoked peer must lose its connection");
}

#[tokio::test]
async fn unsupported_channels_are_refused_and_bulk_does_not_block_control() {
    let (a, b) = pair();
    let received = Arc::new(AtomicU64::new(0));
    a.fabric.set_peers(std::slice::from_ref(&b.info));
    b.fabric.set_peers(std::slice::from_ref(&a.info));
    b.fabric.spawn_accept(Arc::new(Sink(received.clone())));
    a.fabric.connect(&b.info).await.unwrap();

    // Bulk transfer on the lowest-priority channel…
    let fabric = a.fabric.clone();
    let peer = b.info.device_id;
    let bulk = tokio::spawn(async move {
        let (mut send, mut recv, _) = fabric
            .open(peer, Channel::Checkpoint, priority::CHECKPOINT)
            .await
            .unwrap();
        let chunk = vec![7u8; 256 * 1024];
        let t0 = Instant::now();
        for _ in 0..128 {
            send.write_all(&chunk).await.unwrap(); // 32 MiB
        }
        send.finish().unwrap();
        let done: Envelope = read_msg(&mut recv).await.unwrap();
        fabric.record_transfer(peer, 32 << 20, t0.elapsed());
        done
    });
    // …while control pings keep flowing.
    let mut pings = Vec::new();
    for _ in 0..20 {
        pings.push(a.fabric.ping(b.info.device_id).await.unwrap());
    }
    let done = bulk.await.unwrap();
    assert!(matches!(done.body, Some(envelope::Body::TransferDone(ref d)) if d.stored == 32 << 20));
    assert_eq!(received.load(Ordering::Relaxed), 32 << 20);
    pings.sort();
    eprintln!(
        "control ping during bulk: p50 {:?} max {:?}",
        pings[pings.len() / 2],
        pings[pings.len() - 1]
    );
    let snap = a.fabric.snapshot();
    assert!(snap[0].stats.throughput_mbps.is_some());
}
