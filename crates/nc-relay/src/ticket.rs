//! Relay tickets: what lets a device use the relay, for one peer, for a limited time.
//!
//! `v1.<hex(json payload)>.<hex(mac)>`, MAC = BLAKE3 keyed hash with a key derived from the
//! secret the control plane and the relay share. The control plane issues one ticket per
//! (device pair, holder) to devices that share a room and allow relaying. Both holders of a
//! pair land in the same session (`session` depends only on the pair).

use nc_core::DeviceId;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ticket {
    /// Session id (hex of 16 bytes), derived from the device pair.
    pub session: String,
    pub a: DeviceId,
    pub b: DeviceId,
    /// The device this ticket was issued to (`a` or `b`).
    pub holder: DeviceId,
    /// Expiry, Unix seconds.
    pub exp: u64,
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum TicketError {
    #[error("malformed ticket")]
    Malformed,
    #[error("bad ticket signature")]
    BadSignature,
    #[error("ticket expired")]
    Expired,
}

fn key(secret: &[u8]) -> [u8; 32] {
    blake3::derive_key("ncompute relay ticket v1", secret)
}

/// Session id for a device pair (order-independent).
pub fn session_id(x: DeviceId, y: DeviceId) -> String {
    let (lo, hi) = if x < y { (x, y) } else { (y, x) };
    let mut h = blake3::Hasher::new();
    h.update(b"ncompute relay session v1");
    h.update(lo.0.as_bytes());
    h.update(hi.0.as_bytes());
    hex::encode(&h.finalize().as_bytes()[..16])
}

impl Ticket {
    pub fn new(holder: DeviceId, peer: DeviceId, exp: u64) -> Self {
        let (a, b) = if holder < peer {
            (holder, peer)
        } else {
            (peer, holder)
        };
        Self {
            session: session_id(a, b),
            a,
            b,
            holder,
            exp,
        }
    }

    pub fn sign(&self, secret: &[u8]) -> String {
        let payload = serde_json::to_vec(self).unwrap_or_default();
        let mac = blake3::keyed_hash(&key(secret), &payload);
        format!("v1.{}.{}", hex::encode(&payload), mac.to_hex())
    }

    pub fn verify(token: &str, secret: &[u8], now_unix: u64) -> Result<Self, TicketError> {
        let mut parts = token.split('.');
        let (Some("v1"), Some(p), Some(m), None) =
            (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            return Err(TicketError::Malformed);
        };
        let payload = hex::decode(p).map_err(|_| TicketError::Malformed)?;
        let mac = hex::decode(m).map_err(|_| TicketError::Malformed)?;
        let mac: [u8; 32] = mac.try_into().map_err(|_| TicketError::Malformed)?;
        // Constant-time comparison (blake3::Hash implements it).
        if blake3::keyed_hash(&key(secret), &payload) != blake3::Hash::from(mac) {
            return Err(TicketError::BadSignature);
        }
        let t: Ticket = serde_json::from_slice(&payload).map_err(|_| TicketError::Malformed)?;
        if t.session != session_id(t.a, t.b) || (t.holder != t.a && t.holder != t.b) {
            return Err(TicketError::Malformed);
        }
        if t.exp <= now_unix {
            return Err(TicketError::Expired);
        }
        Ok(t)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sign_verify_and_tamper() {
        let (x, y) = (DeviceId::new(), DeviceId::new());
        let t = Ticket::new(x, y, 2_000);
        let s = t.sign(b"secret");
        assert_eq!(Ticket::verify(&s, b"secret", 1_000), Ok(t.clone()));
        assert_eq!(
            Ticket::verify(&s, b"other", 1_000),
            Err(TicketError::BadSignature)
        );
        assert_eq!(
            Ticket::verify(&s, b"secret", 2_000),
            Err(TicketError::Expired)
        );
        // Both holders of a pair share the session.
        assert_eq!(Ticket::new(y, x, 2_000).session, t.session);
        // Changing the holder invalidates the signature.
        let mut forged = t.clone();
        forged.holder = y;
        let p = hex::encode(serde_json::to_vec(&forged).unwrap());
        let mac = s.rsplit('.').next().unwrap();
        assert_eq!(
            Ticket::verify(&format!("v1.{p}.{mac}"), b"secret", 1_000),
            Err(TicketError::BadSignature)
        );
        assert_eq!(
            Ticket::verify("v2.x.y", b"secret", 0),
            Err(TicketError::Malformed)
        );
    }
}
