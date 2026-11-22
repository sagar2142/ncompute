//! The relay server.
//!
//! **Main port:** answers STUN Binding requests (address discovery) and `ALLOCATE`
//! (verify the ticket, open or reuse the pair's session, reply with its port).
//!
//! **Session port** (one per device pair): a device sends `BIND` from its QUIC socket. The
//! relay records the address it came from as that holder's side and answers `BOUND`. After
//! that, every QUIC datagram from one bound side goes to the other side. Datagrams from
//! anywhere else are dropped. The relay never parses QUIC beyond its first byte. The
//! payload is end-to-end encrypted between the two devices (pinned mutual TLS 1.3).
//!
//! Limits: idle sessions close after `session_idle`; at most `max_sessions`; each session is
//! rate-limited (token bucket, `session_mbps`), and excess datagrams are dropped so QUIC's
//! congestion control backs off.

use crate::control::{self, Msg};
use crate::stun;
use crate::ticket::Ticket;
use nc_core::DeviceId;
use parking_lot::Mutex;
use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::net::UdpSocket;

#[derive(Debug, Clone)]
pub struct RelayConfig {
    pub bind: SocketAddr,
    pub secret: Vec<u8>,
    pub session_idle: Duration,
    pub max_sessions: usize,
    pub session_mbps: f64,
    /// UDP ports for sessions (inclusive), so cloud firewalls can open a fixed range.
    /// `None` = any port the OS assigns.
    pub port_range: Option<(u16, u16)>,
}

impl RelayConfig {
    pub fn new(bind: SocketAddr, secret: Vec<u8>) -> Self {
        Self {
            bind,
            secret,
            session_idle: Duration::from_secs(60),
            max_sessions: 1000,
            session_mbps: 50.0,
            port_range: None,
        }
    }
}

#[derive(Debug, Default)]
pub struct RelayStats {
    pub stun_answered: AtomicU64,
    pub sessions_opened: AtomicU64,
    pub sessions_active: AtomicU64,
    pub rejected_tickets: AtomicU64,
    pub forwarded_packets: AtomicU64,
    pub forwarded_bytes: AtomicU64,
    pub dropped_packets: AtomicU64,
}

struct Shared {
    cfg: RelayConfig,
    stats: Arc<RelayStats>,
    sessions: Mutex<HashMap<String, u16>>,
}

fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Bind and start the relay. Returns the main address and live statistics.
pub async fn spawn(
    cfg: RelayConfig,
) -> std::io::Result<(SocketAddr, Arc<RelayStats>, tokio::task::JoinHandle<()>)> {
    let sock = Arc::new(UdpSocket::bind(cfg.bind).await?);
    let addr = sock.local_addr()?;
    let stats = Arc::new(RelayStats::default());
    let shared = Arc::new(Shared {
        cfg,
        stats: stats.clone(),
        sessions: Mutex::new(HashMap::new()),
    });
    let h = tokio::spawn(main_loop(sock, shared));
    Ok((addr, stats, h))
}

async fn main_loop(sock: Arc<UdpSocket>, sh: Arc<Shared>) {
    let mut buf = vec![0u8; 2048];
    loop {
        let (n, from) = match sock.recv_from(&mut buf).await {
            Ok(x) => x,
            Err(e) => {
                // ICMP-induced errors (e.g. WSAECONNRESET on Windows) must not stop the relay.
                tracing::debug!(error = %e, "relay recv error");
                continue;
            }
        };
        let pkt = &buf[..n];
        if let Some(txid) = stun::parse_binding_request(pkt) {
            sh.stats.stun_answered.fetch_add(1, Ordering::Relaxed);
            let _ = sock
                .send_to(&stun::binding_response(&txid, from), from)
                .await;
            continue;
        }
        let Some((id, Msg::Allocate { ticket })) = control::decode(pkt) else {
            continue;
        };
        let reply = match allocate(&sh, &ticket).await {
            Ok(port) => Msg::Allocated { port },
            Err(reason) => {
                sh.stats.rejected_tickets.fetch_add(1, Ordering::Relaxed);
                Msg::Error { reason }
            }
        };
        let _ = sock.send_to(&control::encode(id, &reply), from).await;
    }
}

