//! Jobs, execution modes and checkpoint declarations.

use crate::ids::{DeviceId, Hash32};
use crate::resources::ResourceRequest;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fmt;

/// The names of Ncompute's own job environments. They come with the app, from the group's
/// computers or from the release page, never from a registry: the name is not ours there.
pub const STANDARD_IMAGES: &str = "ncompute/";
pub const PYTORCH_CUDA_IMAGE: &str = "ncompute/worker-pytorch:2.14.1-cu130";
/// JavaScript jobs: Node.js LTS with the Python supervisor (deploy/docker/worker-node).
pub const NODE_IMAGE: &str = "ncompute/worker-node:26";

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

/// What a job row is (Phase 5: DISTRIBUTED map jobs).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum JobKind {
    /// An ordinary job: placed, leased and executed on one device.
    #[default]
    Single,
    /// A DISTRIBUTED job: never placed itself; it runs as `partitions` partition jobs (and
    /// an optional reduce job) and aggregates their results.
    Group,
    /// One partition of a group: an ordinary job with `NC_PARTITION` / `NC_PARTITIONS`.
    Partition,
    /// The group's reduce stage: an ordinary job whose input is every partition's result.
    Reduce,
}

impl JobKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Single => "single",
            Self::Group => "group",
            Self::Partition => "partition",
            Self::Reduce => "reduce",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "single" => Self::Single,
            "group" => Self::Group,
            "partition" => Self::Partition,
            "reduce" => Self::Reduce,
            _ => return None,
        })
    }
}

/// Most partitions one DISTRIBUTED job may have.
pub const MAX_PARTITIONS: u32 = 256;

/// A named object another job of the room published (Phase 12, distributed object
/// memory). It is fetched peer-to-peer from its holders and mounted read-only at
/// `/nc/in/objects/<name>` before the workload starts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ObjectInput {
    /// The job (or DISTRIBUTED group) that published it.
    pub scope: crate::ids::JobId,
    pub name: String,
}

/// Object names: 1–64 of `a-z 0-9 . _ -`, starting with a letter or digit.
pub fn valid_object_name(n: &str) -> bool {
    !n.is_empty()
        && n.len() <= 64
        && n.as_bytes()[0].is_ascii_alphanumeric()
        && n.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"._-".contains(&b))
}

/// Most object inputs one job may declare.
pub const MAX_OBJECT_INPUTS: usize = 64;
/// Experiment tracking: most metric names one job may record, and points per name.
pub const MAX_METRIC_NAMES: usize = 64;
pub const MAX_METRIC_POINTS: usize = 10_000;
/// Most metrics in one `ncompute.metric(...)` call.
pub const MAX_METRICS_PER_EVENT: usize = 32;

/// Metric names: 1–64 of `A-Z a-z 0-9 _ . / -`, starting with a letter or digit
/// (`loss`, `val/accuracy`, `lr.group-0`).
pub fn valid_metric_name(n: &str) -> bool {
    !n.is_empty()
        && n.len() <= 64
        && n.as_bytes()[0].is_ascii_alphanumeric()
        && n.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_./-".contains(&b))
}

/// Most jobs one job may run after (`JobSpec::after`).
pub const MAX_AFTER: usize = 32;
/// Directory under `/nc/in` with the results of the jobs a job runs after,
/// `after/<job id>.json`; its agent fetches them when the job starts.
pub const AFTER_DIR: &str = "after";
/// Inline file holding every partition's result for the reduce stage.
pub const PARTIALS_FILE: &str = "partials.json";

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
    /// Hard constraint: run only on these devices, every stage of a split job included
    /// (still subject to every safety filter). Empty: any device.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub only_devices: Vec<DeviceId>,
    /// Hard constraint: run only on computers with this processor type, as they report it
    /// ("x86_64", "aarch64"). The job that installs packages uses it: what it installs works
    /// only on computers of its own type (ADR-0029).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub arch: Option<String>,
}

/// Most devices a job may be limited to (`PlacementHints::only_devices`).
pub const MAX_ONLY_DEVICES: usize = 256;

