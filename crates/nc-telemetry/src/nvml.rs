//! NVIDIA GPU telemetry via NVML. The library ships with the driver (`nvml.dll` /
//! `libnvidia-ml.so.1`) and is loaded dynamically; no CUDA toolkit is required.

use nc_core::hardware::{
    ComputeCapability, GpuInfo, GpuSample, GpuThermalLimits, GpuThrottleReason, GpuVendor,
};
use nvml_wrapper::Nvml;
use nvml_wrapper::bitmasks::device::ThrottleReasons;
use nvml_wrapper::enum_wrappers::device::{Clock, TemperatureSensor, TemperatureThreshold};
use nvml_wrapper::error::NvmlError;

pub(crate) struct NvmlSource {
    nvml: Nvml,
    count: u32,
}

impl NvmlSource {
    pub fn init() -> Result<Self, String> {
        let nvml = Nvml::init().map_err(|e| e.to_string())?;
        let count = nvml.device_count().map_err(|e| e.to_string())?;
        Ok(Self { nvml, count })
    }

    pub fn device_count(&self) -> u32 {
        self.count
    }

    pub fn inventory(&self) -> Vec<GpuInfo> {
        let driver = self.nvml.sys_driver_version().ok();
        let cuda = self.nvml.sys_cuda_driver_version().ok().map(|v| {
            // NVML encodes as 1000*major + 10*minor (e.g. 12080 → "12.8").
            format!("{}.{}", v / 1000, (v % 1000) / 10)
        });
        (0..self.count)
            .filter_map(|i| {
                let d = match self.nvml.device_by_index(i) {
                    Ok(d) => d,
                    Err(e) => {
                        tracing::warn!(index = i, error = %e, "NVML device enumeration failed");
                        return None;
                    }
                };
                let threshold = |t| d.temperature_threshold(t).ok().map(|v| v as f32);
                Some(GpuInfo {
                    index: i,
                    uuid: d.uuid().unwrap_or_else(|_| format!("nvml-index-{i}")),
                    name: d.name().unwrap_or_else(|_| "NVIDIA GPU".into()),
                    vendor: GpuVendor::Nvidia,
                    vram_total_bytes: d.memory_info().map(|m| m.total).unwrap_or(0),
                    compute_capability: d.cuda_compute_capability().ok().map(|c| {
                        ComputeCapability {
                            major: c.major as u32,
                            minor: c.minor as u32,
                        }
                    }),
                    driver_version: driver.clone(),
                    cuda_driver_version: cuda.clone(),
                    pci_bus_id: d.pci_info().ok().map(|p| p.bus_id),
                    power_limit_w: d.enforced_power_limit().ok().map(|mw| mw as f32 / 1000.0),
                    thermal_limits: GpuThermalLimits {
                        slowdown_c: threshold(TemperatureThreshold::Slowdown),
                        shutdown_c: threshold(TemperatureThreshold::Shutdown),
                        target_c: None,
                        max_operating_c: threshold(TemperatureThreshold::GpuMax),
                    },
                    max_graphics_clock_mhz: d.max_clock_info(Clock::Graphics).ok(),
                    max_memory_clock_mhz: d.max_clock_info(Clock::Memory).ok(),
                    fan_count: d.num_fans().ok(),
                })
            })
            .collect()
    }

    pub fn sample(&self) -> Vec<GpuSample> {
        (0..self.count)
            .map(|i| {
                let d = match self.nvml.device_by_index(i) {
                    Ok(d) => d,
                    Err(e) => {
                        return GpuSample {
                            index: i,
                            error: Some(describe(&e)),
                            ..Default::default()
                        };
                    }
                };
                let uuid = d.uuid().unwrap_or_else(|_| format!("nvml-index-{i}"));
                // A lost GPU fails every query; detect it once via temperature.
                let temp = d.temperature(TemperatureSensor::Gpu);
                if let Err(e @ NvmlError::GpuLost) = &temp {
                    return GpuSample {
                        index: i,
                        uuid,
                        error: Some(describe(e)),
                        ..Default::default()
                    };
                }
                let mem = d.memory_info().ok();
                let util = d.utilization_rates().ok();
                let power_limit_w = d.enforced_power_limit().ok().map(|mw| mw as f32 / 1000.0);
                let power_w = plausible_power(
                    d.power_usage().ok().map(|mw| mw as f32 / 1000.0),
                    power_limit_w,
                );
                let fans = d.num_fans().unwrap_or(0);
                GpuSample {
                    index: i,
                    uuid,
                    utilization_pct: util.as_ref().map(|u| u.gpu),
                    memory_utilization_pct: util.as_ref().map(|u| u.memory),
                    vram_used_bytes: mem.as_ref().map(|m| m.used),
                    vram_total_bytes: mem.as_ref().map(|m| m.total),
                    temperature_c: temp.ok().map(|t| t as f32),
                    graphics_clock_mhz: d.clock_info(Clock::Graphics).ok(),
                    sm_clock_mhz: d.clock_info(Clock::SM).ok(),
                    memory_clock_mhz: d.clock_info(Clock::Memory).ok(),
                    power_w,
                    power_limit_w,
                    fan_pct: if fans > 0 { d.fan_speed(0).ok() } else { None },
                    pstate: d
                        .performance_state()
                        .ok()
                        .and_then(|p| pstate_number(&format!("{p:?}"))),
                    throttle_reasons: d
                        .current_throttle_reasons()
                        .map(map_reasons)
                        .unwrap_or_default(),
                    error: None,
                }
            })
            .collect()
    }
}

