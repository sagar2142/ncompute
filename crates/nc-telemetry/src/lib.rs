//! Hardware discovery and telemetry sampling.
//!
//! [`Collector`] produces a static [`HardwareInventory`] and periodic [`TelemetrySample`]s
//! from real OS and vendor APIs. Signals a platform does not expose are reported as `None`
//! with a reason in [`SensorAvailability`]. Nothing is estimated or invented here.
//!
//! Sampling cost is kept low by refreshing only CPU usage, memory, and the agent's own
//! process. Full process enumeration is never done on the hot path.

pub mod activity;
#[cfg(target_os = "linux")]
mod linux;
mod nvml;
mod overrides;
#[cfg(windows)]
mod windows;
#[cfg(any(windows, test))]
mod zones;

pub use overrides::SampleOverride;

use chrono::Utc;
use nc_core::hardware::*;
use std::path::{Path, PathBuf};
use sysinfo::{
    CpuRefreshKind, Disks, MemoryRefreshKind, Pid, ProcessRefreshKind, ProcessesToUpdate,
    RefreshKind, System,
};

/// Platform-specific CPU thermal/power signals.
#[derive(Debug, Default, Clone)]
pub(crate) struct PlatformCpu {
    pub effective_mhz: Option<f32>,
    pub performance_limit_pct: Option<f32>,
    pub temperature_c: Option<f32>,
    pub temperature_source: Option<String>,
    pub temperature_crit_c: Option<f32>,
    pub power_w: Option<f32>,
    pub throttle_events: Option<u64>,
    pub load_avg_1m: Option<f32>,
    pub thermal_zones: Vec<ThermalZoneSample>,
}

pub struct Collector {
    sys: System,
    pid: Pid,
    data_dir: PathBuf,
    nvml: Option<nvml::NvmlSource>,
    nvml_error: Option<String>,
    #[cfg(windows)]
    platform: windows::WindowsSource,
    #[cfg(target_os = "linux")]
    platform: linux::LinuxSource,
    seq: u64,
    logical_cores: u32,
    overrides: Option<SampleOverride>,
}

impl std::fmt::Debug for Collector {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Collector")
            .field("seq", &self.seq)
            .field("nvml", &self.nvml.is_some())
            .finish()
    }
}

impl Collector {
    /// `data_dir`: the agent data directory; its volume is reported as storage capacity.
    pub fn new(data_dir: impl Into<PathBuf>) -> Self {
        let sys = System::new_with_specifics(
            RefreshKind::nothing()
                .with_cpu(CpuRefreshKind::nothing().with_cpu_usage().with_frequency())
                .with_memory(MemoryRefreshKind::everything()),
        );
        let probe = if nc_core::hardware::gpus_ignored() {
            Err("GPUs ignored (NC_IGNORE_GPUS)".to_string())
        } else {
            nvml::NvmlSource::init()
        };
        let (nvml, nvml_error) = match probe {
            Ok(n) => (Some(n), None),
            Err(e) => {
                tracing::info!(error = %e, "NVML not available; GPU telemetry disabled");
                (None, Some(e))
            }
        };
        let logical_cores = sys.cpus().len() as u32;
        let pid = sysinfo::get_current_pid().unwrap_or(Pid::from_u32(std::process::id()));
        Self {
            sys,
            pid,
            data_dir: data_dir.into(),
            nvml,
            nvml_error,
            #[cfg(windows)]
            platform: windows::WindowsSource::new(),
            #[cfg(target_os = "linux")]
            platform: linux::LinuxSource::new(),
            seq: 0,
            logical_cores,
            overrides: None,
        }
    }

    /// Install (or clear) a fault-injection override. Callers must gate this behind an
    /// explicit test-only switch; every overridden field is listed in
    /// `TelemetrySample::simulated_fields`.
    pub fn set_override(&mut self, o: Option<SampleOverride>) {
        self.overrides = o;
    }