/// Total size limit for inline input files (`JobSpec::inline_files`).
pub const MAX_INLINE_BYTES: usize = 256 * 1024;
/// Entry scripts a project may name: the worker's supervisor runs `.py` in Python and the
/// JavaScript ones in Node.js (the Node worker image).
const ENTRY_EXTENSIONS: &[&str] = &[".py", ".js", ".mjs", ".cjs"];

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

/// How urgently a job runs when the group's computers are busy (fair sharing, ADR-0028).
///
/// Waiting jobs are placed highest priority first; within one priority, the jobs of the member
/// using the least of the group's computers go first. A job that has waited may pause running
/// jobs of a lower priority that save checkpoints: they save one, stop, and resume from it later.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, Default,
)]
#[serde(rename_all = "snake_case")]
pub enum Priority {
    /// Runs on spare capacity and gives way to other work.
    Low,
    #[default]
    Normal,
    /// Goes ahead of other work. Only the group's owner and admins submit it.
    High,
}

impl Priority {
    pub fn is_normal(&self) -> bool {
        *self == Self::Normal
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Low => "low",
            Self::Normal => "normal",
            Self::High => "high",
        }
    }

    /// The stored spec's `priority` (absent: normal).
    pub fn parse(s: Option<&str>) -> Self {
        match s {
            Some("low") => Self::Low,
            Some("high") => Self::High,
            _ => Self::Normal,
        }
    }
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
    /// For DISTRIBUTED map jobs: number of independent partitions (2..=256). Each runs as
    /// its own job with `NC_PARTITION` (0-based) and `NC_PARTITIONS` set.
    pub partitions: Option<u32>,
    /// Automatic split: a DISTRIBUTED job with no `partitions` lets the control plane choose
    /// 1..=this many from the group's computers when it is submitted (`06-scheduling.md` §3:
    /// split into k only if that is estimated to finish in under 0.8 × the time on one
    /// computer). Needs `estimate.reference_runtime_s`. The stored job has `partitions` set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_partitions: Option<u32>,
    /// With `partitions`: run a reduce stage after every partition succeeded. It gets the
    /// partition results as `/nc/in/partials.json` (a JSON array, in partition order) and
    /// `NC_REDUCE=1`; its result becomes the job's result.
    #[serde(default)]
    pub reduce: bool,
    /// Objects published by other jobs of the room, mounted at `/nc/in/objects/<name>`
    /// (Phase 12). The job is placed only once all of them exist.
    #[serde(default)]
    pub objects: Vec<ObjectInput>,
    /// Small inputs shipped inside the spec (relative path under `/nc/in` → UTF-8 content),
    /// e.g. the entry script. Large inputs use content-addressed `inputs`.
    #[serde(default)]
    pub inline_files: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<crate::workspace::Project>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan: Option<crate::workspace::JobPlan>,
    #[serde(default)]
    pub collect_outputs: bool,
    /// Fair sharing (see [`Priority`]). Stages of a split job have their job's priority.
    #[serde(default, skip_serializing_if = "Priority::is_normal")]
    pub priority: Priority,
    /// Packages the job needs (ADR-0029): installed once per group, image and package list,
    /// shared peer-to-peer and mounted read-only (`/nc/in/env` on `PYTHONPATH`, or
    /// `/nc/in/node_modules`). The job is placed once they are installed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub packages: Option<crate::environment::Packages>,
    /// Set by the control plane only, on the job that installs an environment: it may reach
    /// the package registry (owner `allow_package_installs`) and publishes object `env`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub installs: Option<crate::environment::EnvironmentKind>,
    /// Pipelines: jobs of the group this one runs after. It is placed only once every one of
    /// them succeeded, and gets their results as `/nc/in/after/<job id>.json`. If one fails or
    /// is cancelled, this job fails without running (and so do the jobs that run after it).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub after: Vec<crate::ids::JobId>,
    /// Service jobs: the workload serves a TCP port (a notebook, a model, a web app) and runs
    /// until it is stopped. Members reach it through their own computer's agent, which
    /// forwards a local port over the peer fabric to the sandbox (it has no network).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub service: Option<ServiceSpec>,
    /// Several computers on one training (ADR-0037): the job others may help, or a job that
    /// helps one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub team: Option<TeamSpec>,
}

