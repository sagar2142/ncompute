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
//!
//! **Reflection.** A STUN answer is up to 2.2× its request, so a spoofed source could aim
//! answers at a victim. The main port therefore answers each source IP at most
//! `per_source_rps` times per second (burst `per_source_burst`), and all sources together at
//! most `main_reply_rps`. Excess requests get no reply. Devices ask every few minutes, far
//! below either limit.

use crate::control::{self, Msg};
use crate::stun;
use crate::ticket::Ticket;
use nc_core::DeviceId;
use parking_lot::Mutex;
use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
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
    /// Main-port replies per source IP per second, and the burst allowed after idle.
    pub per_source_rps: f64,
    pub per_source_burst: f64,
    /// Main-port replies per second, all sources together.
    pub main_reply_rps: f64,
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
            per_source_rps: 20.0,
            per_source_burst: 40.0,
            main_reply_rps: 2000.0,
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
    /// Main-port requests not answered because of the per-source or global limit.
    pub rate_limited: AtomicU64,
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
    let mut limit = SourceLimiter::new(&sh.cfg);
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
        let stun = stun::parse_binding_request(pkt);
        let allocate_req = if stun.is_none() {
            control::decode(pkt)
        } else {
            None
        };
        if stun.is_none() && allocate_req.is_none() {
            continue; // not ours: no reply, no limiter state
        }
        if !limit.allow(from.ip(), Instant::now()) {
            sh.stats.rate_limited.fetch_add(1, Ordering::Relaxed);
            continue;
        }
        if let Some(txid) = stun {
            sh.stats.stun_answered.fetch_add(1, Ordering::Relaxed);
            let _ = sock
                .send_to(&stun::binding_response(&txid, from), from)
                .await;
            continue;
        }
        let Some((id, Msg::Allocate { ticket })) = allocate_req else {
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
        Self::per_second(rate, rate, Instant::now()) // one second of burst
    }
    fn per_second(rate: f64, cap: f64, now: Instant) -> Self {
        Self {
            tokens: cap,
            cap,
            rate,
            at: now,
        }
    }
    fn take(&mut self, n: usize) -> bool {
        self.take_at(n as f64, Instant::now())
    }
    fn take_at(&mut self, n: f64, now: Instant) -> bool {
        self.tokens = (self.tokens
            + now.saturating_duration_since(self.at).as_secs_f64() * self.rate)
            .min(self.cap);
        self.at = now;
        if self.tokens >= n {
            self.tokens -= n;
            true
        } else {
            false
        }
    }
    /// Refilled to the cap by `now`: equivalent to having no state at all.
    fn is_full_at(&self, now: Instant) -> bool {
        self.tokens + now.saturating_duration_since(self.at).as_secs_f64() * self.rate >= self.cap
    }
}

/// Main-port admission: a token bucket per source IP plus a global one. The per-source
/// table is bounded; entries that have refilled are pruned. If it is still full (a flood of
/// spoofed sources, each sending once), new sources are checked against the global bucket
/// only, which is what bounds a spread-out reflection anyway.
struct SourceLimiter {
    rate: f64,
    burst: f64,
    sources: HashMap<IpAddr, Bucket>,
    global: Bucket,
    last_prune: Instant,
}

impl SourceLimiter {
    const MAX_SOURCES: usize = 100_000;
    const PRUNE_EVERY: Duration = Duration::from_secs(10);

    fn new(cfg: &RelayConfig) -> Self {
        let now = Instant::now();
        Self {
            rate: cfg.per_source_rps,
            burst: cfg.per_source_burst.max(1.0),
            sources: HashMap::new(),
            global: Bucket::per_second(cfg.main_reply_rps, cfg.main_reply_rps.max(1.0), now),
            last_prune: now,
        }
    }

    fn allow(&mut self, ip: IpAddr, now: Instant) -> bool {
        if now.saturating_duration_since(self.last_prune) >= Self::PRUNE_EVERY
            || self.sources.len() >= Self::MAX_SOURCES
        {
            self.sources.retain(|_, b| !b.is_full_at(now));
            self.last_prune = now;
        }
        use std::collections::hash_map::Entry;
        let room = self.sources.len() < Self::MAX_SOURCES;
        let per_source = match self.sources.entry(ip) {
            Entry::Occupied(mut e) => e.get_mut().take_at(1.0, now),
            Entry::Vacant(v) if room => {
                let mut b = Bucket::per_second(self.rate, self.burst, now);
                let ok = b.take_at(1.0, now);
                v.insert(b);
                ok
            }
            Entry::Vacant(_) => true,
        };
        per_source && self.global.take_at(1.0, now)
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
    fn source_limiter_caps_each_source_and_the_total() {
        let mut cfg = RelayConfig::new("127.0.0.1:0".parse().unwrap(), b"k".to_vec());
        cfg.per_source_rps = 10.0;
        cfg.per_source_burst = 20.0;
        cfg.main_reply_rps = 50.0;
        let mut l = SourceLimiter::new(&cfg);
        let t0 = Instant::now();
        let victim: IpAddr = "198.51.100.1".parse().unwrap();
        // A burst from one source: 20 answered, the rest dropped.
        let ok = (0..100).filter(|_| l.allow(victim, t0)).count();
        assert_eq!(ok, 20);
        // One second later it has 10 more.
        let t1 = t0 + Duration::from_secs(1);
        assert_eq!((0..100).filter(|_| l.allow(victim, t1)).count(), 10);
        // Many sources at once: each is within its own limit, but the global bucket (50/s,
        // burst 50; refilled to 50 by now) binds.
        let t2 = t1 + Duration::from_millis(400);
        let spread = (0..200u32)
            .filter(|i| l.allow(IpAddr::from([203, 0, 113, (*i % 250) as u8]), t2))
            .count();
        assert_eq!(spread, 50);
        // Idle sources are forgotten.
        let later = t2 + Duration::from_secs(60);
        l.allow(victim, later);
        assert_eq!(l.sources.len(), 1);
    }

    #[tokio::test]
    async fn main_port_stops_answering_a_flooding_source() {
        let mut cfg = RelayConfig::new("127.0.0.1:0".parse().unwrap(), b"k".to_vec());
        cfg.per_source_rps = 1.0;
        cfg.per_source_burst = 5.0;
        let (relay, stats, _h) = spawn(cfg).await.unwrap();
        let s = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        for i in 0..20u8 {
            s.send_to(&stun::binding_request(&[i; 12]), relay)
                .await
                .unwrap();
        }
        let mut answers = 0;
        while recv(&s).await.is_some() {
            answers += 1;
        }
        assert_eq!(answers, 5);
        assert_eq!(stats.rate_limited.load(Ordering::Relaxed), 15);
        // Garbage is ignored without touching the limiter.
        s.send_to(b"junk", relay).await.unwrap();
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(stats.rate_limited.load(Ordering::Relaxed), 15);
    }

    #[test]
    fn token_bucket_limits_rate() {
        let mut b = Bucket::new(8.0); // 1 MB/s, 1 s burst
        assert!(b.take(900_000));
        assert!(!b.take(200_000));
    }
}
