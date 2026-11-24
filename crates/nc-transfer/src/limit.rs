//! Owner upload cap (`SharingPolicy.network.max_upload_mbps`).
//!
//! One limiter is shared by everything a holder serves: chunk batches for any number of
//! receivers and bandwidth probes. Probes go through it too, so a measured link reports what
//! this holder will actually deliver and placement does not over-promise.
//!
//! The algorithm is GCRA with reservation: each send reserves `bytes / rate` of wire time
//! after the last reservation and sleeps until its slot, minus a small burst allowance. That
//! is FIFO-fair across concurrent streams, needs no background task, and a rate change takes
//! effect for the next piece.

use parking_lot::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

/// Largest piece written between two limiter checks.
pub const PIECE: usize = 64 * 1024;

#[derive(Debug, Default)]
pub struct UploadLimiter {
    /// Bytes per second; 0 = unlimited.
    rate: AtomicU64,
    /// Theoretical arrival time of the next byte.
    tat: Mutex<Option<Instant>>,
}

impl UploadLimiter {
    /// Up to this much wire time may be sent at once after an idle period.
    pub const BURST: Duration = Duration::from_millis(100);

    pub fn unlimited() -> Self {
        Self::default()
    }

    /// `None` = no cap. Megabits per second (10^6 bits).
    pub fn set_mbps(&self, mbps: Option<u32>) {
        let bps = mbps.map_or(0, |m| u64::from(m) * 1_000_000 / 8);
        self.rate.store(bps, Ordering::Relaxed);
    }

    /// The cap in bytes per second, if any.
    pub fn bytes_per_sec(&self) -> Option<u64> {
        match self.rate.load(Ordering::Relaxed) {
            0 => None,
            r => Some(r),
        }
    }

    /// Wait until `n` bytes may be sent.
    pub async fn acquire(&self, n: usize) {
        let Some(rate) = self.bytes_per_sec() else {
            return;
        };
        let cost = Duration::from_secs_f64(n as f64 / rate as f64);
        let wait = {
            let mut tat = self.tat.lock();
            let now = Instant::now();
            let start = match *tat {
                Some(t) if t > now => t,
                _ => now,
            };
            *tat = Some(start + cost);
            start
                .checked_sub(Self::BURST)
                .map_or(Duration::ZERO, |send_at| {
                    send_at.saturating_duration_since(now)
                })
        };
        if !wait.is_zero() {
            tokio::time::sleep(wait).await;
        }
    }

    /// Write `buf` to `send` in [`PIECE`]-sized pieces, each admitted by the limiter.
    pub async fn write_all(
        &self,
        send: &mut quinn::SendStream,
        buf: &[u8],
    ) -> Result<(), quinn::WriteError> {
        for piece in buf.chunks(PIECE) {
            self.acquire(piece.len()).await;
            send.write_all(piece).await?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn unlimited_never_waits() {
        let l = UploadLimiter::unlimited();
        let t = Instant::now();
        for _ in 0..1000 {
            l.acquire(PIECE).await;
        }
        assert!(t.elapsed() < Duration::from_millis(50));
    }

    #[tokio::test]
    async fn rate_is_enforced_across_concurrent_senders() {
        let l = std::sync::Arc::new(UploadLimiter::unlimited());
        l.set_mbps(Some(8)); // 1 MB/s
        let t = Instant::now();
        // 4 senders × 8 pieces × 16 KiB = 512 KiB → ~0.5 s at 1 MB/s (minus the burst).
        let tasks: Vec<_> = (0..4)
            .map(|_| {
                let l = l.clone();
                tokio::spawn(async move {
                    for _ in 0..8 {
                        l.acquire(16 * 1024).await;
                    }
                })
            })
            .collect();
        for t in tasks {
            t.await.unwrap();
        }
        let e = t.elapsed().as_secs_f64();
        let expected = 512.0 * 1024.0 / 1_000_000.0 - UploadLimiter::BURST.as_secs_f64();
        assert!(e >= expected * 0.9, "{e:.3} s < {expected:.3} s");
        assert!(e < expected + 0.4, "{e:.3} s far above {expected:.3} s");
    }

    #[tokio::test]
    async fn cap_can_be_lifted() {
        let l = UploadLimiter::unlimited();
        l.set_mbps(Some(1));
        assert_eq!(l.bytes_per_sec(), Some(125_000));
        l.set_mbps(None);
        assert_eq!(l.bytes_per_sec(), None);
        let t = Instant::now();
        l.acquire(10 * 1024 * 1024).await;
        assert!(t.elapsed() < Duration::from_millis(50));
    }
}
