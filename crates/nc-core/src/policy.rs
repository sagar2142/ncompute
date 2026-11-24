//! Owner sharing policy. Stored on the device (the owner's local copy is authoritative),
//! synced to the control plane for scheduling.

use chrono::{Datelike, NaiveDateTime, Timelike};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SharingPolicy {
    /// Monotonic version; incremented on every owner change.
    pub version: u64,
    /// Master switch. Defaults to `false`: nothing is shared without explicit consent.
    pub enabled: bool,
    pub cpu: CpuShare,
    pub memory: MemoryShare,
    pub gpus: Vec<GpuShare>,
    pub storage: StorageShare,
    pub network: NetworkShare,
    pub thermal: ThermalShare,
    pub power: PowerShare,
    pub availability: Availability,
    pub workloads: WorkloadPermissions,
}

impl Default for SharingPolicy {
    fn default() -> Self {
        Self {
            version: 0,
            enabled: false,
            cpu: CpuShare {
                max_cores: 0,
                max_utilization_pct: 70,
            },
            memory: MemoryShare { max_bytes: 0 },
            gpus: Vec::new(),
            storage: StorageShare { max_bytes: 0 },
            network: NetworkShare {
                max_upload_mbps: None,
                allow_relay: true,
                require_verified_peers: false,
            },
            thermal: ThermalShare {
                max_cpu_temp_c: None,
                max_gpu_temp_c: None,
            },
            power: PowerShare {
                allow_on_battery: false,
                min_battery_pct: 40,
            },
            availability: Availability {
                windows: Vec::new(),
            },
            workloads: WorkloadPermissions {
                allow_gpu: false,
                allow_network: false,
                allowed_images: vec!["ncompute/worker-python:*".into()],
                egress_allow: Vec::new(),
            },
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CpuShare {
    /// Logical cores the owner allows Ncompute to reserve.
    pub max_cores: u32,
    /// Container CPU quota is additionally scaled by this percentage.
    pub max_utilization_pct: u8,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MemoryShare {
    pub max_bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GpuShare {
    pub uuid: String,
    pub shared: bool,
    pub max_vram_bytes: u64,
    /// Requested ceiling. Enforced by admission (we never alter driver power limits).
    pub max_power_w: Option<f32>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StorageShare {
    pub max_bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NetworkShare {
    /// Cap on everything this device serves to peers (checkpoint chunks, link probes), in
    /// Mbit/s. `None` = no cap. Must be ≥ 1: to stop serving, disable sharing.
    pub max_upload_mbps: Option<u32>,
    pub allow_relay: bool,
    /// Connect only to peers whose safety code the owner verified (otherwise: keys are
    /// pinned on first use and a changed key is refused).
    #[serde(default)]
    pub require_verified_peers: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ThermalShare {
    /// Owner cap; effective limit = min(hardware, owner).
    pub max_cpu_temp_c: Option<f32>,
    pub max_gpu_temp_c: Option<f32>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PowerShare {
    pub allow_on_battery: bool,
    pub min_battery_pct: u8,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Availability {
    /// Empty = always available (when `enabled`).
    pub windows: Vec<AvailabilityWindow>,
}

/// A weekly window in device-local time. `start_minute > end_minute` means the window
/// crosses midnight (e.g. 22:00–07:00); `days` lists the day the window *starts*.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AvailabilityWindow {
    /// 0 = Monday … 6 = Sunday.
    pub days: Vec<u8>,
    pub start_minute: u16,
    pub end_minute: u16,
}

impl Availability {
    pub fn is_open(&self, local: NaiveDateTime) -> bool {
        if self.windows.is_empty() {
            return true;
        }
        let dow = local.weekday().num_days_from_monday() as u8;
        let prev_dow = (dow + 6) % 7;
        let minute = (local.hour() * 60 + local.minute()) as u16;
        self.windows.iter().any(|w| {
            if w.start_minute <= w.end_minute {
                w.days.contains(&dow) && minute >= w.start_minute && minute < w.end_minute
            } else {
                // Overnight: open from start on day d until end on day d+1.
                (w.days.contains(&dow) && minute >= w.start_minute)
                    || (w.days.contains(&prev_dow) && minute < w.end_minute)
            }
        })
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WorkloadPermissions {
    pub allow_gpu: bool,
    /// Workloads may use the network, always through the egress proxy: public addresses
    /// only, never this computer's local network (threat model T3).
    pub allow_network: bool,
    /// Image references; a trailing `*` matches any tag/suffix.
    pub allowed_images: Vec<String>,
    /// With network allowed: host names workloads may reach (`example.com`, or
    /// `*.example.com` for its subdomains). Empty = any public destination.
    #[serde(default)]
    pub egress_allow: Vec<String>,
}

impl NetworkShare {
    pub fn validate(&self) -> Result<(), PolicyError> {
        if self.max_upload_mbps == Some(0) {
            return Err(PolicyError::BadUploadCap);
        }
        Ok(())
    }
}

impl WorkloadPermissions {
    pub fn validate(&self) -> Result<(), PolicyError> {
        if self.egress_allow.len() > 64 {
            return Err(PolicyError::BadEgressPattern(format!(
                "{} entries",
                self.egress_allow.len()
            )));
        }
        for p in &self.egress_allow {
            if !egress_pattern_ok(p) {
                return Err(PolicyError::BadEgressPattern(p.clone()));
            }
        }
        Ok(())
    }

    pub fn image_allowed(&self, image: &str) -> bool {
        self.allowed_images
            .iter()
            .any(|pat| match pat.strip_suffix('*') {
                Some(prefix) => image.starts_with(prefix),
                None => image == pat,
            })
    }
}

/// `example.com` or `*.example.com`: lowercase DNS labels of letters, digits and `-`.
fn egress_pattern_ok(p: &str) -> bool {
    let host = p.strip_prefix("*.").unwrap_or(p);
    !host.is_empty()
        && host.len() <= 253
        && host.contains('.')
        && host.split('.').all(|l| {
            !l.is_empty()
                && l.len() <= 63
                && !l.starts_with('-')
                && !l.ends_with('-')
                && l.bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        })
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PolicyError {
    #[error("cpu.max_cores {0} exceeds logical cores {1}")]
    CpuExceedsPhysical(u32, u32),
    #[error("memory.max_bytes exceeds physical memory")]
    MemoryExceedsPhysical,
    #[error("unknown GPU uuid {0}")]
    UnknownGpu(String),
    #[error("gpu {0}: max_vram_bytes exceeds physical VRAM")]
    VramExceedsPhysical(String),
    #[error("cpu.max_utilization_pct must be 1..=100")]
    BadUtilization,
    #[error("availability window minutes must be < 1440 and days 0..=6")]
    BadWindow,
    #[error("network.max_upload_mbps must be at least 1 (leave it empty for no cap)")]
    BadUploadCap,
    #[error(
        "workloads.egress_allow: {0:?} is not a host name or *.domain pattern (at most 64 entries)"
    )]
    BadEgressPattern(String),
    #[error("version must increase (current {current}, proposed {proposed})")]
    VersionNotIncreasing { current: u64, proposed: u64 },
}

impl SharingPolicy {
    /// Validate against the device's physical inventory.
    pub fn validate(&self, inv: &crate::hardware::HardwareInventory) -> Result<(), PolicyError> {
        if self.cpu.max_cores > inv.cpu.logical_cores {
            return Err(PolicyError::CpuExceedsPhysical(
                self.cpu.max_cores,
                inv.cpu.logical_cores,
            ));
        }
        if !(1..=100).contains(&self.cpu.max_utilization_pct) {
            return Err(PolicyError::BadUtilization);
        }
        if self.memory.max_bytes > inv.memory.total_bytes {
            return Err(PolicyError::MemoryExceedsPhysical);
        }
        for g in &self.gpus {
            let Some(hw) = inv.gpus.iter().find(|h| h.uuid == g.uuid) else {
                return Err(PolicyError::UnknownGpu(g.uuid.clone()));
            };
            if g.max_vram_bytes > hw.vram_total_bytes {
                return Err(PolicyError::VramExceedsPhysical(g.uuid.clone()));
            }
        }
        for w in &self.availability.windows {
            if w.start_minute >= 1440 || w.end_minute > 1440 || w.days.iter().any(|d| *d > 6) {
                return Err(PolicyError::BadWindow);
            }
        }
        self.network.validate()?;
        self.workloads.validate()
    }

    /// Effective cores after applying the utilization percentage, in millicores.
    pub fn cpu_millicores(&self) -> u64 {
        if !self.enabled {
            return 0;
        }
        u64::from(self.cpu.max_cores) * 10 * u64::from(self.cpu.max_utilization_pct)
    }

    pub fn gpu_share(&self, uuid: &str) -> Option<&GpuShare> {
        if !self.enabled || !self.workloads.allow_gpu {
            return None;
        }
        self.gpus.iter().find(|g| g.uuid == uuid && g.shared)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::NaiveDate;

    fn at(y: i32, m: u32, d: u32, h: u32, min: u32) -> NaiveDateTime {
        NaiveDate::from_ymd_opt(y, m, d)
            .unwrap()
            .and_hms_opt(h, min, 0)
            .unwrap()
    }

    #[test]
    fn default_policy_shares_nothing() {
        let p = SharingPolicy::default();
        assert!(!p.enabled);
        assert_eq!(p.cpu_millicores(), 0);
    }

    #[test]
    fn overnight_window() {
        // Mon–Fri 22:00 → 07:00
        let a = Availability {
            windows: vec![AvailabilityWindow {
                days: vec![0, 1, 2, 3, 4],
                start_minute: 22 * 60,
                end_minute: 7 * 60,
            }],
        };
        // 2026-11-23 is a Monday.
        assert!(a.is_open(at(2026, 11, 23, 23, 0))); // Mon 23:00
        assert!(a.is_open(at(2026, 11, 24, 6, 59))); // Tue 06:59 (from Mon window)
        assert!(!a.is_open(at(2026, 11, 24, 7, 0))); // Tue 07:00 closed
        assert!(!a.is_open(at(2026, 11, 23, 12, 0))); // Mon noon
        assert!(!a.is_open(at(2026, 11, 23, 3, 0))); // Mon 03:00: Sunday not listed
        assert!(!a.is_open(at(2026, 11, 28, 23, 30))); // Sat 23:30 closed
    }

    #[test]
    fn image_patterns() {
        let w = WorkloadPermissions {
            allow_gpu: false,
            allow_network: false,
            allowed_images: vec!["ncompute/worker-python:*".into(), "exact:1".into()],
            egress_allow: Vec::new(),
        };
        assert!(w.image_allowed("ncompute/worker-python:3.12-cpu"));
        assert!(w.image_allowed("exact:1"));
        assert!(!w.image_allowed("exact:2"));
        assert!(!w.image_allowed("evil/ncompute/worker-python:1"));
    }

    #[test]
    fn egress_patterns_are_validated() {
        let mut w = SharingPolicy::default().workloads;
        w.egress_allow = vec!["pypi.org".into(), "*.pythonhosted.org".into()];
        assert!(w.validate().is_ok());
        for bad in [
            "",
            "*",
            "*.",
            "localhost",
            "PyPI.org",
            "a..b",
            "-a.com",
            "a b.com",
            "*.*.com",
            "10.0.0.1/8",
            "http://x.com",
        ] {
            w.egress_allow = vec![bad.into()];
            assert!(w.validate().is_err(), "{bad:?} accepted");
        }
    }

    #[test]
    fn upload_cap_zero_is_rejected() {
        let mut n = SharingPolicy::default().network;
        assert!(n.validate().is_ok());
        n.max_upload_mbps = Some(0);
        assert_eq!(n.validate(), Err(PolicyError::BadUploadCap));
        n.max_upload_mbps = Some(1);
        assert!(n.validate().is_ok());
    }

    #[test]
    fn utilization_scales_millicores() {
        let p = SharingPolicy {
            enabled: true,
            cpu: CpuShare {
                max_cores: 6,
                max_utilization_pct: 50,
            },
            ..Default::default()
        };
        assert_eq!(p.cpu_millicores(), 3000);
    }
}
