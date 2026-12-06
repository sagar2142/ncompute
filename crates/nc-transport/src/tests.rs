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
    node_with(id, dir)
}

fn node_with(id: Arc<DeviceIdentity>, dir: tempfile::TempDir) -> Node {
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

/// Two agents whose device keys are in the TPM (where this machine has one) complete the
/// pinned mutual-TLS handshake: rustls signs through the identity, never reading the key.
#[tokio::test]
async fn devices_with_keys_in_the_tpm_connect() {
    let device = |name: &str| {
        let dir = tempfile::tempdir().unwrap();
        let id = DeviceIdentity::load_or_create_device(dir.path(), name).unwrap();
        eprintln!("{name}: key storage {}", id.key_storage());
        node_with(Arc::new(id), dir)
    };
    let (a, b) = (device("tpm-a"), device("tpm-b"));
    let cleanup = |n: &Node| {
        #[cfg(windows)]
        let _ = DeviceIdentity::delete_tpm_key(n._dir.path());
        #[cfg(not(windows))]
        let _ = n;
    };
    let (a, b) = if a.info.device_id < b.info.device_id {
        (a, b)
    } else {
        (b, a)
    };
    a.fabric.set_peers(std::slice::from_ref(&b.info));
    b.fabric.set_peers(std::slice::from_ref(&a.info));
    a.fabric.spawn_accept(Arc::new(RefuseHandler));
    b.fabric.spawn_accept(Arc::new(RefuseHandler));
    let r = async {
        a.fabric.connect(&b.info).await?;
        a.fabric.ping(b.info.device_id).await
    }
    .await;
    cleanup(&a);
    cleanup(&b);
    r.unwrap();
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

// ---------------------------------------------------------------- reachability (ADR-0014)

async fn wait_connected(f: &Fabric, peer: DeviceId) -> bool {
    for _ in 0..200 {
        if f.is_connected(peer) {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    false
}

#[tokio::test]
async fn side_channel_shares_the_quic_port() {
    let (a, b) = pair();
    a.fabric.set_peers(std::slice::from_ref(&b.info));
    b.fabric.set_peers(std::slice::from_ref(&a.info));
    a.fabric.spawn_accept(Arc::new(RefuseHandler));
    b.fabric.spawn_accept(Arc::new(RefuseHandler));
    a.fabric.connect(&b.info).await.unwrap();
    // Punch datagrams (and other non-QUIC bytes) to a live QUIC socket are diverted, not
    // fed to QUIC: the connection keeps working.
    for _ in 0..20 {
        a.fabric.punch(&b.info.candidates);
    }
    let raw = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    raw.send_to(&[0x00, 0x01, 0x02], b.info.candidates[0])
        .unwrap();
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(b.fabric.punches_received() >= 20);
    a.fabric.ping(b.info.device_id).await.unwrap();
    assert!(wait_connected(&b.fabric, a.info.device_id).await);
    b.fabric.ping(a.info.device_id).await.unwrap();
}

#[tokio::test]
async fn stun_reports_this_sockets_address() {
    let (relay, stats, _h) = nc_relay::spawn(nc_relay::RelayConfig::new(
        "127.0.0.1:0".parse().unwrap(),
        b"k".to_vec(),
    ))
    .await
    .unwrap();
    let a = node("a");
    let mapped = a.fabric.stun(relay).await.unwrap();
    assert_eq!(mapped, a.fabric.local_addr().unwrap());
    assert_eq!(stats.stun_answered.load(Ordering::Relaxed), 1);
}

#[tokio::test]
async fn relay_only_connection_is_end_to_end_pinned() {
    let secret = b"relay-secret".to_vec();
    let (relay, stats, _h) = nc_relay::spawn(nc_relay::RelayConfig::new(
        "127.0.0.1:0".parse().unwrap(),
        secret.clone(),
    ))
    .await
    .unwrap();
    let (a, b) = pair();
    // No direct candidates at all: the only way is the relay.
    let a_info = PeerInfo {
        candidates: vec![],
        ..a.info.clone()
    };
    let b_info = PeerInfo {
        candidates: vec![],
        ..b.info.clone()
    };
    a.fabric.set_peers(std::slice::from_ref(&b_info));
    b.fabric.set_peers(std::slice::from_ref(&a_info));
    let sink = Arc::new(AtomicU64::new(0));
    a.fabric.spawn_accept(Arc::new(RefuseHandler));
    b.fabric.spawn_accept(Arc::new(Sink(sink.clone())));
    assert!(a.fabric.connect(&b_info).await.is_err(), "no direct path");

    let exp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs()
        + 300;
    let ticket = |holder: &Node, peer: &Node| RelayTicket {
        relay,
        token: nc_relay::Ticket::new(holder.info.device_id, peer.info.device_id, exp).sign(&secret),
    };
    let (ta, tb) = (ticket(&a, &b), ticket(&b, &a));
    let wait = Duration::from_secs(10);
    let (ra, rb) = tokio::join!(
        a.fabric.connect_relayed(&b_info, &ta, wait),
        b.fabric.connect_relayed(&a_info, &tb, wait)
    );
    ra.unwrap();
    rb.unwrap();
    let rtt = a.fabric.ping(b.info.device_id).await.unwrap();
    assert!(rtt < Duration::from_secs(1));
    for (f, peer) in [(&a.fabric, b.info.device_id), (&b.fabric, a.info.device_id)] {
        let s = f.snapshot();
        let p = s.iter().find(|p| p.device_id == peer).unwrap();
        assert!(p.connected && p.relayed, "{p:?}");
        assert!(f.relay_path(peer).is_some());
    }
    // Bulk data through the relay.
    let (mut send, mut recv, _) = a
        .fabric
        .open(b.info.device_id, Channel::Artifact, priority::ARTIFACT)
        .await
        .unwrap();
    let block = vec![7u8; 64 * 1024];
    for _ in 0..64 {
        send.write_all(&block).await.unwrap();
    }
    send.finish().unwrap();
    let _: Envelope = read_msg(&mut recv).await.unwrap();
    assert_eq!(sink.load(Ordering::Relaxed), 4 << 20);
    assert!(stats.forwarded_bytes.load(Ordering::Relaxed) > 4 << 20);

    // A ticket signed with another key is refused by the relay.
    let forged = RelayTicket {
        relay,
        token: nc_relay::Ticket::new(a.info.device_id, b.info.device_id, exp).sign(b"other"),
    };
    let err = a.fabric.relay_bind(&forged).await.unwrap_err().to_string();
    assert!(err.contains("signature"), "{err}");
}

#[tokio::test]
async fn relayed_peer_upgrades_to_a_direct_path() {
    let secret = b"relay-secret".to_vec();
    let (relay, _stats, _h) = nc_relay::spawn(nc_relay::RelayConfig::new(
        "127.0.0.1:0".parse().unwrap(),
        secret.clone(),
    ))
    .await
    .unwrap();
    let (a, b) = pair();
    a.fabric.set_peers(std::slice::from_ref(&b.info));
    b.fabric.set_peers(std::slice::from_ref(&a.info));
    let sink = Arc::new(AtomicU64::new(0));
    a.fabric.spawn_accept(Arc::new(RefuseHandler));
    b.fabric.spawn_accept(Arc::new(Sink(sink.clone())));
    // Start relayed (as when the direct path was not open yet).
    let exp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs()
        + 300;
    let ticket = |holder: &Node, peer: &Node| RelayTicket {
        relay,
        token: nc_relay::Ticket::new(holder.info.device_id, peer.info.device_id, exp).sign(&secret),
    };
    let wait = Duration::from_secs(10);
    let (ta, tb) = (ticket(&a, &b), ticket(&b, &a));
    let (ra, rb) = tokio::join!(
        a.fabric.connect_relayed(&b.info, &ta, wait),
        b.fabric.connect_relayed(&a.info, &tb, wait)
    );
    ra.unwrap();
    rb.unwrap();
    let session = a.fabric.relay_path(b.info.device_id).expect("relayed");
    // The non-dialer never upgrades on its own; the dialer finds the direct path.
    assert!(!b.fabric.try_direct(&a.info).await.unwrap());
    assert!(a.fabric.try_direct(&b.info).await.unwrap());
    assert_eq!(a.fabric.relay_path(b.info.device_id), None);
    assert_eq!(
        a.fabric.peer_addr(b.info.device_id),
        Some(b.fabric.local_addr().unwrap())
    );
    assert_ne!(a.fabric.peer_addr(b.info.device_id), Some(session));
    assert!(wait_connected(&b.fabric, a.info.device_id).await);
    for _ in 0..50 {
        if b.fabric.relay_path(a.info.device_id).is_none() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(
        b.fabric.relay_path(a.info.device_id),
        None,
        "acceptor switched too"
    );
    let snap = a.fabric.snapshot();
    assert!(snap.iter().all(|p| !p.relayed));
    // Traffic now flows on the direct connection.
    let (mut send, mut recv, _) = a
        .fabric
        .open(b.info.device_id, Channel::Artifact, priority::ARTIFACT)
        .await
        .unwrap();
    send.write_all(&[1u8; 1024]).await.unwrap();
    send.finish().unwrap();
    let _: Envelope = read_msg(&mut recv).await.unwrap();
    assert_eq!(sink.load(Ordering::Relaxed), 1024);
    // Already direct: nothing to do.
    assert!(a.fabric.try_direct(&b.info).await.unwrap());
}

/// Drive a TLS handshake between a client and a server config in memory.
fn handshake(
    client: rustls::ClientConfig,
    server: rustls::ServerConfig,
) -> Result<Option<rustls::NamedGroup>, rustls::Error> {
    use rustls::pki_types::ServerName;
    let mut c = rustls::ClientConnection::new(
        Arc::new(client),
        ServerName::IpAddress(Ipv4Addr::new(192, 168, 1, 14).into()),
    )?;
    let mut s = rustls::ServerConnection::new(Arc::new(server))?;
    for _ in 0..10 {
        let mut buf = Vec::new();
        while c.wants_write() {
            c.write_tls(&mut buf).unwrap();
        }
        let mut rd = &buf[..];
        while !rd.is_empty() {
            s.read_tls(&mut rd).unwrap();
        }
        s.process_new_packets()?;
        let mut buf = Vec::new();
        while s.wants_write() {
            s.write_tls(&mut buf).unwrap();
        }
        let mut rd = &buf[..];
        while !rd.is_empty() {
            c.read_tls(&mut rd).unwrap();
        }
        c.process_new_packets()?;
        if !c.is_handshaking() && !s.is_handshaking() {
            return Ok(c.negotiated_key_exchange_group().map(|g| g.name()));
        }
    }
    Err(rustls::Error::General("handshake did not finish".into()))
}

#[test]
fn pinned_https_accepts_only_the_pinned_control_plane_key() {
    let dir = tempfile::tempdir().unwrap();
    let cp = DeviceIdentity::load_or_create(dir.path(), "ncompute-control-plane").unwrap();
    let server = || tls::https_server_config(&cp).unwrap();
    let fp = cp.fingerprint();
    // The 16-byte prefix a join code carries, and the full fingerprint.
    handshake(tls::pinned_https_client(&fp.0[..16]).unwrap(), server()).unwrap();
    handshake(tls::pinned_https_client(&fp.0).unwrap(), server()).unwrap();
    // Someone else's key (an impostor on the same network) is refused.
    let other_dir = tempfile::tempdir().unwrap();
    let other = DeviceIdentity::load_or_create(other_dir.path(), "impostor").unwrap();
    let err = handshake(
        tls::pinned_https_client(&fp.0[..16]).unwrap(),
        tls::https_server_config(&other).unwrap(),
    )
    .unwrap_err();
    assert!(
        err.to_string().contains("does not match the join code"),
        "{err}"
    );
    // A pin must be 16..=32 bytes.
    assert!(tls::pinned_https_client(&fp.0[..8]).is_err());
    assert!(handshake(tls::denying_https_client(), server()).is_err());
}

#[test]
fn key_exchange_is_post_quantum_hybrid_with_a_classical_fallback() {
    use rustls::NamedGroup;
    assert_eq!(
        tls::key_exchange_groups().first(),
        Some(&NamedGroup::X25519MLKEM768),
        "the hybrid group is preferred"
    );
    let dir = tempfile::tempdir().unwrap();
    let cp = DeviceIdentity::load_or_create(dir.path(), "ncompute-control-plane").unwrap();
    let fp = cp.fingerprint();

    // This build on both sides: ML-KEM-768 + X25519.
    let group = handshake(
        tls::pinned_https_client(&fp.0).unwrap(),
        tls::https_server_config(&cp).unwrap(),
    )
    .unwrap();
    assert_eq!(group, Some(NamedGroup::X25519MLKEM768));

    // An older build (ring, classical groups only) still connects, over X25519.
    let old_server = {
        let cert = rustls::pki_types::CertificateDer::from(cp.cert_der().to_vec());
        let key = rustls::pki_types::PrivateKeyDer::Pkcs8(
            rustls::pki_types::PrivatePkcs8KeyDer::from(cp.key_pkcs8_der().unwrap().to_vec()),
        );
        rustls::ServerConfig::builder_with_provider(Arc::new(
            rustls::crypto::ring::default_provider(),
        ))
        .with_protocol_versions(&[&rustls::version::TLS13])
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(vec![cert], key)
        .unwrap()
    };
    let group = handshake(tls::pinned_https_client(&fp.0).unwrap(), old_server).unwrap();
    assert_eq!(group, Some(NamedGroup::X25519));
}

#[tokio::test]
async fn network_change_closes_only_connections_that_stopped_answering() {
    let (a, b) = pair();
    a.fabric.set_peers(std::slice::from_ref(&b.info));
    b.fabric.set_peers(std::slice::from_ref(&a.info));
    a.fabric.spawn_accept(Arc::new(RefuseHandler));
    b.fabric.spawn_accept(Arc::new(RefuseHandler));
    a.fabric.connect(&b.info).await.unwrap();
    let peer = b.info.device_id;

    // The peer still answers: the connection is kept.
    let closed = a
        .fabric
        .recheck_after_network_change(Duration::from_secs(2))
        .await;
    assert!(closed.is_empty());
    assert!(a.fabric.is_connected(peer));

    // The peer stops answering (its path died with the old network): B moves to another
    // socket, so A's packets reach nobody and nothing closes the connection. A zero deadline
    // is not enough to simulate this: Tokio polls the ping before the timer, and with coarse
    // Windows timers a loopback ping could answer first (flaky on CI).
    b.fabric
        .endpoint
        .rebind(std::net::UdpSocket::bind("127.0.0.1:0").unwrap())
        .unwrap();
    // Closed now, instead of after the 30 s idle timeout, so the next sync dials again.
    let closed = a
        .fabric
        .recheck_after_network_change(Duration::from_millis(300))
        .await;
    assert_eq!(closed, vec![peer]);
    assert!(!a.fabric.is_connected(peer));

    // A learns B's new address (as from the control plane): dialing works straight away.
    let moved = PeerInfo {
        candidates: vec![b.fabric.local_addr().unwrap()],
        ..b.info.clone()
    };
    a.fabric.set_peers(std::slice::from_ref(&moved));
    a.fabric.connect(&moved).await.unwrap();
    a.fabric.ping(peer).await.unwrap();
}
