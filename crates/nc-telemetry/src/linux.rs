//! Linux signals via sysfs/procfs.
//!
//! - hwmon `coretemp` / `k10temp` / `zenpower`: die temperatures with hardware `crit`/`max`
//! - `/sys/devices/system/cpu/cpu*/thermal_throttle/*_throttle_count`: throttle events
//! - cpufreq `scaling_cur_freq`: effective frequency
//! - RAPL `intel-rapl:0/energy_uj`: package power (often root-only → reported unavailable)
//! - `/sys/class/power_supply`: battery and mains

use crate::PlatformCpu;
use nc_core::hardware::{PowerSample, SensorAvailability, SensorStatus};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Instant;

const CPU_HWMON: &[&str] = &[
    "coretemp",
    "k10temp",
    "zenpower",
    "cpu_thermal",
    "soc_thermal",
];

fn read_trim(p: &Path) -> Option<String> {
    fs::read_to_string(p).ok().map(|s| s.trim().to_string())
}

fn read_u64(p: &Path) -> Option<u64> {
    read_trim(p)?.parse().ok()
}

pub(crate) struct LinuxSource {
    hwmon: Option<PathBuf>,
    hwmon_name: Option<String>,
    rapl: Option<PathBuf>,
    last_energy: Option<(u64, Instant)>,
}

impl LinuxSource {
    pub fn new() -> Self {
        let mut hwmon = None;
        let mut hwmon_name = None;
        if let Ok(rd) = fs::read_dir("/sys/class/hwmon") {
            for e in rd.flatten() {
                let name = read_trim(&e.path().join("name")).unwrap_or_default();
                if CPU_HWMON.contains(&name.as_str()) {
                    hwmon = Some(e.path());
                    hwmon_name = Some(name);
                    break;
                }
            }
        }
        let rapl_path = PathBuf::from("/sys/class/powercap/intel-rapl:0/energy_uj");
        let rapl = read_u64(&rapl_path).map(|_| rapl_path);
        Self {
            hwmon,
            hwmon_name,
            rapl,
            last_energy: None,
        }
    }

    /// Highest temperature among the CPU hwmon's inputs, with its `crit` (or `max`).
    fn temperature(&self) -> Option<(f32, Option<f32>, String)> {
        let dir = self.hwmon.as_ref()?;
        let mut best: Option<(f32, Option<f32>, String)> = None;
        for e in fs::read_dir(dir).ok()?.flatten() {
            let fname = e.file_name().to_string_lossy().into_owned();
            let Some(prefix) = fname
                .strip_suffix("_input")
                .filter(|p| p.starts_with("temp"))
            else {
                continue;
            };
            let Some(milli) = read_u64(&e.path()) else {
                continue;
            };
            let t = milli as f32 / 1000.0;
            let crit = read_u64(&dir.join(format!("{prefix}_crit")))
                .or_else(|| read_u64(&dir.join(format!("{prefix}_max"))))
                .map(|m| m as f32 / 1000.0);
            let label = read_trim(&dir.join(format!("{prefix}_label")))
                .unwrap_or_else(|| prefix.to_string());
            if best.as_ref().is_none_or(|(bt, _, _)| t > *bt) {
                best = Some((t, crit, label));
            }
        }
        best
    }

    fn throttle_events() -> Option<u64> {
        let mut total = 0u64;
        let mut found = false;
        for e in fs::read_dir("/sys/devices/system/cpu").ok()?.flatten() {
            let n = e.file_name().to_string_lossy().into_owned();
            if !n.starts_with("cpu") || !n[3..].chars().all(|c| c.is_ascii_digit()) || n.len() == 3
            {
                continue;
            }
            let tt = e.path().join("thermal_throttle");
            for f in ["core_throttle_count", "package_throttle_count"] {
                if let Some(v) = read_u64(&tt.join(f)) {
                    total += v;
                    found = true;
                }
            }
        }
        found.then_some(total)
    }

