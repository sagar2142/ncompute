//! STUN Binding (RFC 5389), the subset needed for address discovery: no authentication,
//! no other methods. Responses carry XOR-MAPPED-ADDRESS; MAPPED-ADDRESS is accepted too.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

pub const MAGIC_COOKIE: u32 = 0x2112_A442;
const BINDING_REQUEST: u16 = 0x0001;
const BINDING_SUCCESS: u16 = 0x0101;
const ATTR_MAPPED_ADDRESS: u16 = 0x0001;
const ATTR_XOR_MAPPED_ADDRESS: u16 = 0x0020;
const HEADER: usize = 20;

pub type TransactionId = [u8; 12];

fn header(kind: u16, len: u16, txid: &TransactionId) -> Vec<u8> {
    let mut b = Vec::with_capacity(HEADER + usize::from(len));
    b.extend_from_slice(&kind.to_be_bytes());
    b.extend_from_slice(&len.to_be_bytes());
    b.extend_from_slice(&MAGIC_COOKIE.to_be_bytes());
    b.extend_from_slice(txid);
    b
}

fn parse_header(b: &[u8]) -> Option<(u16, usize, TransactionId)> {
    if b.len() < HEADER || b[0] & 0xC0 != 0 {
        return None;
    }
    let kind = u16::from_be_bytes([b[0], b[1]]);
    let len = usize::from(u16::from_be_bytes([b[2], b[3]]));
    if u32::from_be_bytes([b[4], b[5], b[6], b[7]]) != MAGIC_COOKIE || b.len() < HEADER + len {
        return None;
    }
    let mut txid = [0u8; 12];
    txid.copy_from_slice(&b[8..20]);
    Some((kind, len, txid))
}

pub fn binding_request(txid: &TransactionId) -> Vec<u8> {
    header(BINDING_REQUEST, 0, txid)
}

/// The transaction id of a Binding request, if `b` is one.
pub fn parse_binding_request(b: &[u8]) -> Option<TransactionId> {
    match parse_header(b)? {
        (BINDING_REQUEST, _, txid) => Some(txid),
        _ => None,
    }
}

/// Binding success response with XOR-MAPPED-ADDRESS = `mapped`.
pub fn binding_response(txid: &TransactionId, mapped: SocketAddr) -> Vec<u8> {
    let cookie = MAGIC_COOKIE.to_be_bytes();
    let xport = mapped.port() ^ (MAGIC_COOKIE >> 16) as u16;
    let (family, xaddr): (u8, Vec<u8>) = match mapped.ip() {
        IpAddr::V4(v4) => (
            1,
            v4.octets()
                .iter()
                .zip(cookie.iter())
                .map(|(a, c)| a ^ c)
                .collect(),
        ),
        IpAddr::V6(v6) => {
            let mut key = [0u8; 16];
            key[..4].copy_from_slice(&cookie);
            key[4..].copy_from_slice(txid);
            (
                2,
                v6.octets()
                    .iter()
                    .zip(key.iter())
                    .map(|(a, k)| a ^ k)
                    .collect(),
            )
        }
    };
    let value_len = 4 + xaddr.len();
    let mut b = header(BINDING_SUCCESS, (4 + value_len) as u16, txid);
    b.extend_from_slice(&ATTR_XOR_MAPPED_ADDRESS.to_be_bytes());
    b.extend_from_slice(&(value_len as u16).to_be_bytes());
    b.extend_from_slice(&[0, family]);
    b.extend_from_slice(&xport.to_be_bytes());
    b.extend_from_slice(&xaddr);
    b
}

/// `(transaction id, mapped address)` from a Binding success response.
pub fn parse_binding_response(b: &[u8]) -> Option<(TransactionId, SocketAddr)> {
    let (kind, len, txid) = parse_header(b)?;
    if kind != BINDING_SUCCESS {
        return None;
    }
    let mut attrs = &b[HEADER..HEADER + len];
    let mut plain = None;
    while attrs.len() >= 4 {
        let t = u16::from_be_bytes([attrs[0], attrs[1]]);
        let l = usize::from(u16::from_be_bytes([attrs[2], attrs[3]]));
        let padded = (l + 3) & !3;
        if attrs.len() < 4 + l {
            return None;
        }
        let v = &attrs[4..4 + l];
        match t {
            ATTR_XOR_MAPPED_ADDRESS => return decode_addr(v, Some(&txid)).map(|a| (txid, a)),
            ATTR_MAPPED_ADDRESS => plain = decode_addr(v, None),
            _ => {}
        }
        attrs = &attrs[(4 + padded).min(attrs.len())..];
    }
    plain.map(|a| (txid, a))
}

fn decode_addr(v: &[u8], xor: Option<&TransactionId>) -> Option<SocketAddr> {
    if v.len() < 8 {
        return None;
    }
    let cookie = MAGIC_COOKIE.to_be_bytes();
    let mut port = u16::from_be_bytes([v[2], v[3]]);
    if xor.is_some() {
        port ^= (MAGIC_COOKIE >> 16) as u16;
    }
    match v[1] {
        1 => {
            let mut o = [v[4], v[5], v[6], v[7]];
            if xor.is_some() {
                for (x, c) in o.iter_mut().zip(cookie.iter()) {
                    *x ^= c;
                }
            }
            Some(SocketAddr::new(IpAddr::V4(Ipv4Addr::from(o)), port))
        }
        2 if v.len() >= 20 => {
            let mut o = [0u8; 16];
            o.copy_from_slice(&v[4..20]);
            if let Some(txid) = xor {
                let mut key = [0u8; 16];
                key[..4].copy_from_slice(&cookie);
                key[4..].copy_from_slice(txid);
                for (x, k) in o.iter_mut().zip(key.iter()) {
                    *x ^= k;
                }
            }
            Some(SocketAddr::new(IpAddr::V6(Ipv6Addr::from(o)), port))
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_v4_and_v6() {
        let txid = [7u8; 12];
        assert_eq!(parse_binding_request(&binding_request(&txid)), Some(txid));
        for addr in ["203.0.113.9:40123", "[2001:db8::42]:3478"] {
            let a: SocketAddr = addr.parse().unwrap();
            assert_eq!(
                parse_binding_response(&binding_response(&txid, a)),
                Some((txid, a))
            );
        }
    }

    #[test]
    fn rfc5769_sample_ipv4_response() {
        // RFC 5769 §2.2 (attributes other than XOR-MAPPED-ADDRESS removed, length adjusted).
        let txid = [
            0xb7, 0xe7, 0xa7, 0x01, 0xbc, 0x34, 0xd6, 0x86, 0xfa, 0x87, 0xdf, 0xae,
        ];
        let mut b = vec![0x01, 0x01, 0x00, 0x0c, 0x21, 0x12, 0xa4, 0x42];
        b.extend_from_slice(&txid);
        b.extend_from_slice(&[
            0x00, 0x20, 0x00, 0x08, 0x00, 0x01, 0xa1, 0x47, 0xe1, 0x12, 0xa6, 0x43,
        ]);
        let (_, a) = parse_binding_response(&b).unwrap();
        assert_eq!(a, "192.0.2.1:32853".parse().unwrap());
    }

    #[test]
    fn rejects_garbage() {
        assert_eq!(parse_binding_response(&[0u8; 8]), None);
        let mut quic_like = binding_request(&[1; 12]);
        quic_like[0] = 0xC0;
        assert_eq!(parse_binding_request(&quic_like), None);
    }
}
