//! Network link estimates consumed by the scheduler.

use serde::{Deserialize, Serialize};

/// Measured quality of a directed link between two devices.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct LinkEstimate {
    pub rtt_ms: f32,
    pub rtt_p95_ms: f32,
    pub jitter_ms: f32,
    /// Fraction of packets lost (0..=1).
    pub loss: f32,
    /// Observed goodput; `None` if no transfer or probe has been measured yet.
    pub throughput_mbps: Option<f32>,
    pub relayed: bool,
    /// Seconds since the newest sample contributing to this estimate.
    pub age_s: f32,
}

impl LinkEstimate {
    /// Loopback / same-device link.
    pub const LOCAL: LinkEstimate = LinkEstimate {
        rtt_ms: 0.0,
        rtt_p95_ms: 0.0,
        jitter_ms: 0.0,
        loss: 0.0,
        throughput_mbps: None,
        relayed: false,
        age_s: 0.0,
    };

    /// Seconds to move `bytes` over this link, including `round_trips` RTTs of protocol
    /// overhead. Unknown throughput uses `fallback_mbps` (callers pass a conservative value).
    pub fn transfer_seconds(&self, bytes: u64, round_trips: u32, fallback_mbps: f32) -> f64 {
        let mbps = f64::from(self.throughput_mbps.unwrap_or(fallback_mbps).max(0.1));
        let bits = bytes as f64 * 8.0;
        bits / (mbps * 1_000_000.0) + f64::from(round_trips) * f64::from(self.rtt_ms) / 1000.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transfer_time_includes_rtts() {
        let l = LinkEstimate {
            rtt_ms: 50.0,
            throughput_mbps: Some(100.0),
            ..LinkEstimate::LOCAL
        };
        // 100 MB at 100 Mbit/s = 8 s, plus 2 RTT = 0.1 s
        let t = l.transfer_seconds(100_000_000, 2, 10.0);
        assert!((t - 8.1).abs() < 1e-9, "{t}");
    }
}