    fn effective_mhz() -> Option<f32> {
        let mut sum = 0u64;
        let mut n = 0u64;
        for e in fs::read_dir("/sys/devices/system/cpu").ok()?.flatten() {
            if let Some(khz) = read_u64(&e.path().join("cpufreq/scaling_cur_freq")) {
                sum += khz;
                n += 1;
            }
        }
        (n > 0).then(|| (sum as f64 / n as f64 / 1000.0) as f32)
    }

    fn power_w(&mut self) -> Option<f32> {
        let path = self.rapl.as_ref()?;
        let e = read_u64(path)?;
        let now = Instant::now();
        let out = self.last_energy.and_then(|(prev, at)| {
            let dt = now.duration_since(at).as_secs_f64();
            (e >= prev && dt > 0.05).then(|| ((e - prev) as f64 / 1e6 / dt) as f32)
        });
        self.last_energy = Some((e, now));
        out
    }

    pub fn sample_cpu(&mut self) -> PlatformCpu {
        let temp = self.temperature();
        let load = read_trim(Path::new("/proc/loadavg"))
            .and_then(|s| s.split_whitespace().next().and_then(|x| x.parse().ok()));
        PlatformCpu {
            effective_mhz: Self::effective_mhz(),
            performance_limit_pct: None,
            temperature_c: temp.as_ref().map(|t| t.0),
            temperature_source: temp.as_ref().map(|t| {
                format!(
                    "hwmon:{}:{}",
                    self.hwmon_name.as_deref().unwrap_or("?"),
                    t.2
                )
            }),
            temperature_crit_c: temp.as_ref().and_then(|t| t.1),
            power_w: self.power_w(),
            throttle_events: Self::throttle_events(),
            load_avg_1m: load,
            thermal_zones: Vec::new(),
        }
    }

    pub fn sensor_status(&mut self, s: &mut SensorAvailability) {
        s.cpu_frequency = if Self::effective_mhz().is_some() {
            SensorStatus::available("sysfs:cpufreq/scaling_cur_freq")
        } else {
            SensorStatus::unavailable("cpufreq not exposed (VM or container?)")
        };
        s.cpu_throttle = if Self::throttle_events().is_some() {
            SensorStatus::available("sysfs:thermal_throttle")
        } else {
            SensorStatus::unavailable("thermal_throttle counters not exposed")
        };
        s.cpu_temperature = match &self.hwmon_name {
            Some(n) => SensorStatus::available(format!("hwmon:{n}")),
            None => SensorStatus::unavailable("no CPU hwmon driver (coretemp/k10temp) loaded"),
        };
        s.cpu_power = if self.rapl.is_some() {
            SensorStatus::available("powercap:intel-rapl:0")
        } else {
            SensorStatus::unavailable(
                "RAPL energy counter not readable (requires root on most kernels)",
            )
        };
        s.battery = SensorStatus::available("sysfs:power_supply");
    }
}

pub(crate) fn base_mhz() -> Option<u32> {
    let base = Path::new("/sys/devices/system/cpu/cpu0/cpufreq");
    read_u64(&base.join("base_frequency"))
        .or_else(|| read_u64(&base.join("cpuinfo_max_freq")))
        .map(|khz| (khz / 1000) as u32)
}

pub(crate) fn power_status() -> PowerSample {
    let mut out = PowerSample::default();
    let Ok(rd) = fs::read_dir("/sys/class/power_supply") else {
        return out;
    };
    let mut any_mains = false;
    for e in rd.flatten() {
        let p = e.path();
        match read_trim(&p.join("type")).as_deref() {
            Some("Battery") => {
                out.battery_present = true;
                out.battery_pct = read_u64(&p.join("capacity")).map(|c| c.min(100) as u8);
                if let Some(status) = read_trim(&p.join("status")) {
                    if status == "Discharging" {
                        out.on_ac = Some(false);
                    }
                }
            }
            Some("Mains") => {
                any_mains = true;
                if read_u64(&p.join("online")) == Some(1) {
                    out.on_ac = Some(true);
                }
            }
            _ => {}
        }
    }
    if out.on_ac.is_none() && any_mains {
        out.on_ac = Some(false);
    }
    if !out.battery_present && out.on_ac.is_none() {
        // Desktop/server without power_supply entries: mains-powered.
        out.on_ac = Some(true);
    }
    out.battery_saver = None;
    out
}
