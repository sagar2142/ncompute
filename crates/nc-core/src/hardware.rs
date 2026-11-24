//! Hardware inventory (static) and telemetry samples (dynamic).
//!
//! Every optional field is `None` when the platform does not expose the signal. Producers
//! must never fill a missing value with a guess; consumers must treat `None` as unknown.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

// ------------------------------------------------------------------ inventory

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct HardwareInventory {
    pub collected_at: DateTime<Utc>,
    pub os: OsInfo,
    pub cpu: CpuInfo,
    pub memory: MemoryInfo,
    pub gpus: Vec<GpuInfo>,
    pub disks: Vec<DiskInfo>,
    pub power: PowerInfo,
    pub sensors: SensorAvailability,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum OsFamily {
    Windows,
    Linux,
    Macos,
    Other,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct OsInfo {
    pub family: OsFamily,
    pub name: String,
    pub version: Option<String>,
    pub kernel: Option<String>,
    pub arch: String,
    pub hostname: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CpuInfo {
    pub brand: String,
    pub vendor: String,
    pub physical_cores: Option<u32>,
    pub logical_cores: u32,
    /// Nominal (base) frequency as reported by the OS.
    pub base_mhz: Option<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct MemoryInfo {
    pub total_bytes: u64,
    pub swap_total_bytes: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct GpuInfo {
    pub index: u32,
    /// Stable vendor UUID (NVML `GPU-…`).
    pub uuid: String,
    pub name: String,
    pub vendor: GpuVendor,
    pub vram_total_bytes: u64,
    pub compute_capability: Option<ComputeCapability>,
    pub driver_version: Option<String>,
    /// CUDA driver API version, e.g. "12.8".
    pub cuda_driver_version: Option<String>,
    pub pci_bus_id: Option<String>,
    pub power_limit_w: Option<f32>,
    pub thermal_limits: GpuThermalLimits,
    pub max_graphics_clock_mhz: Option<u32>,
    pub max_memory_clock_mhz: Option<u32>,
    pub fan_count: Option<u32>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum GpuVendor {
    Nvidia,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
pub struct ComputeCapability {
    pub major: u32,
    pub minor: u32,
}

/// Hardware-reported temperature thresholds, in °C. `None` = not reported by this GPU.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Default)]
pub struct GpuThermalLimits {
    /// Temperature at which the GPU begins hardware slowdown.
    pub slowdown_c: Option<f32>,
    /// Temperature at which the GPU shuts down to protect itself.
    pub shutdown_c: Option<f32>,
    /// Boost-algorithm target temperature ("GPU Target Temperature"). Above it the driver
    /// lowers clocks.
    pub target_c: Option<f32>,
    /// Vendor "max operating" temperature. Recorded for display only: some SKUs report a
    /// value *above* their shutdown temperature (RTX 3050 Laptop: 105 °C vs. 100 °C
    /// shutdown), so it is not used for policy.
    pub max_operating_c: Option<f32>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct DiskInfo {
    pub mount_point: String,
    pub file_system: String,
    pub total_bytes: u64,
    pub available_bytes: u64,
    pub removable: bool,
    pub kind: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct PowerInfo {
    pub has_battery: bool,
}

/// Which signals this machine actually provides, with provenance. Shown in the UI so users
/// can see *why* a reading is missing.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
pub struct SensorAvailability {
    pub cpu_utilization: SensorStatus,
    pub cpu_frequency: SensorStatus,
    pub cpu_throttle: SensorStatus,
    pub cpu_temperature: SensorStatus,
    pub cpu_power: SensorStatus,
    pub gpu: SensorStatus,
    pub battery: SensorStatus,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
pub struct SensorStatus {
    pub available: bool,
    /// e.g. "pdh:\\Processor Information(_Total)\\% Processor Performance", "nvml", "hwmon:coretemp".
    pub source: Option<String>,
    /// Human-readable reason when unavailable or limited.
    pub note: Option<String>,
}

impl SensorStatus {
    pub fn available(source: impl Into<String>) -> Self {
        Self {
            available: true,
            source: Some(source.into()),
            note: None,
        }
    }
    pub fn unavailable(note: impl Into<String>) -> Self {
        Self {
            available: false,
            source: None,
            note: Some(note.into()),
        }
    }
}

// ------------------------------------------------------------------ samples

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct TelemetrySample {
    pub seq: u64,
    pub at: DateTime<Utc>,
    /// Configured sampling interval in effect for this sample.
    pub interval_ms: u32,
    /// How late this sample was relative to its schedule (agent responsiveness signal).
    pub sampler_lag_ms: f32,
    pub cpu: CpuSample,
    pub memory: MemorySample,
    pub gpus: Vec<GpuSample>,
    pub power: PowerSample,
    pub thermal_zones: Vec<ThermalZoneSample>,
    pub storage: StorageSample,
    pub agent: AgentProcessSample,
    /// Fields overridden by the fault-injection harness (test builds only). Non-empty means
    /// this sample is partially SIMULATED and must be labelled as such wherever shown.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub simulated_fields: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
pub struct CpuSample {
    pub utilization_pct: f32,
    pub per_core_pct: Vec<f32>,
    /// Effective frequency = base × % processor performance.
    pub effective_mhz: Option<f32>,
    /// OS-reported performance limit (100 = unrestricted). Lower values indicate thermal,
    /// power or policy limits; see `docs/architecture/04-telemetry-and-health.md`.
    pub performance_limit_pct: Option<f32>,
    /// Highest available CPU/package temperature and where it came from.
    pub temperature_c: Option<f32>,
    pub temperature_source: Option<String>,
    /// Hardware-reported critical temperature for the sensor above (hwmon `crit`).
    pub temperature_crit_c: Option<f32>,
    pub power_w: Option<f32>,
    /// Cumulative thermal throttle event count (Linux), monotonic.
    pub throttle_events: Option<u64>,
    pub load_avg_1m: Option<f32>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
pub struct MemorySample {
    pub total_bytes: u64,
    pub used_bytes: u64,
    pub available_bytes: u64,
    pub swap_total_bytes: u64,
    pub swap_used_bytes: u64,
}

impl MemorySample {
    pub fn used_fraction(&self) -> f32 {
        if self.total_bytes == 0 {
            return 0.0;
        }
        1.0 - (self.available_bytes as f64 / self.total_bytes as f64) as f32
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
pub struct GpuSample {
    pub index: u32,
    pub uuid: String,
    pub utilization_pct: Option<u32>,
    pub memory_utilization_pct: Option<u32>,
    pub vram_used_bytes: Option<u64>,
    pub vram_total_bytes: Option<u64>,
    pub temperature_c: Option<f32>,
    pub graphics_clock_mhz: Option<u32>,
    pub sm_clock_mhz: Option<u32>,
    pub memory_clock_mhz: Option<u32>,
    pub power_w: Option<f32>,
    pub power_limit_w: Option<f32>,
    pub fan_pct: Option<u32>,
    pub pstate: Option<u32>,
    pub throttle_reasons: Vec<GpuThrottleReason>,
    /// Set when the device stopped answering (e.g. NVML `GpuLost`).
    pub error: Option<String>,
}

/// NVML clock-event ("throttle") reasons.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum GpuThrottleReason {
    GpuIdle,
    ApplicationsClocksSetting,
    SwPowerCap,
    HwSlowdown,
    SyncBoost,
    SwThermalSlowdown,
    HwThermalSlowdown,
    HwPowerBrakeSlowdown,
    DisplayClockSetting,
}

impl GpuThrottleReason {
    /// Reasons that indicate thermal or hardware protection (raise health to THROTTLING).
    /// `SwPowerCap` is normal under load and is deliberately excluded.
    pub fn is_protective(self) -> bool {
        matches!(
            self,
            Self::HwSlowdown
                | Self::SwThermalSlowdown
                | Self::HwThermalSlowdown
                | Self::HwPowerBrakeSlowdown
        )
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
pub struct PowerSample {
    pub battery_present: bool,
    pub on_ac: Option<bool>,
    pub battery_pct: Option<u8>,
    pub battery_saver: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ThermalZoneSample {
    pub name: String,
    pub temperature_c: f32,
    /// Windows `% Passive Limit` (100 = no passive cooling applied).
    pub passive_limit_pct: Option<f32>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
pub struct StorageSample {
    /// Capacity of the volume that holds the agent data directory.
    pub data_volume_total_bytes: u64,
    pub data_volume_available_bytes: u64,
}

/// The agent's own footprint, so idle overhead is observable rather than claimed.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
pub struct AgentProcessSample {
    /// Percent of one logical core.
    pub cpu_pct: f32,
    pub rss_bytes: u64,
}

/// `NC_IGNORE_GPUS=1`: behave as a computer without a graphics card (no GPU detection, no GPU
/// in the engine). For owners who never want their GPU used, and for testing the CPU-only path.
pub fn gpus_ignored() -> bool {
    std::env::var("NC_IGNORE_GPUS").is_ok_and(|v| v == "1" || v.eq_ignore_ascii_case("true"))
}
