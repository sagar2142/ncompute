//! Threshold derivation: hardware limits first, then owner caps, then conservative defaults.

use nc_core::hardware::GpuThermalLimits;
use nc_core::health::{EffectiveThermalLimits, HealthState, LimitBasis};

/// Conservative defaults used when the hardware reports no limits (confidence: low).
pub const DEFAULT_GPU: (f32, f32, f32) = (75.0, 85.0, 92.0);
/// CPU defaults for sensors without a reported `crit` value (e.g. ACPI thermal zones, which
/// may be board or skin sensors rather than the die).
pub const DEFAULT_CPU: (f32, f32, f32) = (85.0, 92.0, 98.0);

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Thresholds {
    pub warm: f32,
    pub throttling: f32,
    pub critical: f32,
    pub basis: LimitBasis,
}

impl Thresholds {
    pub fn level(&self, t: f32) -> HealthState {
        if t >= self.critical {
            HealthState::Critical
        } else if t >= self.throttling {
            HealthState::Throttling
        } else if t >= self.warm {
            HealthState::Warm
        } else {
            HealthState::Healthy
        }
    }

    pub fn view(&self) -> EffectiveThermalLimits {
        EffectiveThermalLimits {
            warm_c: self.warm,
            throttling_c: self.throttling,
            critical_c: self.critical,
            basis: self.basis,
        }
    }

    pub fn is_hardware_based(&self) -> bool {
        matches!(
            self.basis,
            LimitBasis::Hardware | LimitBasis::HardwareAndOwner
        )
    }

    fn with_owner_cap(mut self, cap: Option<f32>) -> Self {
        if let Some(c) = cap {
            let before = self;
            self.throttling = self.throttling.min(c);
            self.warm = self.warm.min(c - 8.0);
            self.critical = self.critical.min(c + 5.0);
            if self != before {
                self.basis = match self.basis {
                    LimitBasis::Hardware | LimitBasis::HardwareAndOwner => {
                        LimitBasis::HardwareAndOwner
                    }
                    _ => LimitBasis::DefaultAndOwner,
                };
            }
        }
        self.enforce_order()
    }

    /// Guarantee `warm < throttling < critical` (owner caps can squeeze them together).
    fn enforce_order(mut self) -> Self {
        if self.throttling >= self.critical {
            self.throttling = self.critical - 1.0;
        }
        if self.warm >= self.throttling {
            self.warm = self.throttling - 1.0;
        }
        self
    }
}

pub fn gpu_thresholds(hw: &GpuThermalLimits, owner_cap: Option<f32>) -> Thresholds {
    let s = hw.slowdown_c;
    let d = hw.shutdown_c;
    let critical = match (s, d) {
        (Some(s), Some(d)) => Some((s - 2.0).min(d - 5.0)),
        (Some(s), None) => Some(s - 2.0),
        (None, Some(d)) => Some(d - 5.0),
        (None, None) => None,
    };
    let throttling = hw.target_c.or(s.map(|s| s - 10.0)).or(d.map(|d| d - 13.0));
    let base = match (critical, throttling) {
        (Some(c), Some(t)) => Thresholds {
            warm: t - 10.0,
            throttling: t,
            critical: c,
            basis: LimitBasis::Hardware,
        },
        // A target temperature alone does not tell us where danger starts: keep the
        // conservative critical bound but use the hardware's own throttle point.
        (None, Some(t)) => Thresholds {
            warm: t - 10.0,
            throttling: t,
            critical: DEFAULT_GPU.2.max(t + 5.0),
            basis: LimitBasis::Hardware,
        },
        _ => Thresholds {
            warm: DEFAULT_GPU.0,
            throttling: DEFAULT_GPU.1,
            critical: DEFAULT_GPU.2,
            basis: LimitBasis::ConservativeDefault,
        },
    };
    base.enforce_order().with_owner_cap(owner_cap)
}

/// CPU thresholds from a hardware `crit` value (hwmon) when present.
pub fn cpu_thresholds(crit_c: Option<f32>, owner_cap: Option<f32>) -> Thresholds {
    let base = match crit_c {
        Some(c) => Thresholds {
            warm: c - 20.0,
            throttling: c - 8.0,
            critical: c - 3.0,
            basis: LimitBasis::Hardware,
        },
        None => Thresholds {
            warm: DEFAULT_CPU.0,
            throttling: DEFAULT_CPU.1,
            critical: DEFAULT_CPU.2,
            basis: LimitBasis::ConservativeDefault,
        },
    };
    base.enforce_order().with_owner_cap(owner_cap)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rtx3050_laptop_measured_limits() {
        // Values read from nvidia-smi on Device A (2026-11-21).
        let hw = GpuThermalLimits {
            slowdown_c: Some(97.0),
            shutdown_c: Some(100.0),
            target_c: Some(87.0),
            max_operating_c: Some(105.0),
        };
        let t = gpu_thresholds(&hw, None);
        assert_eq!((t.warm, t.throttling, t.critical), (77.0, 87.0, 95.0));
        assert_eq!(t.basis, LimitBasis::Hardware);
    }

    #[test]
    fn owner_cap_tightens_and_keeps_order() {
        let hw = GpuThermalLimits {
            slowdown_c: Some(97.0),
            shutdown_c: Some(100.0),
            target_c: Some(87.0),
            max_operating_c: None,
        };
        let t = gpu_thresholds(&hw, Some(70.0));
        assert_eq!((t.warm, t.throttling, t.critical), (62.0, 70.0, 75.0));
        assert_eq!(t.basis, LimitBasis::HardwareAndOwner);
        // A cap above hardware limits changes nothing.
        let t = gpu_thresholds(&hw, Some(120.0));
        assert_eq!(t.basis, LimitBasis::Hardware);
    }

    #[test]
    fn missing_limits_fall_back_conservatively() {
        let t = gpu_thresholds(&GpuThermalLimits::default(), None);
        assert_eq!(t.basis, LimitBasis::ConservativeDefault);
        assert!(t.warm < t.throttling && t.throttling < t.critical);
    }

    #[test]
    fn cpu_crit_based() {
        let t = cpu_thresholds(Some(100.0), None);
        assert_eq!((t.warm, t.throttling, t.critical), (80.0, 92.0, 97.0));
    }
}
