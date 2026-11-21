//! Peer data-plane protocol, `ncompute.v1` (see `proto/ncompute/v1/peer.proto` and
//! `docs/architecture/02-protocols.md`).
//!
//! Framing: `varint(len) ‖ protobuf message`. Readers enforce [`MAX_FRAME`] *before*
//! allocating, so a hostile peer cannot force large buffers.

pub mod v1 {
    #![allow(clippy::all, missing_docs)]
    include!(concat!(env!("OUT_DIR"), "/ncompute.v1.rs"));
}

use prost::Message;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

/// Maximum size of one framed message (chunk bodies are streamed separately).
pub const MAX_FRAME: usize = 1 << 20;

/// ALPN protocol id for this wire version.
pub const ALPN: &[u8] = b"nc/1";

#[derive(Debug, thiserror::Error)]
pub enum FrameError {
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
    #[error("frame of {0} bytes exceeds limit {MAX_FRAME}")]
    TooLarge(usize),
    #[error("malformed length prefix")]
    BadLength,
    #[error("decode: {0}")]
    Decode(#[from] prost::DecodeError),
    #[error("stream closed")]
    Closed,
}

/// Write one length-delimited message.
pub async fn write_msg<W: AsyncWrite + Unpin, M: Message>(
    w: &mut W,
    m: &M,
) -> Result<(), FrameError> {
    let len = m.encoded_len();
    if len > MAX_FRAME {
        return Err(FrameError::TooLarge(len));
    }
    let mut buf = Vec::with_capacity(len + 5);
    m.encode_length_delimited(&mut buf)
        .map_err(|_| FrameError::BadLength)?;
    w.write_all(&buf).await?;
    Ok(())
}

/// Read one length-delimited message. Returns `Closed` on clean EOF before a frame.
pub async fn read_msg<R: AsyncRead + Unpin, M: Message + Default>(
    r: &mut R,
) -> Result<M, FrameError> {
    let mut len: u64 = 0;
    for i in 0..10 {
        let mut b = [0u8; 1];
        match r.read_exact(&mut b).await {
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof && i == 0 => {
                return Err(FrameError::Closed);
            }
            Err(e) => return Err(e.into()),
        }
        len |= u64::from(b[0] & 0x7f) << (7 * i);
        if b[0] & 0x80 == 0 {
            let len = usize::try_from(len).map_err(|_| FrameError::BadLength)?;
            if len > MAX_FRAME {
                return Err(FrameError::TooLarge(len));
            }
            let mut buf = vec![0u8; len];
            r.read_exact(&mut buf).await?;
            return Ok(M::decode(buf.as_slice())?);
        }
    }
    Err(FrameError::BadLength)
}

#[cfg(test)]
mod tests {
    use super::v1::*;
    use super::*;

    #[tokio::test]
    async fn roundtrip_and_limits() {
        let env = Envelope {
            request_id: 7,
            body: Some(envelope::Body::Ping(Ping {
                sent_unix_nanos: 42,
            })),
        };
        let mut buf = Vec::new();
        write_msg(&mut buf, &env).await.unwrap();
        let mut rd = buf.as_slice();
        let back: Envelope = read_msg(&mut rd).await.unwrap();
        assert_eq!(back, env);
        // Clean EOF.
        let mut empty: &[u8] = &[];
        assert!(matches!(
            read_msg::<_, Envelope>(&mut empty).await,
            Err(FrameError::Closed)
        ));
        // Oversized length prefix is rejected before allocation.
        let mut huge = Vec::new();
        prost::encoding::encode_varint((MAX_FRAME + 1) as u64, &mut huge);
        let mut rd = huge.as_slice();
        assert!(matches!(
            read_msg::<_, Envelope>(&mut rd).await,
            Err(FrameError::TooLarge(_))
        ));
    }
}
