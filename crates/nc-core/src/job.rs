//! Jobs, execution modes and checkpoint declarations.

use crate::ids::{DeviceId, Hash32};
use crate::resources::ResourceRequest;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum JobState {
    Pending,
    Scheduled,
    Running,
    Checkpointing,
    Migrating,
    Succeeded,
    Failed,
    Cancelled,
    /// Lease expired without a terminal report; will be rescheduled under a new epoch.
    Lost,
}

impl JobState {
    pub fn is_terminal(self) -> bool {
        matches!(self, Self::Succeeded | Self::Failed | Self::Cancelled)
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "PENDING",
            Self::Scheduled => "SCHEDULED",
            Self::Running => "RUNNING",
            Self::Checkpointing => "CHECKPOINTING",
            Self::Migrating => "MIGRATING",
            Self::Succeeded => "SUCCEEDED",
            Self::Failed => "FAILED",
            Self::Cancelled => "CANCELLED",
            Self::Lost => "LOST",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "PENDING" => Self::Pending,
            "SCHEDULED" => Self::Scheduled,
            "RUNNING" => Self::Running,
            "CHECKPOINTING" => Self::Checkpointing,
            "MIGRATING" => Self::Migrating,
            "SUCCEEDED" => Self::Succeeded,
            "FAILED" => Self::Failed,
            "CANCELLED" => Self::Cancelled,
            "LOST" => Self::Lost,
            _ => return None,
        })
    }

    /// Allowed transitions of the job lifecycle (`docs/architecture/03-database-schema.md`).
    pub fn can_transition_to(self, next: JobState) -> bool {
        use JobState::*;
        matches!(
            (self, next),
            (Pending, Scheduled | Cancelled | Failed)
                | (Scheduled, Running | Pending | Cancelled | Failed | Lost)
                | (
                    Running,
                    Checkpointing | Migrating | Succeeded | Failed | Cancelled | Lost
                )
                | (
                    Checkpointing,
                    Running | Migrating | Failed | Cancelled | Lost
                )
                | (Migrating, Running | Failed | Cancelled | Lost)
                | (Lost, Scheduled | Failed | Cancelled)
        )
    }
}

impl fmt::Display for JobState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ExecutionMode {
    /// Scheduler chooses LOCAL, REMOTE or DISTRIBUTED.
    #[default]
    Auto,
    Local,
    Remote,
    Distributed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum CheckpointAdapterKind {
    /// Not checkpointable; a failure restarts from zero.
    #[default]
    None,
    /// Cooperative protocol (signal + /nc/ckpt directory).
    AppProtocol,
    /// PyTorch adapter from the Python SDK (built on AppProtocol).
    Pytorch,
    /// Experimental, Linux only, never selected automatically.
    Criu,
}

impl CheckpointAdapterKind {
    pub fn is_migratable(self) -> bool {
        matches!(self, Self::AppProtocol | Self::Pytorch)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CheckpointSpec {
    pub adapter: CheckpointAdapterKind,
    /// Periodic checkpoint interval; `None` = only on demand (migration, revocation).
    pub interval_seconds: Option<u32>,
    /// Number of devices that should hold each registered checkpoint.
    pub replicas: u8,
}

impl Default for CheckpointSpec {
    fn default() -> Self {
        Self {
            adapter: CheckpointAdapterKind::None,
            interval_seconds: None,
            replicas: 2,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct InputArtifact {
    pub manifest: Hash32,
    /// Path under `/nc/in` where the tree is materialized (read-only).
    pub mount: String,
    pub size_bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct PlacementHints {
    pub prefer_device: Option<DeviceId>,
    pub avoid_devices: Vec<DeviceId>,
}

/// What the submitter knows about the job's size. Used for ECT estimates.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct WorkEstimate {
    /// Workload class for throughput history, e.g. "pytorch-train", "cpu-batch".
    pub class: String,
    /// Expected runtime on a reference device, if known.
    pub reference_runtime_s: Option<u64>,
    /// Abstract work units (e.g. GFLOP); paired with device calibration.
    pub work_units: Option<f64>,
    pub long_running: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct JobSpec {
    pub name: String,
    /// Must match the device owner's image allow-list.
    pub image: String,
    pub command: Vec<String>,
    pub env: BTreeMap<String, String>,
    pub resources: ResourceRequest,
    pub checkpoint: CheckpointSpec,
    pub inputs: Vec<InputArtifact>,
    pub mode: ExecutionMode,
    pub placement: PlacementHints,
    pub estimate: WorkEstimate,
    pub max_retries: u32,
    /// Requests outbound network; requires owner `allow_network`.
    pub network: bool,
    /// For DISTRIBUTED map jobs: number of independent partitions.
    pub partitions: Option<u32>,
}

impl JobSpec {
    pub fn requires_gpu(&self) -> bool {
        self.resources.gpu.is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn terminal_states_have_no_exits() {
        for s in [JobState::Succeeded, JobState::Failed, JobState::Cancelled] {
            assert!(s.is_terminal());
            for n in [JobState::Running, JobState::Scheduled, JobState::Pending] {
                assert!(!s.can_transition_to(n), "{s} -> {n}");
            }
        }
    }

    #[test]
    fn lost_only_recovers_via_reschedule() {
        assert!(JobState::Lost.can_transition_to(JobState::Scheduled));
        assert!(!JobState::Lost.can_transition_to(JobState::Running));
    }

    #[test]
    fn state_strings_roundtrip() {
        for s in [
            JobState::Pending,
            JobState::Scheduled,
            JobState::Running,
            JobState::Checkpointing,
            JobState::Migrating,
            JobState::Succeeded,
            JobState::Failed,
            JobState::Cancelled,
            JobState::Lost,
        ] {
            assert_eq!(JobState::parse(s.as_str()), Some(s));
        }
    }
}