async fn allocate(sh: &Arc<Shared>, token: &str) -> Result<u16, String> {
    let t = Ticket::verify(token, &sh.cfg.secret, now_unix()).map_err(|e| e.to_string())?;
    if let Some(port) = sh.sessions.lock().get(&t.session).copied() {
        return Ok(port);
    }
    if sh.sessions.lock().len() >= sh.cfg.max_sessions {
        return Err("relay at capacity".into());
    }
    let sock = bind_session_port(&sh.cfg).await?;
    let port = sock.local_addr().map_err(|e| e.to_string())?.port();
    {
        let mut s = sh.sessions.lock();
        if let Some(existing) = s.get(&t.session).copied() {
            return Ok(existing); // raced with the other side; theirs wins
        }
        s.insert(t.session.clone(), port);
    }
    sh.stats.sessions_opened.fetch_add(1, Ordering::Relaxed);
    sh.stats.sessions_active.fetch_add(1, Ordering::Relaxed);
    tracing::info!(session = %t.session, port, "relay session opened");
    tokio::spawn(session_loop(sock, sh.clone(), t));
    Ok(port)
}

async fn bind_session_port(cfg: &RelayConfig) -> Result<UdpSocket, String> {
    let ip = cfg.bind.ip();
    let Some((lo, hi)) = cfg.port_range else {
        return UdpSocket::bind(SocketAddr::new(ip, 0))
            .await
            .map_err(|e| e.to_string());
    };
    // Start at a time-derived offset so sessions spread over the range.
    let span = u32::from(hi.saturating_sub(lo)) + 1;
    let start = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.subsec_nanos())
        .unwrap_or(0)
        % span;
    for i in 0..span {
        let port = lo + ((start + i) % span) as u16;
        if let Ok(s) = UdpSocket::bind(SocketAddr::new(ip, port)).await {
            return Ok(s);
        }
    }
    Err("no free session port in the configured range".into())
}

struct Bucket {
    tokens: f64,
    cap: f64,
    rate: f64,
    at: Instant,
}

impl Bucket {
    fn new(mbps: f64) -> Self {
        let rate = mbps * 1e6 / 8.0;
        Self {
            tokens: rate, // one second of burst
            cap: rate,
            rate,
            at: Instant::now(),
        }
    }
    fn take(&mut self, n: usize) -> bool {
        let now = Instant::now();
        self.tokens =
            (self.tokens + now.duration_since(self.at).as_secs_f64() * self.rate).min(self.cap);
        self.at = now;
        if self.tokens >= n as f64 {
            self.tokens -= n as f64;
            true
        } else {
            false
        }
    }
}