/// Some laptop drivers report nonsense board power (590 W against an 80 W limit was seen
/// on an RTX 4060 Laptop GPU): a reading far above the enforced limit is dropped.
fn plausible_power(power_w: Option<f32>, limit_w: Option<f32>) -> Option<f32> {
    let p = power_w?;
    let max = limit_w
        .filter(|l| *l > 0.0)
        .map_or(1000.0, |l| l * 1.5 + 5.0);
    (p.is_finite() && p >= 0.0 && p <= max).then_some(p)
}

fn describe(e: &NvmlError) -> String {
    match e {
        NvmlError::GpuLost => "GPU lost (fell off the bus or driver reset)".into(),
        other => other.to_string(),
    }
}

/// `PerformanceState::Zero` → 0 … `Fifteen` → 15. Parsed from the Debug name so the
/// mapping does not depend on enum layout.
fn pstate_number(debug: &str) -> Option<u32> {
    const NAMES: [&str; 16] = [
        "Zero", "One", "Two", "Three", "Four", "Five", "Six", "Seven", "Eight", "Nine", "Ten",
        "Eleven", "Twelve", "Thirteen", "Fourteen", "Fifteen",
    ];
    NAMES.iter().position(|n| *n == debug).map(|p| p as u32)
}

fn map_reasons(r: ThrottleReasons) -> Vec<GpuThrottleReason> {
    let table = [
        (ThrottleReasons::GPU_IDLE, GpuThrottleReason::GpuIdle),
        (
            ThrottleReasons::APPLICATIONS_CLOCKS_SETTING,
            GpuThrottleReason::ApplicationsClocksSetting,
        ),
        (ThrottleReasons::SW_POWER_CAP, GpuThrottleReason::SwPowerCap),
        (ThrottleReasons::HW_SLOWDOWN, GpuThrottleReason::HwSlowdown),
        (ThrottleReasons::SYNC_BOOST, GpuThrottleReason::SyncBoost),
        (
            ThrottleReasons::SW_THERMAL_SLOWDOWN,
            GpuThrottleReason::SwThermalSlowdown,
        ),
        (
            ThrottleReasons::HW_THERMAL_SLOWDOWN,
            GpuThrottleReason::HwThermalSlowdown,
        ),
        (
            ThrottleReasons::HW_POWER_BRAKE_SLOWDOWN,
            GpuThrottleReason::HwPowerBrakeSlowdown,
        ),
        (
            ThrottleReasons::DISPLAY_CLOCK_SETTING,
            GpuThrottleReason::DisplayClockSetting,
        ),
    ];
    table
        .iter()
        .filter(|(bit, _)| r.contains(*bit))
        .map(|(_, v)| *v)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pstate_parse() {
        assert_eq!(pstate_number("Zero"), Some(0));
        assert_eq!(pstate_number("Eight"), Some(8));
        assert_eq!(pstate_number("Unknown"), None);
    }
}

#[cfg(test)]
mod power_tests {
    use super::plausible_power;

    #[test]
    fn implausible_board_power_is_dropped() {
        assert_eq!(plausible_power(Some(590.0), Some(80.0)), None);
        assert_eq!(plausible_power(Some(42.5), Some(80.0)), Some(42.5));
        assert_eq!(plausible_power(Some(3.3), None), Some(3.3));
        assert_eq!(plausible_power(Some(f32::NAN), Some(80.0)), None);
        assert_eq!(plausible_power(None, Some(80.0)), None);
    }
}