    pub fn inventory(&mut self) -> HardwareInventory {
        let (brand, vendor, sysinfo_mhz) = self
            .sys
            .cpus()
            .first()
            .map(|c| {
                (
                    c.brand().trim().to_string(),
                    c.vendor_id().trim().to_string(),
                    c.frequency() as u32,
                )
            })
            .unwrap_or_default();
        let gpus = self
            .nvml
            .as_ref()
            .map(|n| n.inventory())
            .unwrap_or_default();
        let disks = Disks::new_with_refreshed_list();
        let disk_infos = disks
            .list()
            .iter()
            .map(|d| DiskInfo {
                mount_point: d.mount_point().to_string_lossy().into_owned(),
                file_system: d.file_system().to_string_lossy().into_owned(),
                total_bytes: d.total_space(),
                available_bytes: d.available_space(),
                removable: d.is_removable(),
                kind: format!("{:?}", d.kind()),
            })
            .collect();

        let platform_base = self.platform_base_mhz();
        let base_mhz = platform_base.or((sysinfo_mhz > 0).then_some(sysinfo_mhz));
        let power_now = self.platform_power();

        let mut sensors = SensorAvailability {
            cpu_utilization: SensorStatus::available("sysinfo"),
            ..Default::default()
        };
        self.platform_sensor_status(&mut sensors);
        sensors.gpu = match (&self.nvml, &self.nvml_error) {
            (Some(n), _) if n.device_count() > 0 => SensorStatus::available("nvml"),
            (Some(_), _) => SensorStatus::unavailable("NVML loaded but no NVIDIA GPU present"),
            (None, Some(e)) => SensorStatus::unavailable(format!("NVML unavailable: {e}")),
            (None, None) => SensorStatus::unavailable("NVML unavailable"),
        };

        HardwareInventory {
            collected_at: Utc::now(),
            os: OsInfo {
                family: os_family(),
                name: System::name().unwrap_or_else(|| std::env::consts::OS.to_string()),
                version: System::long_os_version().or_else(System::os_version),
                kernel: System::kernel_version(),
                arch: std::env::consts::ARCH.to_string(),
                hostname: System::host_name(),
            },
            cpu: CpuInfo {
                brand,
                vendor,
                physical_cores: self.sys.physical_core_count().map(|c| c as u32),
                logical_cores: self.logical_cores,
                base_mhz,
            },
            memory: MemoryInfo {
                total_bytes: self.sys.total_memory(),
                swap_total_bytes: self.sys.total_swap(),
            },
            gpus,
            disks: disk_infos,
            power: PowerInfo {
                has_battery: power_now.battery_present,
            },
            sensors,
        }
    }

    /// Take one sample. `interval_ms` is the configured cadence; `lag_ms` how late this tick
    /// fired relative to schedule (agent responsiveness).
    pub fn sample(&mut self, interval_ms: u32, lag_ms: f32) -> TelemetrySample {
        self.seq += 1;
        self.sys
            .refresh_cpu_specifics(CpuRefreshKind::nothing().with_cpu_usage());
        self.sys.refresh_memory();
        self.sys.refresh_processes_specifics(
            ProcessesToUpdate::Some(&[self.pid]),
            true,
            ProcessRefreshKind::nothing().with_cpu().with_memory(),
        );

        let per_core: Vec<f32> = self.sys.cpus().iter().map(|c| c.cpu_usage()).collect();
        let plat = self.platform_cpu();
        let agent = self
            .sys
            .process(self.pid)
            .map(|p| AgentProcessSample {
                cpu_pct: p.cpu_usage(),
                rss_bytes: p.memory(),
            })
            .unwrap_or_default();

        let mut sample = TelemetrySample {
            seq: self.seq,
            at: Utc::now(),
            interval_ms,
            sampler_lag_ms: lag_ms,
            cpu: CpuSample {
                utilization_pct: self.sys.global_cpu_usage(),
                per_core_pct: per_core,
                effective_mhz: plat.effective_mhz,
                performance_limit_pct: plat.performance_limit_pct,
                temperature_c: plat.temperature_c,
                temperature_source: plat.temperature_source.clone(),
                temperature_crit_c: plat.temperature_crit_c,
                power_w: plat.power_w,
                throttle_events: plat.throttle_events,
                load_avg_1m: plat.load_avg_1m,
            },
            memory: MemorySample {
                total_bytes: self.sys.total_memory(),
                used_bytes: self.sys.used_memory(),
                available_bytes: self.sys.available_memory(),
                swap_total_bytes: self.sys.total_swap(),
                swap_used_bytes: self.sys.used_swap(),
            },
            gpus: self.nvml.as_ref().map(|n| n.sample()).unwrap_or_default(),
            power: self.platform_power(),
            thermal_zones: plat.thermal_zones,
            storage: storage_for(&self.data_dir),
            agent,
            simulated_fields: Vec::new(),
        };
        if let Some(o) = &self.overrides {
            o.apply(&mut sample);
        }
        sample
    }