async fn session_loop(sock: UdpSocket, sh: Arc<Shared>, t: Ticket) {
    let mut sides: HashMap<DeviceId, SocketAddr> = HashMap::new();
    let mut bucket = Bucket::new(sh.cfg.session_mbps);
    let mut buf = vec![0u8; 2048];
    loop {
        let (n, from) =
            match tokio::time::timeout(sh.cfg.session_idle, sock.recv_from(&mut buf)).await {
                Err(_) => break, // idle
                Ok(Err(e)) => {
                    tracing::debug!(error = %e, "relay session recv error");
                    continue;
                }
                Ok(Ok(x)) => x,
            };
        let pkt = &buf[..n];
        if pkt.first().is_some_and(|b| b & 0xC0 == 0) {
            // Side channel: BIND from a holder of this session's ticket.
            if let Some((id, Msg::Bind { ticket })) = control::decode(pkt) {
                match Ticket::verify(&ticket, &sh.cfg.secret, now_unix()) {
                    Ok(b) if b.session == t.session => {
                        sides.insert(b.holder, from);
                        let _ = sock.send_to(&control::encode(id, &Msg::Bound), from).await;
                    }
                    Ok(_) | Err(_) => {
                        sh.stats.rejected_tickets.fetch_add(1, Ordering::Relaxed);
                        let reply = Msg::Error {
                            reason: "ticket not valid for this session".into(),
                        };
                        let _ = sock.send_to(&control::encode(id, &reply), from).await;
                    }
                }
            }
            continue;
        }
        // Data: only between the two bound sides.
        let to = match (sides.get(&t.a), sides.get(&t.b)) {
            (Some(a), Some(b)) if *a == from => Some(*b),
            (Some(a), Some(b)) if *b == from => Some(*a),
            _ => None,
        };
        match to {
            Some(dest) if bucket.take(n) => {
                if sock.send_to(pkt, dest).await.is_ok() {
                    sh.stats.forwarded_packets.fetch_add(1, Ordering::Relaxed);
                    sh.stats
                        .forwarded_bytes
                        .fetch_add(n as u64, Ordering::Relaxed);
                }
            }
            _ => {
                sh.stats.dropped_packets.fetch_add(1, Ordering::Relaxed);
            }
        }
    }
    sh.sessions.lock().remove(&t.session);
    sh.stats.sessions_active.fetch_sub(1, Ordering::Relaxed);
    tracing::info!(session = %t.session, "relay session closed (idle)");
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn recv(s: &UdpSocket) -> Option<(Vec<u8>, SocketAddr)> {
        let mut buf = [0u8; 64];
        let (n, from) = tokio::time::timeout(Duration::from_millis(300), s.recv_from(&mut buf))
            .await
            .ok()?
            .ok()?;
        Some((buf[..n].to_vec(), from))
    }

    async fn ask(sock: &UdpSocket, to: SocketAddr, pkt: &[u8]) -> Vec<u8> {
        sock.send_to(pkt, to).await.unwrap();
        let mut b = vec![0u8; 2048];
        let (n, _) = tokio::time::timeout(Duration::from_secs(2), sock.recv_from(&mut b))
            .await
            .unwrap()
            .unwrap();
        b.truncate(n);
        b
    }

    #[tokio::test]
    async fn stun_allocate_bind_and_forward_only_between_sides() {
        let secret = b"s3cret".to_vec();
        let (relay, stats, _h) = spawn(RelayConfig::new(
            "127.0.0.1:0".parse().unwrap(),
            secret.clone(),
        ))
        .await
        .unwrap();
        let a = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let b = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let stranger = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let (ida, idb) = (DeviceId::new(), DeviceId::new());
        let exp = now_unix() + 60;
        let ta = Ticket::new(ida, idb, exp).sign(&secret);
        let tb = Ticket::new(idb, ida, exp).sign(&secret);

        // STUN: the relay reports the address it sees.
        let r = ask(&a, relay, &stun::binding_request(&[9; 12])).await;
        assert_eq!(
            stun::parse_binding_response(&r).unwrap().1,
            a.local_addr().unwrap()
        );

        // Both sides allocate the same session.
        let port = |r: Vec<u8>| match control::decode(&r) {
            Some((_, Msg::Allocated { port })) => port,
            other => panic!("{other:?}"),
        };
        let pa = port(
            ask(
                &a,
                relay,
                &control::encode(1, &Msg::Allocate { ticket: ta.clone() }),
            )
            .await,
        );
        let pb = port(
            ask(
                &b,
                relay,
                &control::encode(2, &Msg::Allocate { ticket: tb.clone() }),
            )
            .await,
        );
        assert_eq!(pa, pb);
        let session = SocketAddr::new(relay.ip(), pa);

        // A forged ticket is refused.
        let bad = Ticket::new(ida, idb, exp).sign(b"wrong");
        let r = ask(
            &stranger,
            relay,
            &control::encode(3, &Msg::Allocate { ticket: bad }),
        )
        .await;
        assert!(matches!(control::decode(&r), Some((_, Msg::Error { .. }))));

        // Bind both sides, then data flows only between them.
        for (s, t) in [(&a, &ta), (&b, &tb)] {
            let r = ask(
                s,
                session,
                &control::encode(4, &Msg::Bind { ticket: t.clone() }),
            )
            .await;
            assert_eq!(control::decode(&r), Some((4, Msg::Bound)));
        }
        let quic_like = [0xC0u8, 1, 2, 3, 4];
        a.send_to(&quic_like, session).await.unwrap();
        assert_eq!(recv(&b).await, Some((quic_like.to_vec(), session)), "a → b");
        b.send_to(&quic_like, session).await.unwrap();
        assert_eq!(recv(&a).await, Some((quic_like.to_vec(), session)), "b → a");
        // A third party cannot inject into the session.
        stranger.send_to(&[0xC0, 9, 9], session).await.unwrap();
        assert_eq!(recv(&a).await, None);
        assert_eq!(recv(&b).await, None);
        assert_eq!(stats.forwarded_packets.load(Ordering::Relaxed), 2);
        assert!(
            stats.dropped_packets.load(Ordering::Relaxed) >= 1,
            "stranger's packet dropped"
        );
        assert_eq!(stats.stun_answered.load(Ordering::Relaxed), 1);
        assert!(stats.rejected_tickets.load(Ordering::Relaxed) >= 1);
    }

    #[tokio::test]
    async fn session_ports_stay_in_the_configured_range() {
        let mut cfg = RelayConfig::new("127.0.0.1:0".parse().unwrap(), b"k".to_vec());
        cfg.port_range = Some((47900, 47909));
        for _ in 0..3 {
            let s = bind_session_port(&cfg).await.unwrap();
            let p = s.local_addr().unwrap().port();
            assert!((47900..=47909).contains(&p), "{p}");
        }
    }

    #[test]
    fn token_bucket_limits_rate() {
        let mut b = Bucket::new(8.0); // 1 MB/s, 1 s burst
        assert!(b.take(900_000));
        assert!(!b.take(200_000));
    }
}
