//! LAN discovery (ADR-0025): a computer hosting a group announces itself on the local network
//! with mDNS, so other computers can show "nearby groups" and find the host again when its
//! address changes (DHCP).
//!
//! Security model:
//! - The announcement carries no secret: the host computer's name, the control plane port and
//!   the first 16 bytes of its TLS key fingerprint (the same pin every join code already
//!   contains). Joining still needs the join code, whose invite part is never announced.
//! - Announcements are untrusted. A discovered address is used only to reach a control plane
//!   whose pin the user's join code already names, so the TLS pin check rejects an impostor.
//!   Discovery never introduces a new pin and never sends a join code anywhere.
//! - Only private (RFC 1918) addresses are accepted, so an announcement cannot point the agent
//!   at a public or loopback address. Names are cleaned of control characters and shortened,
//!   and results are capped.
//! - Owners can turn announcements off; only a computer that hosts a group announces at all.

use crate::state::Shared;
use mdns_sd::{ResolvedService, ServiceDaemon, ServiceEvent, ServiceInfo};
use parking_lot::Mutex;
use serde::Serialize;
use std::net::Ipv4Addr;
use std::time::{Duration, Instant};

pub const SERVICE: &str = "_ncompute._tcp.local.";
/// Agent setting: `"off"` stops announcing. Anything else (or unset) announces while hosting.
pub const SETTING: &str = "lan-discovery";
const MAX_RESULTS: usize = 32;
const MAX_NAME_CHARS: usize = 40;
const PIN_HEX: usize = 32;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Nearby {
    /// The hosting computer's name, as it announced it (untrusted, cleaned).
    pub name: String,
    pub address: Ipv4Addr,
    pub port: u16,
    /// Hex of the first 16 bytes of the control plane's key fingerprint.
    pub pin: String,
    /// Hosting generation as announced (ADR-0027; 0 from older hosts). A hint for ordering
    /// only: the generation that counts is read from the host over the pinned connection.
    #[serde(default)]
    pub generation: i64,
}

pub struct Discovery {
    daemon: Option<ServiceDaemon>,
    /// (fullname, what was announced) of the current announcement.
    announced: Mutex<Option<(String, Nearby)>>,
}

impl std::fmt::Debug for Discovery {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Discovery")
            .field("available", &self.daemon.is_some())
            .finish()
    }
}

impl Default for Discovery {
    fn default() -> Self {
        Self::new()
    }
}

impl Discovery {
    pub fn new() -> Self {
        let daemon = ServiceDaemon::new()
            .map_err(|e| tracing::warn!(error = %e, "LAN discovery unavailable"))
            .ok();
        Self {
            daemon,
            announced: Mutex::new(None),
        }
    }

    /// Announce this computer's group host. Re-announces only when something changed.
    pub fn announce(
        &self,
        name: &str,
        address: Ipv4Addr,
        port: u16,
        pin: &str,
        generation: i64,
    ) -> anyhow::Result<()> {
        let Some(daemon) = &self.daemon else {
            return Ok(());
        };
        let want = Nearby {
            name: clean_name(name),
            address,
            port,
            pin: pin
                .chars()
                .take(PIN_HEX)
                .collect::<String>()
                .to_ascii_lowercase(),
            generation,
        };
        let mut current = self.announced.lock();
        if current.as_ref().is_some_and(|(_, n)| *n == want) {
            return Ok(());
        }
        if let Some((fullname, _)) = current.take() {
            let _ = daemon.unregister(&fullname);
        }
        // The instance name must be unique on the link; the pin prefix is.
        let instance = format!("ncompute-{}", &want.pin[..12.min(want.pin.len())]);
        let host = format!("{instance}.local.");
        let generation = want.generation.to_string();
        let info = ServiceInfo::new(
            SERVICE,
            &instance,
            &host,
            std::net::IpAddr::V4(want.address),
            want.port,
            &[
                ("v", "1"),
                ("name", want.name.as_str()),
                ("pin", want.pin.as_str()),
                ("gen", generation.as_str()),
            ][..],
        )?;
        let fullname = info.get_fullname().to_string();
        daemon.register(info)?;
        tracing::info!(%address, port, "announcing the group host on the local network");
        *current = Some((fullname, want));
        Ok(())
    }

