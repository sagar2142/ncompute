//! Peer key trust: the device's own defence against a compromised control plane (threat
//! model T5, residual risk "the control plane could pin a malicious fingerprint").
//!
//! The control plane tells each device which peers to pin and with which key. On its own
//! that makes the control plane a trusted third party for every connection. This module
//! anchors trust on the devices:
//!
//! - **Pinned on first use.** The first key seen for a peer's device ID is remembered. A
//!   device ID's key never changes legitimately (a reinstalled agent registers as a new
//!   device), so a different key offered later for the same ID is refused and raised as a
//!   critical alert, never pinned silently.
//! - **Verified out of band.** The owner compares safety codes (this device's and the
//!   peer's, shown on both screens) and marks the peer verified. A changed key can only be
//!   accepted the same way, by verifying the new code.
//! - **Strict mode** (`network.require_verified_peers`): only verified peers are pinned,
//!   which also protects the first contact.

use chrono::{DateTime, Utc};
use nc_core::DeviceId;
use nc_transport::PeerInfo;
use serde::Serialize;
use std::collections::{HashMap, HashSet};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KnownPeer {
    /// Hex SHA-256 SPKI fingerprint.
    pub fingerprint: String,
    pub name: String,
    pub first_seen: DateTime<Utc>,
    pub verified_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TrustStatus {
    /// The owner compared safety codes.
    Verified,
    /// Pinned on first contact, not compared.
    FirstUse,
    /// The control plane now offers a different key than the one pinned: not connected.
    KeyChanged,
    /// Strict mode: offered, never verified: not connected.
    Pending,
}

#[derive(Debug, Default)]
pub struct Trust {
    pub known: HashMap<DeviceId, KnownPeer>,
    /// What the control plane offered in its last heartbeat: (name, fingerprint).
    pub offered: HashMap<DeviceId, (String, String)>,
    /// Key changes already alerted, so each is raised once.
    alerted: HashSet<(DeviceId, String)>,
}

#[derive(Debug, Default, PartialEq)]
pub struct Decision {
    /// Peers to pin.
    pub allowed: Vec<PeerInfo>,
    /// Peers seen for the first time (to persist).
    pub first_seen: Vec<(DeviceId, KnownPeer)>,
    /// New key changes: (device, name, pinned fingerprint, offered fingerprint).
    pub key_changes: Vec<(DeviceId, String, String, String)>,
}

/// 128 bits of the fingerprint in 8 groups of 4 hex digits: what owners compare.
pub fn safety_code(fingerprint_hex: &str) -> String {
    fingerprint_hex
        .chars()
        .take(32)
        .collect::<Vec<_>>()
        .chunks(4)
        .map(|c| c.iter().collect::<String>())
        .collect::<Vec<_>>()
        .join(" ")
}

impl Trust {
    pub fn new(known: HashMap<DeviceId, KnownPeer>) -> Self {
        Self {
            known,
            ..Self::default()
        }
    }

    pub fn status(&self, id: DeviceId) -> TrustStatus {
        let offered = self.offered.get(&id).map(|(_, fp)| fp);
        match self.known.get(&id) {
            Some(k) if offered.is_some_and(|fp| *fp != k.fingerprint) => TrustStatus::KeyChanged,
            Some(k) if k.verified_at.is_some() => TrustStatus::Verified,
            Some(_) => TrustStatus::FirstUse,
            None => TrustStatus::Pending,
        }
    }

    /// Decide which offered peers to pin (`offered`: peer and display name).
    pub fn decide(
        &mut self,
        offered: &[(PeerInfo, String)],
        strict: bool,
        now: DateTime<Utc>,
    ) -> Decision {
        let mut d = Decision::default();
        self.offered = offered
            .iter()
            .map(|(p, name)| (p.device_id, (name.clone(), p.fingerprint.to_hex())))
            .collect();
        for (p, name) in offered {
            let fp = p.fingerprint.to_hex();
            match self.known.get(&p.device_id) {
                Some(k) if k.fingerprint != fp => {
                    if self.alerted.insert((p.device_id, fp.clone())) {
                        d.key_changes
                            .push((p.device_id, name.clone(), k.fingerprint.clone(), fp));
                    }
                }
                Some(k) if strict && k.verified_at.is_none() => {}
                Some(_) => d.allowed.push(p.clone()),
                None if strict => {}
                None => {
                    let k = KnownPeer {
                        fingerprint: fp,
                        name: name.clone(),
                        first_seen: now,
                        verified_at: None,
                    };
                    self.known.insert(p.device_id, k.clone());
                    d.first_seen.push((p.device_id, k));
                    d.allowed.push(p.clone());
                }
            }
        }
        d
    }

    /// The owner confirmed `fingerprint` for `id` out of band. It must be the key currently
    /// offered (or already pinned). Returns the record to persist.
    pub fn verify(
        &mut self,
        id: DeviceId,
        fingerprint: &str,
        now: DateTime<Utc>,
    ) -> Result<KnownPeer, String> {
        let fingerprint = fingerprint.trim().to_ascii_lowercase();
        let offered = self.offered.get(&id).cloned();
        let pinned = self.known.get(&id).cloned();
        let name = match (&offered, &pinned) {
            (Some((name, fp)), _) if *fp == fingerprint => name.clone(),
            (_, Some(k)) if k.fingerprint == fingerprint => k.name.clone(),
            (None, None) => return Err("unknown peer".into()),
            _ => {
                return Err(
                    "that is not the key this peer presents; compare the safety codes again".into(),
                );
            }
        };
        let k = KnownPeer {
            fingerprint: fingerprint.clone(),
            name,
            first_seen: pinned
                .filter(|p| p.fingerprint == fingerprint)
                .map_or(now, |p| p.first_seen),
            verified_at: Some(now),
        };
        self.known.insert(id, k.clone());
        self.alerted.retain(|(d, _)| *d != id);
        Ok(k)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nc_identity::Fingerprint;

    fn peer(id: DeviceId, fp: u8) -> (PeerInfo, String) {
        (
            PeerInfo {
                device_id: id,
                fingerprint: Fingerprint([fp; 32]),
                candidates: vec![],
            },
            "laptop".into(),
        )
    }

    #[test]
    fn first_key_is_pinned_and_a_changed_key_is_refused_once_alerted() {
        let mut t = Trust::default();
        let id = DeviceId::new();
        let now = Utc::now();
        let d = t.decide(&[peer(id, 1)], false, now);
        assert_eq!(d.allowed.len(), 1);
        assert_eq!(d.first_seen.len(), 1);
        assert_eq!(t.status(id), TrustStatus::FirstUse);
        // The control plane now claims another key for the same device.
        let d = t.decide(&[peer(id, 2)], false, now);
        assert!(d.allowed.is_empty(), "never pinned silently");
        assert_eq!(d.key_changes.len(), 1);
        assert_eq!(t.status(id), TrustStatus::KeyChanged);
        assert!(
            t.decide(&[peer(id, 2)], false, now).key_changes.is_empty(),
            "alerted once"
        );
        // The owner compares codes with the device and accepts the new key.
        assert!(t.verify(id, &Fingerprint([3; 32]).to_hex(), now).is_err());
        t.verify(id, &Fingerprint([2; 32]).to_hex(), now).unwrap();
        assert_eq!(t.status(id), TrustStatus::Verified);
        assert_eq!(t.decide(&[peer(id, 2)], false, now).allowed.len(), 1);
    }

    #[test]
    fn strict_mode_pins_only_verified_peers() {
        let mut t = Trust::default();
        let (a, b) = (DeviceId::new(), DeviceId::new());
        let now = Utc::now();
        let d = t.decide(&[peer(a, 1), peer(b, 2)], true, now);
        assert!(d.allowed.is_empty() && d.first_seen.is_empty());
        assert_eq!(t.status(a), TrustStatus::Pending);
        t.verify(a, &Fingerprint([1; 32]).to_hex(), now).unwrap();
        let d = t.decide(&[peer(a, 1), peer(b, 2)], true, now);
        assert_eq!(
            d.allowed.iter().map(|p| p.device_id).collect::<Vec<_>>(),
            vec![a]
        );
    }

    #[test]
    fn safety_code_groups_128_bits() {
        assert_eq!(
            safety_code(&"ab".repeat(32)),
            "abab abab abab abab abab abab abab abab"
        );
    }
}
