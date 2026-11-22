//! Relay control messages. Binary, first byte 0x3A (never QUIC, never STUN):
//!
//! `0x3A 'N' 'C' 'R' | op u8 | request_id u64 BE | payload`
//!
//! | op | message | payload | direction |
//! |---|---|---|---|
//! | 1 | ALLOCATE | ticket (UTF-8) | device → relay main port |
//! | 2 | ALLOCATED | session port u16 BE | relay → device |
//! | 3 | ERROR | reason (UTF-8) | relay → device |
//! | 4 | BIND | ticket (UTF-8) | device → relay session port (from its QUIC socket) |
//! | 5 | BOUND | — | relay session port → device |

pub const MAGIC: [u8; 4] = [0x3A, b'N', b'C', b'R'];
const HEADER: usize = 13;
/// Tickets are short; anything larger is not a ticket.
pub const MAX_TICKET: usize = 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Msg {
    Allocate { ticket: String },
    Allocated { port: u16 },
    Error { reason: String },
    Bind { ticket: String },
    Bound,
}

pub fn encode(request_id: u64, m: &Msg) -> Vec<u8> {
    let (op, payload): (u8, Vec<u8>) = match m {
        Msg::Allocate { ticket } => (1, ticket.as_bytes().to_vec()),
        Msg::Allocated { port } => (2, port.to_be_bytes().to_vec()),
        Msg::Error { reason } => (3, reason.as_bytes().iter().copied().take(512).collect()),
        Msg::Bind { ticket } => (4, ticket.as_bytes().to_vec()),
        Msg::Bound => (5, Vec::new()),
    };
    let mut b = Vec::with_capacity(HEADER + payload.len());
    b.extend_from_slice(&MAGIC);
    b.push(op);
    b.extend_from_slice(&request_id.to_be_bytes());
    b.extend_from_slice(&payload);
    b
}

pub fn decode(b: &[u8]) -> Option<(u64, Msg)> {
    if b.len() < HEADER || b[..4] != MAGIC {
        return None;
    }
    let id = u64::from_be_bytes(b[5..13].try_into().ok()?);
    let p = &b[HEADER..];
    let text = |p: &[u8]| -> Option<String> {
        (p.len() <= MAX_TICKET).then(|| String::from_utf8(p.to_vec()).ok())?
    };
    let m = match b[4] {
        1 => Msg::Allocate { ticket: text(p)? },
        2 if p.len() == 2 => Msg::Allocated {
            port: u16::from_be_bytes([p[0], p[1]]),
        },
        3 => Msg::Error {
            reason: String::from_utf8_lossy(p).into_owned(),
        },
        4 => Msg::Bind { ticket: text(p)? },
        5 => Msg::Bound,
        _ => return None,
    };
    Some((id, m))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip() {
        for m in [
            Msg::Allocate {
                ticket: "v1.ab.cd".into(),
            },
            Msg::Allocated { port: 50123 },
            Msg::Error {
                reason: "expired".into(),
            },
            Msg::Bind {
                ticket: "v1.ab.cd".into(),
            },
            Msg::Bound,
        ] {
            let b = encode(42, &m);
            assert_eq!(b[0] & 0xC0, 0, "never looks like QUIC");
            assert_eq!(decode(&b), Some((42, m)));
        }
        assert_eq!(decode(b"NCR"), None);
        let mut long = encode(
            1,
            &Msg::Bind {
                ticket: "x".repeat(MAX_TICKET + 1),
            },
        );
        assert_eq!(decode(&long), None);
        long[0] = 0;
        assert_eq!(decode(&long), None);
    }
}
