//! Fault-injection overrides for controlled tests (test strategy §fault injection).
//!
//! Hardware is never physically stressed to test thermal policy. Instead, specific fields
//! of a real sample are overridden, and every overridden field is recorded in
//! `TelemetrySample::simulated_fields` so the UI and logs label the data SIMULATED.

use nc_core::hardware::{GpuThrottleReason, TelemetrySample};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SampleOverride {
    pub cpu_utilization_pct: Option<f32>,
    pub cpu_temperature_c: Option<f32>,
    pub cpu_performance_limit_pct: Option<f32>,
    pub cpu_passive_limit_pct: Option<f32>,
    pub memory_available_bytes: Option<u64>,
    pub gpu_temperature_c: Option<f32>,
    pub gpu_throttle_reasons: Option<Vec<GpuThrottleReason>>,
    pub gpu_error: Option<String>,
    pub on_ac: Option<bool>,
    pub battery_pct: Option<u8>,
    pub sampler_lag_ms: Option<f32>,
}

impl SampleOverride {
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    pub fn apply(&self, s: &mut TelemetrySample) {
        let mut fields: Vec<&str> = Vec::new();
        if let Some(v) = self.cpu_utilization_pct {
            s.cpu.utilization_pct = v;
            fields.push("cpu.utilization_pct");
        }
        if let Some(v) = self.cpu_temperature_c {
            s.cpu.temperature_c = Some(v);
            s.cpu.temperature_source = Some("SIMULATED".into());
            fields.push("cpu.temperature_c");
        }
        if let Some(v) = self.cpu_performance_limit_pct {
            s.cpu.performance_limit_pct = Some(v);
            fields.push("cpu.performance_limit_pct");
        }
        if let Some(v) = self.cpu_passive_limit_pct {
            for z in &mut s.thermal_zones {
                z.passive_limit_pct = Some(v);
            }
            if s.thermal_zones.is_empty() {
                s.thermal_zones.push(nc_core::hardware::ThermalZoneSample {
                    name: "SIMULATED".into(),
                    temperature_c: s.cpu.temperature_c.unwrap_or(0.0),
                    passive_limit_pct: Some(v),
                });
            }
            fields.push("thermal_zones.passive_limit_pct");
        }
        if let Some(v) = self.memory_available_bytes {
            s.memory.available_bytes = v.min(s.memory.total_bytes);
            s.memory.used_bytes = s.memory.total_bytes - s.memory.available_bytes;
            fields.push("memory.available_bytes");
        }
        for g in &mut s.gpus {
            if let Some(v) = self.gpu_temperature_c {
                g.temperature_c = Some(v);
            }
            if let Some(r) = &self.gpu_throttle_reasons {
                g.throttle_reasons = r.clone();
            }
            if let Some(e) = &self.gpu_error {
                g.error = Some(e.clone());
            }
        }
        if self.gpu_temperature_c.is_some() {
            fields.push("gpus.temperature_c");
        }
        if self.gpu_throttle_reasons.is_some() {
            fields.push("gpus.throttle_reasons");
        }
        if self.gpu_error.is_some() {
            fields.push("gpus.error");
        }
        if let Some(v) = self.on_ac {
            s.power.on_ac = Some(v);
            fields.push("power.on_ac");
        }
        if let Some(v) = self.battery_pct {
            s.power.battery_pct = Some(v);
            s.power.battery_present = true;
            fields.push("power.battery_pct");
        }
        if let Some(v) = self.sampler_lag_ms {
            s.sampler_lag_ms = v;
            fields.push("sampler_lag_ms");
        }
        s.simulated_fields
            .extend(fields.into_iter().map(String::from));
    }
}
