//! Join codes (ADR-0018): everything a new device needs to join a room, in one string that
//! can be pasted into a chat:
//!
//! - where the control plane is (an IPv4 address and port on a home network, or a DNS name
//!   for a public deployment),
//! - for an address without a public certificate: the first 16 bytes of the SHA-256 of the
//!   control plane's TLS key, so the device talks to exactly that control plane even on an
//!   untrusted network (no certificate authority involved),
//! - the room's invite code.
//!
//! Layout (version 1), then Crockford base32 in groups of five:
//!
//! ```text
//! kind=1 (IPv4 + pin): [1][ip:4][port:2][pin:16][invite:8][check:2]
//! kind=2 (DNS name)  : [2][len:1][name:len][port:2][invite:8][check:2]
//! ```
//!
//! `invite` packs the 12-character invite (32-letter alphabet, 60 bits); `check` is the
//! first two bytes of BLAKE3 over everything before it, so a mistyped code is reported as
//! such instead of failing later.

use std::net::Ipv4Addr;

const INVITE_ALPHABET: &[u8; 32] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789";
const B32: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Host {
    V4(Ipv4Addr),
    Name(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JoinCode {
    pub host: Host,
    pub port: u16,
    /// Prefix of the control plane's SPKI fingerprint (always set for an IPv4 host).
    pub pin: Option<[u8; 16]>,
    /// `ABCD-EFGH-JKLM`
    pub invite: String,
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum JoinCodeError {
    #[error("this does not look like a join code")]
    Malformed,
    #[error("the join code has a typo (check it and try again)")]
    Checksum,
    #[error("the join code is from a newer version of Ncompute")]
    Version,
}

impl JoinCode {
    /// `https://host:port` of the control plane.
    pub fn url(&self) -> String {
        match &self.host {
            Host::V4(ip) => format!("https://{ip}:{}", self.port),
            Host::Name(n) if self.port == 443 => format!("https://{n}"),
            Host::Name(n) => format!("https://{n}:{}", self.port),
        }
    }

    pub fn encode(&self) -> Result<String, JoinCodeError> {
        let mut b = Vec::with_capacity(40);
        match (&self.host, &self.pin) {
            (Host::V4(ip), Some(pin)) => {
                b.push(1);
                b.extend_from_slice(&ip.octets());
                b.extend_from_slice(&self.port.to_be_bytes());
                b.extend_from_slice(pin);
            }
            (Host::Name(n), None) if !n.is_empty() && n.len() < 200 && n.is_ascii() => {
                b.push(2);
                b.push(n.len() as u8);
                b.extend_from_slice(n.as_bytes());
                b.extend_from_slice(&self.port.to_be_bytes());
            }
            _ => return Err(JoinCodeError::Malformed),
        }
        b.extend_from_slice(&pack_invite(&self.invite)?);
        let check = blake3::hash(&b);
        b.extend_from_slice(&check.as_bytes()[..2]);
        let s = b32_encode(&b);
        Ok(s.as_bytes()
            .chunks(5)
            .map(|c| std::str::from_utf8(c).unwrap_or_default())
            .collect::<Vec<_>>()
            .join("-"))
    }

    pub fn decode(text: &str) -> Result<Self, JoinCodeError> {
        let b = b32_decode(text).ok_or(JoinCodeError::Malformed)?;
        if b.len() < 3 {
            return Err(JoinCodeError::Malformed);
        }
        let (body, check) = b.split_at(b.len() - 2);
        let (kind, rest) = (body[0], &body[1..]);
        let need = match kind {
            1 => 4 + 2 + 16 + 8,
            2 => {
                let n = *rest.first().ok_or(JoinCodeError::Malformed)? as usize;
                1 + n + 2 + 8
            }
            0 | 3..=15 => return Err(JoinCodeError::Version),
            _ => return Err(JoinCodeError::Malformed),
        };
        if rest.len() != need {
            return Err(JoinCodeError::Malformed);
        }
        if &blake3::hash(body).as_bytes()[..2] != check {
            return Err(JoinCodeError::Checksum);
        }
        let port_at = |i: usize| u16::from_be_bytes([rest[i], rest[i + 1]]);
        let code = match kind {
            1 => {
                let ip = Ipv4Addr::new(rest[0], rest[1], rest[2], rest[3]);
                let mut pin = [0u8; 16];
                pin.copy_from_slice(&rest[6..22]);
                JoinCode {
                    host: Host::V4(ip),
                    port: port_at(4),
                    pin: Some(pin),
                    invite: unpack_invite(&rest[22..30])?,
                }
            }
            _ => {
                let n = rest[0] as usize;
                let name = std::str::from_utf8(&rest[1..1 + n])
                    .map_err(|_| JoinCodeError::Malformed)?
                    .to_string();
                if name.is_empty()
                    || !name
                        .bytes()
                        .all(|c| c.is_ascii_alphanumeric() || c == b'.' || c == b'-')
                {
                    return Err(JoinCodeError::Malformed);
                }
                JoinCode {
                    host: Host::Name(name),
                    port: port_at(1 + n),
                    pin: None,
                    invite: unpack_invite(&rest[1 + n + 2..1 + n + 10])?,
                }
            }
        };
        if code.port == 0 {
            return Err(JoinCodeError::Malformed);
        }
        Ok(code)
    }
}

fn pack_invite(invite: &str) -> Result<[u8; 8], JoinCodeError> {
    let chars: Vec<u8> = invite
        .bytes()
        .filter(|c| *c != b'-')
        .map(|c| c.to_ascii_uppercase())
        .collect();
    if chars.len() != 12 {
        return Err(JoinCodeError::Malformed);
    }
    let mut v: u64 = 0;
    for c in chars {
        let i = INVITE_ALPHABET
            .iter()
            .position(|a| *a == c)
            .ok_or(JoinCodeError::Malformed)?;
        v = (v << 5) | i as u64;
    }
    Ok(v.to_be_bytes())
}

fn unpack_invite(b: &[u8]) -> Result<String, JoinCodeError> {
    let v = u64::from_be_bytes(b.try_into().map_err(|_| JoinCodeError::Malformed)?);
    if v >> 60 != 0 {
        return Err(JoinCodeError::Malformed);
    }
    let mut out = String::with_capacity(14);
    for i in 0..12 {
        if i == 4 || i == 8 {
            out.push('-');
        }
        let idx = (v >> (5 * (11 - i))) & 31;
        out.push(INVITE_ALPHABET[idx as usize] as char);
    }
    Ok(out)
}

fn b32_encode(b: &[u8]) -> String {
    let mut out = String::new();
    let (mut acc, mut bits) = (0u32, 0u32);
    for byte in b {
        acc = (acc << 8) | u32::from(*byte);
        bits += 8;
        while bits >= 5 {
            bits -= 5;
            out.push(B32[((acc >> bits) & 31) as usize] as char);
        }
    }
    if bits > 0 {
        out.push(B32[((acc << (5 - bits)) & 31) as usize] as char);
    }
    out
}

/// Case-insensitive; ignores dashes and spaces; reads I/L as 1 and O as 0 (Crockford).
fn b32_decode(s: &str) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let (mut acc, mut bits) = (0u32, 0u32);
    for c in s.trim().bytes() {
        let c = match c.to_ascii_uppercase() {
            b'-' | b' ' | b'\t' | b'\n' | b'\r' => continue,
            b'I' | b'L' => b'1',
            b'O' => b'0',
            x => x,
        };
        let v = B32.iter().position(|a| *a == c)? as u32;
        acc = ((acc << 5) | v) & 0xffff;
        bits += 5;
        if bits >= 8 {
            bits -= 8;
            out.push(((acc >> bits) & 0xff) as u8);
        }
    }
    // Exactly one spelling per code: the unused low bits of the last character must be 0.
    if bits >= 5 || acc & ((1 << bits) - 1) != 0 {
        return None;
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lan() -> JoinCode {
        JoinCode {
            host: Host::V4(Ipv4Addr::new(192, 168, 1, 14)),
            port: 47700,
            pin: Some(*b"0123456789abcdef"),
            invite: "S8T3-SS5B-LT4L".into(),
        }
    }

    #[test]
    fn round_trips_and_is_short_enough_to_paste() {
        let c = lan();
        let s = c.encode().unwrap();
        assert!(s.len() < 70, "{s}");
        assert_eq!(JoinCode::decode(&s).unwrap(), c);
        assert_eq!(c.url(), "https://192.168.1.14:47700");
        // Tolerant of case, spaces and Crockford look-alikes.
        let sloppy = s.to_lowercase().replace('-', " ");
        assert_eq!(JoinCode::decode(&sloppy).unwrap(), c);

        let public = JoinCode {
            host: Host::Name("compute.example.org".into()),
            port: 443,
            pin: None,
            invite: "ABCD-EFGH-JKLM".into(),
        };
        let s = public.encode().unwrap();
        assert_eq!(JoinCode::decode(&s).unwrap(), public);
        assert_eq!(public.url(), "https://compute.example.org");
    }

    #[test]
    fn typos_are_caught() {
        let s = lan().encode().unwrap();
        let mut chars: Vec<char> = s.chars().collect();
        let i = 7;
        chars[i] = if chars[i] == 'Z' { 'Y' } else { 'Z' };
        let typo: String = chars.into_iter().collect();
        assert!(JoinCode::decode(&typo).is_err());
        assert_eq!(JoinCode::decode("hello"), Err(JoinCodeError::Malformed));
        // The last character's unused bits are checked too (one spelling per code).
        let last = s.chars().last().unwrap();
        let idx = B32.iter().position(|c| *c as char == last).unwrap();
        let flipped = format!("{}{}", &s[..s.len() - 1], B32[idx ^ 1] as char);
        assert!(JoinCode::decode(&flipped).is_err(), "{flipped}");
        assert!(JoinCode::decode(&s[..s.len() - 6]).is_err());
    }

    #[test]
    fn an_address_without_a_public_certificate_needs_a_pin() {
        let mut c = lan();
        c.pin = None;
        assert!(c.encode().is_err());
    }
}