    pub fn withdraw(&self) {
        let (Some(daemon), Some((fullname, _))) = (&self.daemon, self.announced.lock().take())
        else {
            return;
        };
        let _ = daemon.unregister(&fullname);
        tracing::info!("stopped announcing the group host");
    }

    pub fn is_announcing(&self) -> bool {
        self.announced.lock().is_some()
    }

    /// Group hosts announced on the local network, collected for `wait`. Blocking.
    pub fn browse(&self, wait: Duration) -> Vec<Nearby> {
        let Some(daemon) = &self.daemon else {
            return Vec::new();
        };
        let Ok(rx) = daemon.browse(SERVICE) else {
            return Vec::new();
        };
        let deadline = Instant::now() + wait;
        let mut out: Vec<Nearby> = Vec::new();
        while let Some(left) = deadline.checked_duration_since(Instant::now()) {
            match rx.recv_timeout(left) {
                Ok(ServiceEvent::ServiceResolved(r)) => {
                    for n in parse(&r) {
                        if out.len() < MAX_RESULTS && !out.contains(&n) {
                            out.push(n);
                        }
                    }
                }
                Ok(_) => {}
                Err(_) => break,
            }
        }
        let _ = daemon.stop_browse(SERVICE);
        out.sort_by(|a, b| a.name.cmp(&b.name).then(a.address.cmp(&b.address)));
        out
    }
}

/// Validate an announcement. Anything unexpected is dropped rather than repaired.
fn parse(r: &ResolvedService) -> Vec<Nearby> {
    if r.get_property_val_str("v") != Some("1") || r.get_port() == 0 {
        return Vec::new();
    }
    let Some(pin) = r.get_property_val_str("pin").filter(|p| valid_pin(p)) else {
        return Vec::new();
    };
    let name = clean_name(r.get_property_val_str("name").unwrap_or("Ncompute host"));
    let generation = r
        .get_property_val_str("gen")
        .map_or(Some(0), parse_generation)
        .unwrap_or(0);
    let mut addrs: Vec<Ipv4Addr> = r
        .get_addresses_v4()
        .into_iter()
        .filter(|a| a.is_private())
        .collect();
    addrs.sort();
    addrs
        .into_iter()
        .take(4)
        .map(|address| Nearby {
            name: name.clone(),
            address,
            port: r.get_port(),
            pin: pin.to_string(),
            generation,
        })
        .collect()
}

/// Up to 18 decimal digits (no sign): anything else is ignored.
fn parse_generation(g: &str) -> Option<i64> {
    (!g.is_empty() && g.len() <= 18 && g.bytes().all(|b| b.is_ascii_digit()))
        .then(|| g.parse().ok())
        .flatten()
}

