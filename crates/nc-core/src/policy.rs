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
                keep_awake: false,
            },
            availability: Availability {
                windows: Vec::new(),
                pause_while_fullscreen: true,
                idle_minutes: None,
            },
            workloads: WorkloadPermissions {
                allow_gpu: false,
                allow_network: false,
                allowed_images: vec!["ncompute/worker-python:*".into()],
                egress_allow: Vec::new(),
                allow_package_installs: false,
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
    /// Keep the computer from sleeping by itself while sharing is on and it is plugged in.
    /// While a job runs it stays awake either way.
    #[serde(default)]
    pub keep_awake: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Availability {
    /// Empty = always available (when `enabled`).
    pub windows: Vec<AvailabilityWindow>,
    /// Game mode: no new shared work while a full-screen app (a game, a presentation, a
    /// full-screen video) runs, and running shared work may move to another computer.
    /// On by default, including for policies saved before the setting existed.
    #[serde(default = "yes")]
    pub pause_while_fullscreen: bool,
    /// Share only after this many minutes without keyboard or mouse input. `None` = share
    /// whether or not the owner is using the computer.
    #[serde(default)]
    pub idle_minutes: Option<u16>,
}

fn yes() -> bool {
    true
}

/// Reason recorded when game mode holds back shared work.
pub const OWNER_FULLSCREEN: &str = "owner is using a full-screen app (game mode)";
/// Reason recorded when the owner shares only while away and is using the computer.
pub const OWNER_ACTIVE: &str = "owner is using this computer";

/// What the owner is doing on this computer right now. `None` = the platform cannot tell
/// (e.g. a headless Linux worker), which never blocks sharing.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct OwnerActivity {
    /// A full-screen app or presentation mode is in the foreground.
    pub fullscreen: Option<bool>,
    /// Seconds since the last keyboard or mouse input in the owner's session.
    pub idle_s: Option<u64>,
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
    /// Why the owner's own use of the computer holds back shared work, if it does.
    pub fn in_use_reason(&self, a: &OwnerActivity) -> Option<&'static str> {
        if self.pause_while_fullscreen && a.fullscreen == Some(true) {
            return Some(OWNER_FULLSCREEN);
        }
        match (self.idle_minutes, a.idle_s) {
            (Some(min), Some(idle)) if idle < u64::from(min) * 60 => Some(OWNER_ACTIVE),
            _ => None,
        }
    }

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
    /// Install the packages a group's jobs list (ADR-0029): an installing job may download
    /// from PyPI or the npm registry only, through the egress proxy, even without
    /// `allow_network`. Off by default: it uses this computer's connection.
    #[serde(default)]
    pub allow_package_installs: bool,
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
            pause_while_fullscreen: true,
            idle_minutes: None,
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
    fn game_mode_and_idle_only() {
        let mut a = SharingPolicy::default().availability;
        let playing = OwnerActivity {
            fullscreen: Some(true),
            idle_s: Some(0),
        };
        let working = OwnerActivity {
            fullscreen: Some(false),
            idle_s: Some(30),
        };
        let away = OwnerActivity {
            fullscreen: Some(false),
            idle_s: Some(600),
        };
        let unknown = OwnerActivity::default();
        assert_eq!(a.in_use_reason(&playing), Some(OWNER_FULLSCREEN));
        assert_eq!(a.in_use_reason(&working), None);
        assert_eq!(a.in_use_reason(&unknown), None);

        a.idle_minutes = Some(5);
        assert_eq!(a.in_use_reason(&working), Some(OWNER_ACTIVE));
        assert_eq!(a.in_use_reason(&away), None);
        assert_eq!(
            a.in_use_reason(&unknown),
            None,
            "headless workers keep sharing"
        );

        a.pause_while_fullscreen = false;
        a.idle_minutes = None;
        assert_eq!(a.in_use_reason(&playing), None);
    }

    #[test]
    fn availability_saved_before_game_mode_turns_it_on() {
        let a: Availability = serde_json::from_str(r#"{"windows":[]}"#).unwrap();
        assert!(a.pause_while_fullscreen);
        assert_eq!(a.idle_minutes, None);
    }

    #[test]
    fn image_patterns() {
        let w = WorkloadPermissions {
            allow_gpu: false,
            allow_network: false,
            allowed_images: vec!["ncompute/worker-python:*".into(), "exact:1".into()],
            egress_allow: Vec::new(),
            allow_package_installs: false,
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