/// A job that several computers work on. It runs on one of them and needs none of the others.
/// Helper jobs of the same member run on other computers, each with its own copy of the inputs,
/// and may come and go: the agent that runs one connects its workload to the helped job's, over
/// the peer fabric, wherever that runs. Neither sandbox gets a network for it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct TeamSpec {
    /// The port the workload listens on inside its sandbox, on 127.0.0.1 (1024–65535). Both
    /// sides listen; the helper's agent connects them.
    pub port: u16,
    /// The job this one helps. `None`: this is the job that is helped.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub helps: Option<crate::ids::JobId>,
}

/// What a service job serves, and to whom.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServiceSpec {
    /// The port the workload listens on inside its sandbox, on 127.0.0.1 (1024–65535: the
    /// workload runs unprivileged).
    pub port: u16,
    #[serde(default)]
    pub share: ServiceShare,
}

/// Who may connect to a service.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ServiceShare {
    /// Only the computers of the account that started it (a notebook: it runs your code).
    #[default]
    Me,
    /// Every member of the group (a shared model).
    Group,
}

impl ServiceShare {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Me => "me",
            Self::Group => "group",
        }
    }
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
        if let Some(arch) = &self.placement.arch
            && !matches!(arch.as_str(), "x86_64" | "aarch64")
        {
            return Err(
                "The processor type must be \"x86_64\" (Intel, AMD) or \"aarch64\" (ARM).".into(),
            );
        }
        let only = &self.placement.only_devices;
        if only.len() > MAX_ONLY_DEVICES {
            return Err(format!(
                "A job can be limited to at most {MAX_ONLY_DEVICES} computers."
            ));
        }
        if let Some(pin) = self.placement.pin_device
            && !only.is_empty()
            && !only.contains(&pin)
        {
            return Err("The pinned computer must be one of the job's computers.".into());
        }
        let total: usize = self.inline_files.values().map(String::len).sum();
        if total > MAX_INLINE_BYTES {
            return Err(format!(
                "inline files total {total} B exceed {MAX_INLINE_BYTES} B"
            ));
        }
        crate::workspace::validate_paths(self.inline_files.keys().map(String::as_str))?;
        if let Some(project) = &self.project {
            if let Some(entry) = &project.entry {
                crate::workspace::validate_path(entry)?;
                if !ENTRY_EXTENSIONS.iter().any(|ext| entry.ends_with(ext)) {
                    return Err(
                        "Select a Python (.py) or JavaScript (.js, .mjs, .cjs) entry script."
                            .into(),
                    );
                }
            }
            if self.inline_files.keys().any(|path| {
                path.split('/')
                    .next()
                    .is_some_and(|p| p.eq_ignore_ascii_case("project"))
            }) {
                return Err("The project directory is reserved for the project snapshot.".into());
            }
        }
        if self.max_retries > 10 {
            return Err("max_retries must be ≤ 10".into());
        }
        if let Some(plan) = &self.plan
            && (self.partitions != Some(plan.count()?) || self.reduce)
        {
            return Err("A batch or sweep needs one partition per item or trial.".into());
        }
        let auto = self.max_partitions.is_some();
        if let Some(max) = self.max_partitions {
            if !(2..=MAX_PARTITIONS).contains(&max) {
                return Err(format!("max_partitions must be 2..={MAX_PARTITIONS}"));
            }
            if self.mode != ExecutionMode::Distributed || self.plan.is_some() {
                return Err(
                    "Automatic splitting is for DISTRIBUTED jobs, not batches or sweeps.".into(),
                );
            }
            if self.estimate.reference_runtime_s.is_none() {
                return Err(
                    "Automatic splitting needs the job's expected time on one computer.".into(),
                );
            }
            if self.partitions.is_some_and(|k| k > max) {
                return Err("partitions exceed max_partitions".into());
            }
        }
        match self.partitions {
            // A batch or sweep of one, or an automatic split that chose not to split.
            Some(1) if self.plan.is_some() || auto => {}
            Some(p) if !(2..=MAX_PARTITIONS).contains(&p) => {
                return Err(format!("partitions must be 2..={MAX_PARTITIONS}"));
            }
            None if auto => {}
            None if self.mode == ExecutionMode::Distributed => {
                return Err("DISTRIBUTED jobs need partitions (2 or more)".into());
            }
            None if self.reduce => return Err("reduce needs partitions".into()),
            _ => {}
        }
        if self.partitions.is_some() && self.mode == ExecutionMode::Local {
            return Err("a partitioned job cannot be LOCAL".into());
        }
        if self.objects.len() > MAX_OBJECT_INPUTS {
            return Err(format!("at most {MAX_OBJECT_INPUTS} object inputs"));
        }
        let mut seen = std::collections::HashSet::new();
        for o in &self.objects {
            if !valid_object_name(&o.name) {
                return Err(format!(
                    "object name {:?} must be 1–64 of a-z 0-9 . _ -",
                    o.name
                ));
            }
            if !seen.insert(&o.name) {
                return Err(format!(
                    "object {:?} is listed twice (inputs are mounted by name)",
                    o.name
                ));
            }
        }
        if self.after.len() > MAX_AFTER {
            return Err(format!(
                "A job can run after at most {MAX_AFTER} other jobs."
            ));
        }
        let mut earlier = std::collections::HashSet::new();
        if !self.after.iter().all(|j| earlier.insert(j)) {
            return Err("A job is listed twice in `after`.".into());
        }
        if self
            .inline_files
            .keys()
            .any(|p| p.split('/').next() == Some(AFTER_DIR))
        {
            return Err(format!(
                "The {AFTER_DIR} directory is reserved for the results of earlier steps."
            ));
        }
        if let Some(svc) = &self.service {
            if svc.port < 1024 {
                return Err("A service listens on a port from 1024 to 65535.".into());
            }
            if self.partitions.is_some() || self.max_partitions.is_some() || self.plan.is_some() {
                return Err(
                    "A service runs as one job: it cannot be split, batched or swept.".into(),
                );
            }
            if self.installs.is_some() {
                return Err("A job that installs packages is not a service.".into());
            }
        }
        if let Some(team) = &self.team {
            if team.port < 1024 {
                return Err("A team's jobs listen on a port from 1024 to 65535.".into());
            }
            if self.partitions.is_some()
                || self.max_partitions.is_some()
                || self.plan.is_some()
                || self.service.is_some()
                || self.installs.is_some()
            {
                return Err(
                    "A job with helpers runs as one job: it is not split, batched, swept or a service."
                        .into(),
                );
            }
        }
        if let Some(p) = &self.packages {
            p.validate()?;
            if p.kind == crate::environment::EnvironmentKind::Node && self.image != NODE_IMAGE {
                return Err(format!(
                    "Node.js packages need the Node.js environment ({NODE_IMAGE})."
                ));
            }
            if self.installs.is_some() {
                return Err("A job that installs packages lists none itself.".into());
            }
        }
        Ok(())
    }

    /// The job one partition (or the reduce stage) runs: same image, command, resources and
    /// checkpointing, its own name and environment, placed like an ordinary job.
    pub fn stage(&self, kind: JobKind, partition: u32) -> JobSpec {
        let k = self.partitions.unwrap_or(1);
        let mut s = self.clone();
        s.partitions = None;
        s.max_partitions = None;
        s.reduce = false;
        s.plan = None;
        if s.mode == ExecutionMode::Distributed {
            s.mode = ExecutionMode::Auto;
        }
        s.env.insert("NC_PARTITIONS".into(), k.to_string());
        let suffix = if kind == JobKind::Reduce {
            " [reduce]".to_owned()
        } else {
            format!(" [{}/{k}]", partition + 1)
        };
        let mut end = self.name.len().min(120 - suffix.len());
        while !self.name.is_char_boundary(end) {
            end -= 1;
        }
        s.name = format!("{}{suffix}", &self.name[..end]);
        match kind {
            JobKind::Reduce => {
                s.env.insert("NC_REDUCE".into(), "1".into());
            }
            _ => {
                s.env.insert("NC_PARTITION".into(), partition.to_string());
                if let Some(plan) = &self.plan {
                    s.env
                        .insert(plan.environment().into(), plan.item(partition).to_string());
                }
            }
        }
        s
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
            reduce: false,
            objects: vec![],
            inline_files: BTreeMap::from([("main.py".to_string(), "print(1)".to_string())]),
            project: None,
            plan: None,
            max_partitions: None,
            collect_outputs: false,
            priority: Priority::Normal,
            packages: None,
            installs: None,
            after: vec![],
            service: None,
            team: None,
        };
        assert!(spec.validate().is_ok());
        for bad in [
            "../x",
            "/etc/passwd",
            "a/../../b",
            "a\\b",
            "",
            "after/x.json",
        ] {
            spec.inline_files = BTreeMap::from([(bad.to_string(), String::new())]);
            assert!(spec.validate().is_err(), "{bad:?} accepted");
        }
    }

    #[test]
    fn steps_run_after_a_bounded_set_of_distinct_jobs() {
        let mut spec: JobSpec = serde_json::from_value(serde_json::json!({
            "name": "s", "image": "img", "command": [], "env": {},
            "resources": { "cpu_millicores": 1000, "memory_bytes": 67108864u64, "storage_bytes": 0, "gpu": null },
            "checkpoint": { "adapter": "none", "interval_seconds": null, "replicas": 1 }, "inputs": [],
            "mode": "AUTO", "placement": { "prefer_device": null, "avoid_devices": [], "pin_device": null },
            "estimate": { "class": "c", "reference_runtime_s": null, "work_units": null, "long_running": false },
            "max_retries": 1, "network": false, "partitions": null, "inline_files": {}
        }))
        .unwrap();
        assert!(spec.after.is_empty(), "older clients omit it");
        assert!(!serde_json::to_string(&spec).unwrap().contains("after"));
        let a = crate::ids::JobId(uuid::Uuid::new_v4());
        spec.after = vec![a];
        assert!(spec.validate().is_ok());
        assert_eq!(
            spec.stage(JobKind::Partition, 0).after,
            vec![a],
            "stages wait too"
        );
        spec.after = vec![a, a];
        assert!(spec.validate().is_err(), "twice");
        spec.after = (0..=MAX_AFTER)
            .map(|_| crate::ids::JobId(uuid::Uuid::new_v4()))
            .collect();
        assert!(spec.validate().is_err(), "too many");
    }

    #[test]
    fn services_serve_an_unprivileged_port_as_one_job() {
        let mut spec: JobSpec = serde_json::from_value(serde_json::json!({
            "name": "s", "image": "img", "command": [], "env": {},
            "resources": { "cpu_millicores": 1000, "memory_bytes": 67108864u64, "storage_bytes": 0, "gpu": null },
            "checkpoint": { "adapter": "none", "interval_seconds": null, "replicas": 1 }, "inputs": [],
            "mode": "AUTO", "placement": { "prefer_device": null, "avoid_devices": [], "pin_device": null },
            "estimate": { "class": "c", "reference_runtime_s": null, "work_units": null, "long_running": false },
            "max_retries": 1, "network": false, "partitions": null, "inline_files": {},
            "service": { "port": 8888 }
        }))
        .unwrap();
        let svc = spec.service.unwrap();
        assert_eq!(
            svc.share,
            ServiceShare::Me,
            "only your own computers by default"
        );
        assert!(spec.validate().is_ok());
        spec.service = Some(ServiceSpec {
            port: 80,
            share: ServiceShare::Group,
        });
        assert!(spec.validate().is_err(), "privileged port");
        spec.service = Some(svc);
        spec.partitions = Some(2);
        spec.mode = ExecutionMode::Distributed;
        assert!(spec.validate().is_err(), "split");
    }

    #[test]
    fn a_training_is_one_job_and_its_helpers_are_others() {
        let mut spec: JobSpec = serde_json::from_value(serde_json::json!({
            "name": "t", "image": "img", "command": [], "env": {},
            "resources": { "cpu_millicores": 1000, "memory_bytes": 67108864u64, "storage_bytes": 0, "gpu": null },
            "checkpoint": { "adapter": "none", "interval_seconds": null, "replicas": 1 }, "inputs": [],
            "mode": "AUTO", "placement": { "prefer_device": null, "avoid_devices": [], "pin_device": null },
            "estimate": { "class": "c", "reference_runtime_s": null, "work_units": null, "long_running": false },
            "max_retries": 1, "network": false, "partitions": null, "inline_files": {}
        }))
        .unwrap();
        assert!(spec.team.is_none(), "older clients omit it");
        assert!(!serde_json::to_string(&spec).unwrap().contains("team"));
        let team = |port| Some(TeamSpec { port, helps: None });
        spec.team = team(8790);
        assert!(spec.validate().is_ok());
        assert!(!serde_json::to_string(&spec).unwrap().contains("helps"));
        spec.team = team(80);
        assert!(spec.validate().is_err(), "privileged port");
        spec.team = team(8790);
        spec.partitions = Some(2);
        spec.mode = ExecutionMode::Distributed;
        assert!(spec.validate().is_err(), "split");
        spec.partitions = None;
        spec.mode = ExecutionMode::Auto;
        spec.service = Some(ServiceSpec {
            port: 8888,
            share: ServiceShare::Me,
        });
        assert!(spec.validate().is_err(), "a service");
    }

    #[test]
    fn chosen_computers_are_bounded_and_include_the_pinned_one() {
        let mut spec: JobSpec = serde_json::from_value(serde_json::json!({
            "name": "p", "image": "img", "command": [], "env": {},
            "resources": { "cpu_millicores": 1000, "memory_bytes": 67108864u64, "storage_bytes": 0, "gpu": null },
            "checkpoint": { "adapter": "none", "interval_seconds": null, "replicas": 1 }, "inputs": [],
            "mode": "AUTO", "placement": { "prefer_device": null, "avoid_devices": [], "pin_device": null },
            "estimate": { "class": "c", "reference_runtime_s": null, "work_units": null, "long_running": false },
            "max_retries": 1, "network": false, "partitions": null, "inline_files": {}
        }))
        .unwrap();
        assert!(
            spec.placement.only_devices.is_empty(),
            "older clients omit it"
        );
        let a = DeviceId(uuid::Uuid::new_v4());
        let b = DeviceId(uuid::Uuid::new_v4());
        spec.placement.only_devices = vec![a, b];
        assert!(spec.validate().is_ok());
        // Every piece of a split job, and its reduce stage, keeps the same computers.
        for kind in [JobKind::Partition, JobKind::Reduce] {
            assert_eq!(spec.stage(kind, 0).placement.only_devices, vec![a, b]);
        }
        spec.placement.pin_device = Some(b);
        assert!(spec.validate().is_ok());
        spec.placement.pin_device = Some(DeviceId(uuid::Uuid::new_v4()));
        assert!(spec.validate().is_err());
        spec.placement.pin_device = None;
        spec.placement.only_devices = (0..=MAX_ONLY_DEVICES)
            .map(|_| DeviceId(uuid::Uuid::new_v4()))
            .collect();
        assert!(spec.validate().is_err());
    }

    #[test]
    fn project_entries_are_python_or_javascript() {
        let mut spec: JobSpec = serde_json::from_value(serde_json::json!({
            "name": "p", "image": "img", "command": [], "env": {},
            "resources": { "cpu_millicores": 1000, "memory_bytes": 67108864u64, "storage_bytes": 0, "gpu": null },
            "checkpoint": { "adapter": "none", "interval_seconds": null, "replicas": 1 }, "inputs": [],
            "mode": "AUTO", "placement": { "prefer_device": null, "avoid_devices": [], "pin_device": null },
            "estimate": { "class": "c", "reference_runtime_s": null, "work_units": null, "long_running": false },
            "max_retries": 1, "network": false, "partitions": null, "inline_files": {}
        }))
        .unwrap();
        for ok in ["main.py", "src/index.js", "tool.mjs", "legacy.cjs"] {
            spec.project = Some(crate::workspace::Project {
                snapshot: None,
                entry: Some(ok.into()),
            });
            assert!(spec.validate().is_ok(), "{ok}");
        }
        for bad in ["run.sh", "main.ts", "README.md", "../main.py"] {
            spec.project = Some(crate::workspace::Project {
                snapshot: None,
                entry: Some(bad.into()),
            });
            assert!(spec.validate().is_err(), "{bad} accepted");
        }
    }

    #[test]
    fn automatic_splits_validate_before_and_after_the_choice() {
        let mut spec: JobSpec = serde_json::from_value(serde_json::json!({
            "name": "auto", "image": "img", "command": [], "env": {},
            "resources": { "cpu_millicores": 1000, "memory_bytes": 67108864u64, "storage_bytes": 0, "gpu": null },
            "checkpoint": { "adapter": "none", "interval_seconds": null, "replicas": 1 }, "inputs": [],
            "mode": "DISTRIBUTED", "placement": { "prefer_device": null, "avoid_devices": [], "pin_device": null },
            "estimate": { "class": "c", "reference_runtime_s": 120, "work_units": null, "long_running": false },
            "max_retries": 1, "network": false, "partitions": null, "max_partitions": 8, "reduce": true,
            "inline_files": {}
        }))
        .unwrap();
        assert!(spec.validate().is_ok(), "as submitted: no partitions yet");
        for k in [1, 2, 8] {
            spec.partitions = Some(k);
            assert!(spec.validate().is_ok(), "chosen {k}");
        }
        spec.partitions = Some(9);
        assert!(spec.validate().is_err(), "more than the maximum");
        spec.partitions = None;

        let stage = spec.stage(JobKind::Partition, 0);
        assert_eq!(stage.max_partitions, None, "a partition is an ordinary job");
        assert!(stage.validate().is_ok());

        let mut no_time = spec.clone();
        no_time.estimate.reference_runtime_s = None;
        assert!(no_time.validate().unwrap_err().contains("expected time"));
        let mut not_distributed = spec.clone();
        not_distributed.mode = ExecutionMode::Auto;
        assert!(not_distributed.validate().is_err());
        for bad in [0, 1, MAX_PARTITIONS + 1] {
            let mut s = spec.clone();
            s.max_partitions = Some(bad);
            assert!(s.validate().is_err(), "max {bad}");
        }
        // Older clients never send it, and it is not written back for them.
        spec.max_partitions = None;
        spec.partitions = Some(2);
        assert!(
            !serde_json::to_string(&spec)
                .unwrap()
                .contains("max_partitions")
        );
    }

    #[test]
    fn partitioned_jobs_validate_and_split_into_stages() {
        let mut spec: JobSpec = serde_json::from_value(serde_json::json!({
            "name": "squares", "image": "img", "command": [], "env": {},
            "resources": { "cpu_millicores": 1000, "memory_bytes": 67108864u64, "storage_bytes": 0, "gpu": null },
            "checkpoint": { "adapter": "none", "interval_seconds": null, "replicas": 1 }, "inputs": [],
            "mode": "DISTRIBUTED", "placement": { "prefer_device": null, "avoid_devices": [], "pin_device": null },
            "estimate": { "class": "c", "reference_runtime_s": null, "work_units": null, "long_running": false },
            "max_retries": 1, "network": false, "partitions": 4, "inline_files": {}
        }))
        .unwrap();
        assert!(!spec.reduce, "older clients omit reduce");
        assert!(spec.validate().is_ok());
        let p = spec.stage(JobKind::Partition, 2);
        assert_eq!(p.name, "squares [3/4]");
        assert_eq!((p.partitions, p.mode), (None, ExecutionMode::Auto));
        assert_eq!(p.env["NC_PARTITION"], "2");
        assert_eq!(p.env["NC_PARTITIONS"], "4");
        let r = spec.stage(JobKind::Reduce, 0);
        assert_eq!(r.env["NC_REDUCE"], "1");
        assert!(!r.env.contains_key("NC_PARTITION"));
        for bad in [Some(1), Some(MAX_PARTITIONS + 1), None] {
            spec.partitions = bad;
            assert!(spec.validate().is_err(), "{bad:?}");
        }
        spec.mode = ExecutionMode::Auto;
        spec.reduce = true;
        assert!(spec.validate().is_err(), "reduce without partitions");
        assert_eq!(JobKind::parse("reduce"), Some(JobKind::Reduce));
    }

    #[test]
    fn metric_names_are_plain() {
        for ok in ["loss", "val/accuracy", "lr.group-0", "Top5"] {
            assert!(valid_metric_name(ok), "{ok}");
        }
        for bad in ["", "/x", "a b", "a\u{e9}", &"x".repeat(65)] {
            assert!(!valid_metric_name(bad), "{bad:?}");
        }
    }

    #[test]
    fn object_names_are_plain() {
        for ok in ["part-0", "a", "model.v2", "x_y"] {
            assert!(valid_object_name(ok), "{ok}");
        }
        for bad in ["", "-a", "A", "a/b", "..", "a b", &"x".repeat(65)] {
            assert!(!valid_object_name(bad), "{bad:?}");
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