    #[cfg(windows)]
    fn platform_cpu(&mut self) -> PlatformCpu {
        self.platform.sample_cpu(self.sys.global_cpu_usage())
    }
    #[cfg(target_os = "linux")]
    fn platform_cpu(&mut self) -> PlatformCpu {
        self.platform.sample_cpu()
    }
    #[cfg(not(any(windows, target_os = "linux")))]
    fn platform_cpu(&mut self) -> PlatformCpu {
        PlatformCpu::default()
    }

    #[cfg(windows)]
    fn platform_power(&self) -> PowerSample {
        windows::power_status()
    }
    #[cfg(target_os = "linux")]
    fn platform_power(&self) -> PowerSample {
        linux::power_status()
    }
    #[cfg(not(any(windows, target_os = "linux")))]
    fn platform_power(&self) -> PowerSample {
        PowerSample::default()
    }

    #[cfg(windows)]
    fn platform_base_mhz(&mut self) -> Option<u32> {
        self.platform.base_mhz()
    }
    #[cfg(target_os = "linux")]
    fn platform_base_mhz(&mut self) -> Option<u32> {
        linux::base_mhz()
    }
    #[cfg(not(any(windows, target_os = "linux")))]
    fn platform_base_mhz(&mut self) -> Option<u32> {
        None
    }

    #[cfg(windows)]
    fn platform_sensor_status(&mut self, s: &mut SensorAvailability) {
        self.platform.sensor_status(s);
    }
    #[cfg(target_os = "linux")]
    fn platform_sensor_status(&mut self, s: &mut SensorAvailability) {
        self.platform.sensor_status(s);
    }
    #[cfg(not(any(windows, target_os = "linux")))]
    fn platform_sensor_status(&mut self, s: &mut SensorAvailability) {
        let na = || SensorStatus::unavailable("platform not supported in this release");
        s.cpu_frequency = na();
        s.cpu_throttle = na();
        s.cpu_temperature = na();
        s.cpu_power = na();
        s.battery = na();
    }
}

fn os_family() -> OsFamily {
    match std::env::consts::OS {
        "windows" => OsFamily::Windows,
        "linux" => OsFamily::Linux,
        "macos" => OsFamily::Macos,
        _ => OsFamily::Other,
    }
}

/// Capacity of the volume holding `dir` (longest matching mount point).
fn storage_for(dir: &Path) -> StorageSample {
    let disks = Disks::new_with_refreshed_list();
    let target = dir.canonicalize().unwrap_or_else(|_| dir.to_path_buf());
    let target_s = normalize(&target);
    disks
        .list()
        .iter()
        .filter(|d| target_s.starts_with(&normalize(d.mount_point())))
        .max_by_key(|d| d.mount_point().as_os_str().len())
        .map(|d| StorageSample {
            data_volume_total_bytes: d.total_space(),
            data_volume_available_bytes: d.available_space(),
        })
        .unwrap_or_default()
}

fn normalize(p: &Path) -> String {
    let s = p.to_string_lossy().replace('\\', "/");
    let s = s.strip_prefix("//?/").unwrap_or(&s).to_string();
    if cfg!(windows) { s.to_lowercase() } else { s }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Runs against the real machine. Asserts only invariants that hold on any host.
    #[test]
    fn real_inventory_and_sample_are_consistent() {
        let dir = std::env::temp_dir();
        let mut c = Collector::new(&dir);
        let inv = c.inventory();
        assert!(inv.cpu.logical_cores >= 1);
        assert!(inv.memory.total_bytes > 0);
        std::thread::sleep(std::time::Duration::from_millis(250));
        let s = c.sample(1000, 0.0);
        assert_eq!(s.seq, 1);
        assert_eq!(s.cpu.per_core_pct.len(), inv.cpu.logical_cores as usize);
        assert!((0.0..=100.0).contains(&s.cpu.utilization_pct));
        assert!(s.memory.available_bytes <= s.memory.total_bytes);
        assert_eq!(s.gpus.len(), inv.gpus.len());
        assert!(
            s.storage.data_volume_total_bytes > 0,
            "temp dir volume not found"
        );
        assert!(s.simulated_fields.is_empty());
        for g in &s.gpus {
            if let (Some(u), Some(t)) = (g.vram_used_bytes, g.vram_total_bytes) {
                assert!(u <= t);
            }
        }
    }
}
