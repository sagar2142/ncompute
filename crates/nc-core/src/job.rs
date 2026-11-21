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
    /// Soft preference: chosen if eligible.
    pub prefer_device: Option<DeviceId>,
    pub avoid_devices: Vec<DeviceId>,
    /// Hard constraint: run only on this device (still subject to every safety filter).
    #[serde(default)]
    pub pin_device: Option<DeviceId>,
}

/// Total size limit for inline input files (`JobSpec::inline_files`).
pub const MAX_INLINE_BYTES: usize = 256 * 1024;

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
    /// Small inputs shipped inside the spec (relative path under `/nc/in` → UTF-8 content),
    /// e.g. the entry script. Large inputs use content-addressed `inputs`.
    #[serde(default)]
    pub inline_files: BTreeMap<String, String>,
}

impl JobSpec {
    pub fn requires_gpu(&self) -> bool {
        self.resources.gpu.is_some()
    }

    /// Structural validation independent of any device.
    pub fn validate(&self) -> Result<(), String> {
        if self.name.trim().is_empty() || self.name.len() > 120 {
            return Err("name must be 1–120 characters".into());
        }
        if self.image.trim().is_empty() {
            return Err("image is required".into());
        }
        if self.resources.cpu_millicores == 0 || self.resources.memory_bytes < 32 * 1024 * 1024 {
            return Err("requests must include cpu > 0 and memory ≥ 32 MiB".into());
        }
        let total: usize = self.inline_files.values().map(String::len).sum();
        if total > MAX_INLINE_BYTES {
            return Err(format!(
                "inline files total {total} B exceed {MAX_INLINE_BYTES} B"
            ));
        }
        for path in self.inline_files.keys() {
            let ok = !path.is_empty()
                && !path.starts_with('/')
                && !path.contains('\\')
                && path
                    .split('/')
                    .all(|seg| !seg.is_empty() && seg != "." && seg != "..");
            if !ok {
                return Err(format!(
                    "inline file path {path:?} must be a plain relative path"
                ));
            }
        }
        if self.max_retries > 10 {
            return Err("max_retries must be ≤ 10".into());
        }
        Ok(())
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
    fn inline_paths_cannot_escape_inputs() {
        let mut spec = JobSpec {
            name: "j".into(),
            image: "img".into(),
            command: vec![],
            env: BTreeMap::new(),
            resources: ResourceRequest {
                cpu_millicores: 1000,
                memory_bytes: 64 << 20,
                ..Default::default()
            },
            checkpoint: CheckpointSpec::default(),
            inputs: vec![],
            mode: ExecutionMode::Auto,
            placement: PlacementHints::default(),
            estimate: WorkEstimate::default(),
            max_retries: 1,
            network: false,
            partitions: None,
            inline_files: BTreeMap::from([("main.py".to_string(), "print(1)".to_string())]),
        };
        assert!(spec.validate().is_ok());
        for bad in ["../x", "/etc/passwd", "a/../../b", "a\\b", ""] {
            spec.inline_files = BTreeMap::from([(bad.to_string(), String::new())]);
            assert!(spec.validate().is_err(), "{bad:?} accepted");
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