fn valid_pin(p: &str) -> bool {
    p.len() == PIN_HEX && p.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// Printable characters only, trimmed and shortened: announcements are shown to people.
pub fn clean_name(raw: &str) -> String {
    let s: String = raw
        .chars()
        .filter(|c| !c.is_control() && !matches!(c, '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'))
        .take(MAX_NAME_CHARS)
        .collect();
    let s = s.trim();
    if s.is_empty() {
        "Ncompute host".into()
    } else {
        s.into()
    }
}

/// The address announced for the join code's own control plane, when it differs from the code's
/// (the host's address changed). Only an exact pin match counts; the newest generation wins.
pub fn relocated(
    nearby: &[Nearby],
    code: &crate::joincode::JoinCode,
) -> Option<crate::joincode::JoinCode> {
    let pin = hex::encode(code.pin?);
    let crate::joincode::Host::V4(current) = code.host else {
        return None;
    };
    crate::backup_host::same_key_elsewhere(nearby, &pin, Some((current, code.port)))
        .first()
        .map(|n| crate::joincode::JoinCode {
            host: crate::joincode::Host::V4(n.address),
            port: n.port,
            ..code.clone()
        })
}

pub async fn enabled(s: &Shared) -> bool {
    s.db.get_setting(SETTING).await.ok().flatten().as_deref() != Some("off")
}

/// Keep the announcement in line with hosting and the owner's setting.
pub async fn announce_loop(s: Shared, cancel: tokio_util::sync::CancellationToken) {
    loop {
        let pin = s.host.running_pin().await;
        let generation =
            s.db.get_setting(crate::backup_host::KNOWN_GENERATION)
                .await
                .ok()
                .flatten()
                .and_then(|g| g.parse().ok())
                .unwrap_or(0);
        let want = match (enabled(&s).await, pin, crate::host::lan_address()) {
            (true, Some(pin), Some(ip)) if ip.is_private() => Some((pin, ip)),
            _ => None,
        };
        match want {
            Some((pin, ip)) => {
                if let Err(e) = s.discovery.announce(
                    &s.config.device_name,
                    ip,
                    crate::host::PORT,
                    &pin,
                    generation,
                ) {
                    tracing::warn!(error = %e, "could not announce the group host");
                }
            }
            None => s.discovery.withdraw(),
        }
        tokio::select! {
            _ = cancel.cancelled() => break,
            _ = s.discovery_changed.notified() => {}
            _ = tokio::time::sleep(Duration::from_secs(20)) => {}
        }
    }
    s.discovery.withdraw();
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::joincode::{Host, JoinCode};

    #[test]
    fn names_are_cleaned_and_shortened() {
        assert_eq!(clean_name("  Ravi\u{202e}PC\n "), "RaviPC");
        assert_eq!(clean_name("\u{7}"), "Ncompute host");
        assert_eq!(clean_name(&"x".repeat(100)).chars().count(), MAX_NAME_CHARS);
    }

    #[test]
    fn generations_are_plain_numbers() {
        assert_eq!(parse_generation("0"), Some(0));
        assert_eq!(parse_generation("42"), Some(42));
        for bad in ["", "-1", "+1", "1e3", " 1", &"9".repeat(19)] {
            assert_eq!(parse_generation(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn pins_must_be_lowercase_hex_of_the_right_length() {
        assert!(valid_pin(&"ab".repeat(16)));
        assert!(!valid_pin(&"AB".repeat(16)));
        assert!(!valid_pin(&"ab".repeat(15)));
        assert!(!valid_pin(&"zz".repeat(16)));
    }

    #[test]
    fn relocation_needs_the_codes_own_pin() {
        let pin = *b"0123456789abcdef";
        let code = JoinCode {
            host: Host::V4(Ipv4Addr::new(192, 168, 1, 10)),
            port: 47700,
            pin: Some(pin),
            invite: "ABCD-EFGH-JKLM".into(),
        };
        let moved = Nearby {
            name: "host".into(),
            address: Ipv4Addr::new(192, 168, 1, 23),
            port: 47700,
            pin: hex::encode(pin),
            generation: 0,
        };
        let impostor = Nearby {
            pin: "ff".repeat(16),
            address: Ipv4Addr::new(192, 168, 1, 66),
            ..moved.clone()
        };
        assert_eq!(relocated(std::slice::from_ref(&impostor), &code), None);
        let found = relocated(&[impostor, moved], &code).unwrap();
        assert_eq!(found.host, Host::V4(Ipv4Addr::new(192, 168, 1, 23)));
        assert_eq!(found.pin, code.pin);
        assert_eq!(found.invite, code.invite);
        // Same address: nothing to relocate.
        let same = Nearby {
            name: "host".into(),
            address: Ipv4Addr::new(192, 168, 1, 10),
            port: 47700,
            pin: hex::encode(pin),
            generation: 0,
        };
        assert_eq!(relocated(&[same], &code), None);
    }
}
