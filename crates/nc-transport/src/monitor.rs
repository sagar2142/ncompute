//! Network performance monitor (`docs/architecture/05-network-transport.md` §4).
//!
//! Prefers passive signals: QUIC path statistics come with normal ACK traffic, heartbeat
//! datagram echoes give an application-level RTT, and throughput is measured from real
//! transfers. No bandwidth-heavy probing happens here.

use serde::Serialize;
use std::collections::VecDeque;
use std::time::{Duration, Instant};

const WINDOW: usize = 120;

#[derive(Debug)]
pub struct LinkMonitor {
    rtt: VecDeque<f32>,
    ewma_rtt: Option<f32>,
    jitter: f32,
    last_rtt: Option<f32>,
    last_sample: Option<Instant>,
    throughput_mbps: Option<f32>,
    transfers: u64,
    bytes_transferred: u64,
    pub(crate) reconnects: u32,
    pub(crate) connected_since: Option<Instant>,
    pub(crate) heartbeats_sent: u64,
    pub(crate) heartbeats_echoed: u64,
}

impl Default for LinkMonitor {
    fn default() -> Self {
        Self {
            rtt: VecDeque::with_capacity(WINDOW),
            ewma_rtt: None,
            jitter: 0.0,
            last_rtt: None,
            last_sample: None,
            throughput_mbps: None,
            transfers: 0,
            bytes_transferred: 0,
            reconnects: 0,
            connected_since: None,
            heartbeats_sent: 0,
            heartbeats_echoed: 0,
        }
    }
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct LinkStats {
    pub samples: usize,
    pub rtt_ms: Option<f32>,
    pub rtt_p50_ms: Option<f32>,
    pub rtt_p95_ms: Option<f32>,
    pub rtt_p99_ms: Option<f32>,
    pub jitter_ms: Option<f32>,
    /// QUIC's own smoothed RTT estimate for the path.
    pub quic_rtt_ms: Option<f32>,
    /// Lost / sent packets over the connection lifetime.
    pub loss: Option<f32>,
    pub heartbeat_loss: Option<f32>,
    pub throughput_mbps: Option<f32>,
    pub transfers: u64,
    pub bytes_transferred: u64,
    pub congestion_window: Option<u64>,
    pub reconnects: u32,
    pub connected_for_s: Option<f32>,
    pub last_sample_age_s: Option<f32>,
}

impl LinkMonitor {
    /// Record one application-level RTT sample.
    pub fn record_rtt(&mut self, rtt: Duration) {
        let ms = rtt.as_secs_f32() * 1000.0;
        if self.rtt.len() == WINDOW {
            self.rtt.pop_front();
        }
        self.rtt.push_back(ms);
        self.ewma_rtt = Some(self.ewma_rtt.map_or(ms, |e| 0.8 * e + 0.2 * ms));
        if let Some(prev) = self.last_rtt {
            // RFC 3550 interarrival jitter estimator.
            self.jitter += ((ms - prev).abs() - self.jitter) / 16.0;
        }
        self.last_rtt = Some(ms);
        self.last_sample = Some(Instant::now());
    }

    /// Record a completed transfer (bytes actually moved, wall time).
    pub fn record_transfer(&mut self, bytes: u64, elapsed: Duration) {
        self.transfers += 1;
        self.bytes_transferred += bytes;
        // Ignore tiny transfers: dominated by RTT, not bandwidth.
        if bytes >= 256 * 1024 && elapsed > Duration::from_millis(1) {
            let mbps = (bytes as f64 * 8.0 / elapsed.as_secs_f64() / 1e6) as f32;
            self.throughput_mbps =
                Some(self.throughput_mbps.map_or(mbps, |t| 0.8 * t + 0.2 * mbps));
        }
    }

    pub fn snapshot(&self, conn: Option<&quinn::Connection>) -> LinkStats {
        let mut sorted: Vec<f32> = self.rtt.iter().copied().collect();
        sorted.sort_by(f32::total_cmp);
        let q = |p: f32| -> Option<f32> {
            (!sorted.is_empty())
                .then(|| sorted[((p * sorted.len() as f32) as usize).min(sorted.len() - 1)])
        };
        let stats = conn.map(|c| c.stats());
        let loss = stats.as_ref().and_then(|s| {
            (s.path.sent_packets > 0)
                .then(|| s.path.lost_packets as f32 / s.path.sent_packets as f32)
        });
        LinkStats {
            samples: sorted.len(),
            rtt_ms: self.ewma_rtt,
            rtt_p50_ms: q(0.5),
            rtt_p95_ms: q(0.95),
            rtt_p99_ms: q(0.99),
            jitter_ms: self.last_rtt.map(|_| self.jitter),
            quic_rtt_ms: conn.map(|c| c.rtt().as_secs_f32() * 1000.0),
            loss,
            heartbeat_loss: (self.heartbeats_sent > 5).then(|| {
                1.0 - (self.heartbeats_echoed as f32 / self.heartbeats_sent as f32).min(1.0)
            }),
            throughput_mbps: self.throughput_mbps,
            transfers: self.transfers,
            bytes_transferred: self.bytes_transferred,
            congestion_window: stats.map(|s| s.path.cwnd),
            reconnects: self.reconnects,
            connected_for_s: self.connected_since.map(|t| t.elapsed().as_secs_f32()),
            last_sample_age_s: self.last_sample.map(|t| t.elapsed().as_secs_f32()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn percentiles_jitter_and_throughput() {
        let mut m = LinkMonitor::default();
        for ms in [10, 12, 10, 30, 10, 11, 10, 10, 10, 10] {
            m.record_rtt(Duration::from_millis(ms));
        }
        let s = m.snapshot(None);
        assert_eq!(s.samples, 10);
        assert_eq!(s.rtt_p50_ms, Some(10.0));
        assert_eq!(s.rtt_p99_ms, Some(30.0));
        assert!(s.jitter_ms.unwrap() > 0.0);
        m.record_transfer(10 * 1024 * 1024, Duration::from_secs(1));
        let t = m.snapshot(None).throughput_mbps.unwrap();
        assert!((t - 83.886).abs() < 0.01, "{t}");
        // Small transfers do not distort the bandwidth estimate.
        m.record_transfer(1000, Duration::from_millis(50));
        assert_eq!(m.snapshot(None).throughput_mbps, Some(t));
    }
}
