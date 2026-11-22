//! One UDP port, two protocols: QUIC and a side channel (STUN, relay control, hole punching).
//!
//! The fabric's endpoint is built with `grease_quic_bit(false)`, so every QUIC packet we send
//! or accept has the fixed bit (0x40) set. A datagram whose two top bits are both zero is
//! therefore never QUIC (RFC 7983 §7): STUN messages start with 0x00/0x01, Ncompute relay
//! control with 0x3A and punch packets with 0x3B. Such datagrams are diverted to a side
//! channel; everything else goes to Quinn untouched.
//!
//! Sending raw datagrams from the **same** socket is what makes the side channel useful: a
//! STUN answer then reports the address NATs map *this* socket to, a relay learns where to
//! forward, and punch packets open NAT mappings for the QUIC flow that follows.
//!
//! Invariant: side-channel traffic from a server (STUN, relay control) comes from a port that
//! never carries QUIC, so a GRO-coalesced receive buffer never mixes both kinds. Coalesced
//! buffers are classified by their first datagram.

use quinn::udp::{RecvMeta, Transmit};
use quinn::{AsyncUdpSocket, UdpPoller};
use std::fmt;
use std::io::{self, IoSliceMut};
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use tokio::sync::mpsc;

/// First byte of Ncompute relay control messages.
pub const RELAY_MAGIC: u8 = 0x3A;
/// First byte of hole-punch datagrams (ignored by receivers).
pub const PUNCH_MAGIC: u8 = 0x3B;

/// `true` if the datagram is not QUIC (both top bits zero).
pub fn is_side_channel(first_byte: u8) -> bool {
    first_byte & 0xC0 == 0
}

/// A datagram diverted from the QUIC socket.
#[derive(Debug, Clone)]
pub struct SideDatagram {
    pub from: SocketAddr,
    pub data: Vec<u8>,
}

pub(crate) struct DemuxSocket {
    inner: Arc<dyn AsyncUdpSocket>,
    side: mpsc::Sender<SideDatagram>,
}

impl fmt::Debug for DemuxSocket {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DemuxSocket").finish_non_exhaustive()
    }
}

impl DemuxSocket {
    pub(crate) fn new(inner: Arc<dyn AsyncUdpSocket>) -> (Arc<Self>, mpsc::Receiver<SideDatagram>) {
        // Bounded: a flood of side-channel datagrams is dropped, never buffered without limit.
        let (tx, rx) = mpsc::channel(1024);
        (Arc::new(Self { inner, side: tx }), rx)
    }

    /// Send one raw datagram from the QUIC socket. Best effort (UDP): `WouldBlock` is
    /// reported as an error; callers retry on their own schedule.
    pub(crate) fn send_raw(&self, to: SocketAddr, data: &[u8]) -> io::Result<()> {
        if data.is_empty() || !is_side_channel(data[0]) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "raw datagrams must not look like QUIC",
            ));
        }
        self.inner.try_send(&Transmit {
            destination: to,
            ecn: None,
            contents: data,
            segment_size: None,
            src_ip: None,
        })
    }

    fn divert(&self, from: SocketAddr, buf: &[u8], stride: usize) {
        let stride = stride.max(1);
        for seg in buf.chunks(stride) {
            // try_send: never block the receive path; drop if the consumer is behind.
            let _ = self.side.try_send(SideDatagram {
                from,
                data: seg.to_vec(),
            });
        }
    }
}

impl AsyncUdpSocket for DemuxSocket {
    fn create_io_poller(self: Arc<Self>) -> Pin<Box<dyn UdpPoller>> {
        self.inner.clone().create_io_poller()
    }

    fn try_send(&self, transmit: &Transmit) -> io::Result<()> {
        self.inner.try_send(transmit)
    }

    fn poll_recv(
        &self,
        cx: &mut Context,
        bufs: &mut [IoSliceMut<'_>],
        meta: &mut [RecvMeta],
    ) -> Poll<io::Result<usize>> {
        loop {
            let n = match self.inner.poll_recv(cx, bufs, meta) {
                Poll::Ready(Ok(n)) => n,
                other => return other,
            };
            // Compact: keep QUIC entries in order, divert the rest.
            let mut kept = 0;
            for i in 0..n {
                let m = meta[i];
                let first = bufs[i].first().copied().unwrap_or(0);
                if m.len > 0 && is_side_channel(first) {
                    self.divert(m.addr, &bufs[i][..m.len], m.stride);
                    continue;
                }
                if kept != i {
                    let (dst, src) = bufs.split_at_mut(i);
                    dst[kept][..m.len].copy_from_slice(&src[0][..m.len]);
                    meta[kept] = m;
                }
                kept += 1;
            }
            if kept > 0 {
                return Poll::Ready(Ok(kept));
            }
            // Everything was side-channel traffic: poll again (registers the waker if empty).
        }
    }

    fn local_addr(&self) -> io::Result<SocketAddr> {
        self.inner.local_addr()
    }

    fn max_transmit_segments(&self) -> usize {
        self.inner.max_transmit_segments()
    }

    fn max_receive_segments(&self) -> usize {
        self.inner.max_receive_segments()
    }

    fn may_fragment(&self) -> bool {
        self.inner.may_fragment()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classification() {
        // QUIC long header (0x80 + fixed bit), short header (0x40 fixed bit).
        assert!(!is_side_channel(0xC3));
        assert!(!is_side_channel(0x41));
        // STUN binding request/response, relay control, punch.
        assert!(is_side_channel(0x00));
        assert!(is_side_channel(0x01));
        assert!(is_side_channel(RELAY_MAGIC));
        assert!(is_side_channel(PUNCH_MAGIC));
    }
}
