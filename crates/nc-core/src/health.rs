//! Hardware health vocabulary. The engine that produces these lives in `nc-health`.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::fmt;

/// Health state of a subsystem or device.
///
/// Ordering is by *urgency*: `Critical` is the maximum, so `max()` over subsystems yields
/// the state that needs attention first. `Unavailable` sorts above `Throttling` because
/// unknown is treated more conservatively than a known, managed throttle.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum HealthState {
    Healthy,
    Warm,
    Throttling,
    Unavailable,
    Critical,
}

impl HealthState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Healthy => "HEALTHY",
            Self::Warm => "WARM",
            Self::Throttling => "THROTTLING",
            Self::Unavailable => "UNAVAILABLE",
            Self::Critical => "CRITICAL",
        }
    }

    /// Whether the scheduler may place *any* new work on a subsystem in this state.
    pub fn admits_new_work(self) -> bool {
        matches!(self, Self::Healthy | Self::Warm)
    }
}

impl fmt::Display for HealthState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// How much we trust the signals behind a health verdict.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Confidence {
    None,
    Low,
    Medium,
    High,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Subsystem {
    Cpu,
    Gpu { index: u32, uuid: String },
    Memory,
    Power,
    Agent,
}

impl fmt::Display for Subsystem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Cpu => f.write_str("cpu"),
            Self::Gpu { index, .. } => write!(f, "gpu{index}"),
            Self::Memory => f.write_str("memory"),
            Self::Power => f.write_str("power"),
            Self::Agent => f.write_str("agent"),
        }
    }
}

/// Effective thermal thresholds in °C after combining hardware limits and owner caps.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct EffectiveThermalLimits {
    pub warm_c: f32,
    pub throttling_c: f32,
    pub critical_c: f32,
    /// Where the thresholds came from.
    pub basis: LimitBasis,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LimitBasis {
    /// Reported by the hardware (NVML thresholds, hwmon crit/max).
    Hardware,
    /// Hardware limits tightened by the owner's sharing-policy cap.
    HardwareAndOwner,
    /// Hardware reported nothing; conservative class default (low confidence).
    ConservativeDefault,
    /// Conservative default tightened by owner cap.
    DefaultAndOwner,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SubsystemHealth {
    pub subsystem: Subsystem,
    pub state: HealthState,
    pub confidence: Confidence,
    /// The raw (pre-hysteresis) level for the latest sample. Useful for debugging flapping.
    pub raw_state: HealthState,
    pub since: DateTime<Utc>,
    pub reasons: Vec<String>,
    /// Primary metric (temperature °C, memory %, battery %) for display.
    pub metric: Option<f32>,
    pub limits: Option<EffectiveThermalLimits>,
    /// Linear-trend estimate of seconds until the critical threshold, if rising.
    pub seconds_to_critical: Option<f32>,
}

/// What the device may accept right now. Produced by the health engine; enforced by the
/// resource ledger and the scheduler.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AdmissionPolicy {
    pub allow_new_work: bool,
    /// Fraction (0..=1) of the owner's contribution that may be reserved.
    pub max_fraction_of_contribution: f32,
    /// Only accept jobs that support checkpointing.
    pub only_checkpointable: bool,
    /// Only accept jobs whose estimated runtime is below this bound.
    pub max_new_job_minutes: Option<u32>,
    /// Number of concurrent task slots to shed.
    pub concurrency_reduction: u32,
    /// GPU indices that must not receive new work.
    pub blocked_gpus: Vec<u32>,
}

impl AdmissionPolicy {
    /// Under `only_checkpointable`, whether `spec` is still admitted: it can move (a migratable
    /// checkpoint adapter) or is expected to finish within `max_new_job_minutes`. The agent
    /// applies this to a grant, and placement to the policy the agent reports, so they agree.
    pub fn admits_job(&self, spec: &crate::job::JobSpec) -> bool {
        !self.only_checkpointable
            || spec.checkpoint.adapter.is_migratable()
            || matches!(
                (self.max_new_job_minutes, spec.estimate.reference_runtime_s),
                (Some(max), Some(est)) if est <= u64::from(max) * 60
            )
    }

    pub fn closed() -> Self {
        Self {
            allow_new_work: false,
            max_fraction_of_contribution: 0.0,
            only_checkpointable: true,
            max_new_job_minutes: Some(0),
            concurrency_reduction: u32::MAX,
            blocked_gpus: Vec::new(),
        }
    }
}

/// Actions the health engine recommends; the agent's supervisor executes them.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum HealthAction {
    Notify {
        severity: Severity,
        message: String,
    },
    ReduceConcurrency {
        by: u32,
    },
    EvaluateCheckpoint {
        subsystem: Subsystem,
    },
    EvaluateMigration {
        subsystem: Subsystem,
        urgency: Urgency,
    },
    StopWorkloads {
        subsystem: Subsystem,
        reason: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Severity {
    Info,
    Warning,
    Critical,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Urgency {
    /// Migrate if beneficial.
    Opportunistic,
    /// Migrate soon; trend predicts a critical state.
    Soon,
}

/// Compact per-subsystem health carried in heartbeats. Input to the control plane's
/// rebalancer (sustained throttling, predicted critical) and to thermal-aware placement
/// (headroom to the critical threshold). See `06-scheduling.md` §4.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SubsystemDigest {
    /// `cpu`, `gpu0`, `memory`, `power`, `agent`.
    pub subsystem: String,
    pub state: HealthState,
    /// When the (hysteresis-filtered) state was entered.
    pub since: DateTime<Utc>,
    /// Primary metric (°C for thermal subsystems).
    pub metric: Option<f32>,
    /// Effective critical threshold in °C, when thermal limits apply.
    pub critical_c: Option<f32>,
    pub seconds_to_critical: Option<f32>,
    /// Why it is in this state, so the group can see it too.
    #[serde(default)]
    pub reason: Option<String>,
}

impl SubsystemDigest {
    /// °C between the current temperature and the critical threshold, if both are known.
    pub fn headroom_c(&self) -> Option<f32> {
        Some(self.critical_c? - self.metric?)
    }
}

impl From<&SubsystemHealth> for SubsystemDigest {
    fn from(h: &SubsystemHealth) -> Self {
        Self {
            subsystem: h.subsystem.to_string(),
            state: h.state,
            since: h.since,
            metric: h.metric,
            critical_c: h.limits.map(|l| l.critical_c),
            seconds_to_critical: h.seconds_to_critical,
            reason: h.reasons.first().cloned(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HealthReport {
    pub at: DateTime<Utc>,
    pub overall: HealthState,
    pub overall_confidence: Confidence,
    pub subsystems: Vec<SubsystemHealth>,
    pub admission: AdmissionPolicy,
    pub actions: Vec<HealthAction>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn critical_is_most_urgent() {
        let worst = [
            HealthState::Warm,
            HealthState::Critical,
            HealthState::Unavailable,
        ]
        .into_iter()
        .max()
        .unwrap();
        assert_eq!(worst, HealthState::Critical);
        assert!(HealthState::Unavailable > HealthState::Throttling);
    }

    #[test]
    fn serde_uses_spec_names() {
        assert_eq!(
            serde_json::to_string(&HealthState::Throttling).unwrap(),
            "\"THROTTLING\""
        );
    }
}
