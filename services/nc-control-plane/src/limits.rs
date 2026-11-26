//! Brute-force protection for sign-in and sign-up (ADR-0019): failed sign-ins are counted
//! per account and per client address in a sliding window, and new accounts per client
//! address. In memory: one control plane process serves a group; a restart forgets the
//! counts, which only shortens a lockout.

use axum::extract::{ConnectInfo, FromRequestParts};
use axum::http::request::Parts;
use std::collections::HashMap;
use std::convert::Infallible;
use std::net::{IpAddr, SocketAddr};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// Failed sign-ins are remembered this long.
pub const LOGIN_WINDOW: Duration = Duration::from_secs(15 * 60);
/// Wrong passwords for one account within the window before it is locked for the rest of
/// the window (an attacker gets 5 guesses per 15 minutes).
pub const MAX_FAILS_PER_ACCOUNT: usize = 5;
/// Wrong passwords from one address, over all accounts (password spraying).
pub const MAX_FAILS_PER_ADDRESS: usize = 20;
/// New accounts from one address per hour.
pub const SIGNUP_WINDOW: Duration = Duration::from_secs(60 * 60);
pub const MAX_SIGNUPS_PER_ADDRESS: usize = 10;
const CHALLENGE_WINDOW: Duration = Duration::from_secs(60);
const MAX_CHALLENGES_PER_ADDRESS: usize = 120;
/// Bound on remembered keys (memory stays small under a flood of distinct emails).
const MAX_KEYS: usize = 50_000;

#[derive(Default)]
pub struct Limits {
    inner: Mutex<Inner>,
}

impl std::fmt::Debug for Limits {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Limits")
    }
}

#[derive(Default)]
struct Inner {
    by_account: HashMap<String, Vec<Instant>>,
    by_address: HashMap<IpAddr, Vec<Instant>>,
    signups: HashMap<IpAddr, Vec<Instant>>,
    challenges: HashMap<IpAddr, Vec<Instant>>,
}

/// Seconds until the oldest event leaves the window, when `events` reached `max`.
fn blocked(
    events: Option<&Vec<Instant>>,
    max: usize,
    window: Duration,
    now: Instant,
) -> Option<Duration> {
    let live: Vec<&Instant> = events?
        .iter()
        .filter(|t| now.duration_since(**t) < window)
        .collect();
    if live.len() < max {
        return None;
    }
    let oldest = **live.iter().min()?;
    Some(window.saturating_sub(now.duration_since(oldest)))
}

fn record<K: std::hash::Hash + Eq>(
    map: &mut HashMap<K, Vec<Instant>>,
    key: K,
    window: Duration,
    now: Instant,
) {
    if map.len() >= MAX_KEYS {
        map.retain(|_, v| v.iter().any(|t| now.duration_since(*t) < window));
        if map.len() >= MAX_KEYS {
            map.clear(); // still full of live keys: a flood; forgetting only shortens lockouts
        }
    }
    let v = map.entry(key).or_default();
    v.retain(|t| now.duration_since(*t) < window);
    v.push(now);
}

impl Limits {
    pub fn take_challenge(&self, address: Option<IpAddr>) -> Result<(), Duration> {
        let Some(ip) = address else {
            return Ok(());
        };
        let now = Instant::now();
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(wait) = blocked(
            g.challenges.get(&ip),
            MAX_CHALLENGES_PER_ADDRESS,
            CHALLENGE_WINDOW,
            now,
        ) {
            return Err(wait);
        }
        record(&mut g.challenges, ip, CHALLENGE_WINDOW, now);
        Ok(())
    }

    /// `Err(retry_after)` while the account or the address is locked.
    pub fn check_login(&self, account: &str, address: Option<IpAddr>) -> Result<(), Duration> {
        let now = Instant::now();
        let g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let a = blocked(
            g.by_account.get(account),
            MAX_FAILS_PER_ACCOUNT,
            LOGIN_WINDOW,
            now,
        );
        let b = address.and_then(|ip| {
            blocked(
                g.by_address.get(&ip),
                MAX_FAILS_PER_ADDRESS,
                LOGIN_WINDOW,
                now,
            )
        });
        match a.max(b) {
            Some(wait) => Err(wait),
            None => Ok(()),
        }
    }

    pub fn login_failed(&self, account: &str, address: Option<IpAddr>) {
        let now = Instant::now();
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        record(&mut g.by_account, account.to_string(), LOGIN_WINDOW, now);
        if let Some(ip) = address {
            record(&mut g.by_address, ip, LOGIN_WINDOW, now);
        }
    }

    /// A correct password clears the account's failures (not the address's).
    pub fn login_ok(&self, account: &str) {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        g.by_account.remove(account);
    }

    pub fn check_signup(&self, address: Option<IpAddr>) -> Result<(), Duration> {
        let Some(ip) = address else {
            return Ok(());
        };
        let g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        match blocked(
            g.signups.get(&ip),
            MAX_SIGNUPS_PER_ADDRESS,
            SIGNUP_WINDOW,
            Instant::now(),
        ) {
            Some(wait) => Err(wait),
            None => Ok(()),
        }
    }

    pub fn signed_up(&self, address: Option<IpAddr>) {
        if let Some(ip) = address {
            let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            record(&mut g.signups, ip, SIGNUP_WINDOW, Instant::now());
        }
    }
}

/// The client's address, when the server was started with connection info (`main`).
pub struct ClientIp(pub Option<IpAddr>);

impl<S: Send + Sync> FromRequestParts<S> for ClientIp {
    type Rejection = Infallible;

    async fn from_request_parts(parts: &mut Parts, _: &S) -> Result<Self, Self::Rejection> {
        Ok(Self(
            parts
                .extensions
                .get::<ConnectInfo<SocketAddr>>()
                .map(|c| c.0.ip()),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn account_locks_after_five_failures_and_a_success_clears_it() {
        let l = Limits::default();
        let ip: IpAddr = "192.168.1.9".parse().unwrap();
        for _ in 0..MAX_FAILS_PER_ACCOUNT {
            assert!(l.check_login("a@x.org", Some(ip)).is_ok());
            l.login_failed("a@x.org", Some(ip));
        }
        let wait = l.check_login("a@x.org", Some(ip)).unwrap_err();
        assert!(wait <= LOGIN_WINDOW && wait > LOGIN_WINDOW - Duration::from_secs(5));
        // Another account from the same address is not locked yet.
        assert!(l.check_login("b@x.org", Some(ip)).is_ok());
        l.login_ok("a@x.org");
        assert!(l.check_login("a@x.org", Some(ip)).is_ok());
    }

    #[test]
    fn address_locks_after_spraying_many_accounts() {
        let l = Limits::default();
        let ip: IpAddr = "10.0.0.7".parse().unwrap();
        for i in 0..MAX_FAILS_PER_ADDRESS {
            l.login_failed(&format!("user{i}@x.org"), Some(ip));
        }
        assert!(l.check_login("fresh@x.org", Some(ip)).is_err());
        assert!(
            l.check_login("fresh@x.org", Some("10.0.0.8".parse().unwrap()))
                .is_ok()
        );
    }

    #[test]
    fn signups_per_address_are_bounded() {
        let l = Limits::default();
        let ip: IpAddr = "10.1.1.1".parse().unwrap();
        for _ in 0..MAX_SIGNUPS_PER_ADDRESS {
            assert!(l.check_signup(Some(ip)).is_ok());
            l.signed_up(Some(ip));
        }
        assert!(l.check_signup(Some(ip)).is_err());
        assert!(l.check_signup(None).is_ok());
    }
}
