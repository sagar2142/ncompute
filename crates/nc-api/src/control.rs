//! Control API (agent ↔ control plane).

use chrono::{DateTime, Utc};
use nc_core::hardware::HardwareInventory;
use nc_core::health::{Confidence, HealthState, SubsystemDigest};
use nc_core::policy::SharingPolicy;
use nc_core::resources::CapacityView;
use nc_core::{AccountId, DeviceId, RoomId};
use serde::{Deserialize, Serialize};

// ---------------------------------------------------------------- accounts

#[derive(Clone, Serialize, Deserialize)]
pub struct RegisterAccountRequest {
    pub email: String,
    pub password: String,
    pub display_name: String,
}
crate::redacted_debug!(RegisterAccountRequest { email, display_name } hide { password });

#[derive(Clone, Serialize, Deserialize)]
pub struct LoginRequest {
    pub email: String,
    pub password: String,
}
crate::redacted_debug!(LoginRequest { email } hide { password });

/// Change the signed-in account's password. Other sessions of the account end.
#[derive(Clone, Serialize, Deserialize)]
pub struct ChangePasswordRequest {
    pub current_password: String,
    pub new_password: String,
}
crate::redacted_debug!(ChangePasswordRequest {  } hide { current_password, new_password });

/// Give an account that a join code created for a device (`…@devices.ncompute.invalid`)
/// a real email address, name and password.
#[derive(Clone, Serialize, Deserialize)]
pub struct ClaimAccountRequest {
    pub email: String,
    pub display_name: String,
    pub password: String,
}
crate::redacted_debug!(ClaimAccountRequest { email, display_name } hide { password });

/// Domain of the accounts that join codes created before sign-up existed (ADR-0019).
pub const DEVICE_ACCOUNT_DOMAIN: &str = "@devices.ncompute.invalid";

#[derive(Clone, Serialize, Deserialize)]
pub struct SessionResponse {
    pub account_id: AccountId,
    pub email: String,
    pub display_name: String,
    /// Opaque bearer token. The server stores only its hash.
    pub token: String,
    pub expires_at: DateTime<Utc>,
}
crate::redacted_debug!(SessionResponse { account_id, email, display_name, expires_at } hide { token });

// ---------------------------------------------------------------- devices

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RegisterDeviceRequest {
    pub name: String,
    /// Base64 (standard) DER of the device's self-signed certificate.
    pub cert_der_b64: String,
    pub agent_version: String,
    pub inventory: HardwareInventory,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RegisterDeviceResponse {
    pub device_id: DeviceId,
    pub fingerprint: String,
    /// True if this fingerprint was already registered to the same account.
    pub existing: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeviceChallengeRequest {
    pub device_id: DeviceId,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeviceChallengeResponse {
    pub challenge_id: uuid::Uuid,
    /// Base64 nonce; sign `nc_identity::challenge_message(device_id, nonce)`.
    pub nonce_b64: String,
    pub expires_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeviceAuthRequest {
    pub device_id: DeviceId,
    pub challenge_id: uuid::Uuid,
    pub signature_b64: String,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct DeviceTokenResponse {
    pub token: String,
    pub expires_at: DateTime<Utc>,
}
crate::redacted_debug!(DeviceTokenResponse { expires_at } hide { token });

/// Periodic device report. Carries summaries, never raw high-rate telemetry.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeviceHeartbeat {
    pub at: DateTime<Utc>,
    pub agent_version: String,
    pub health: HealthState,
    pub health_confidence: Confidence,
    pub capacity: CapacityView,
    pub policy: SharingPolicy,
    pub summary: TelemetrySummary,
    /// Externally reachable QUIC candidates (Phase 2).
    #[serde(default)]
    pub candidates: Vec<String>,
    /// Checkpoint manifests (hex) from the last `retain` list that this device no longer
    /// holds completely: evicted under the owner's storage cap, or lost. The control plane
    /// stops treating the device as a holder of them.
    #[serde(default)]
    pub dropped_checkpoints: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TelemetrySummary {
    pub cpu_utilization_pct: f32,
    pub cpu_temperature_c: Option<f32>,
    pub memory_used_bytes: u64,
    pub memory_total_bytes: u64,
    pub gpus: Vec<GpuSummary>,
    pub on_ac: Option<bool>,
    pub battery_pct: Option<u8>,
    pub simulated: bool,
    /// Docker engine reachable for sandboxed execution.
    #[serde(default)]
    pub sandbox_available: bool,
    #[serde(default)]
    pub job_workspaces: bool,
    #[serde(default)]
    pub dataset_streaming: bool,
    /// This agent connects a helper job to the training it helps (ADR-0037).
    #[serde(default)]
    pub teams: bool,
    /// Device-local UTC offset, for evaluating the owner's availability windows.
    #[serde(default)]
    pub utc_offset_minutes: i32,
    /// Workload images already present on the device (startup-time estimate).
    #[serde(default)]
    pub cached_images: Vec<String>,
    /// Per-subsystem health (rebalancer triggers, thermal headroom for placement).
    #[serde(default)]
    pub subsystems: Vec<SubsystemDigest>,
    /// CPU speed factor in (0, 1]: the lower of the OS performance limit and firmware passive
    /// cooling limit, divided by 100. `None` = the platform exposes neither.
    #[serde(default)]
    pub cpu_perf_factor: Option<f32>,
    /// Measured links from each connected peer to this device (Phase 9: network-aware
    /// placement and migration cost). Direction: data flowing *from* `peer` *to* this device.
    #[serde(default)]
    pub links: Vec<LinkReport>,
    /// Set while the owner's own use of the computer holds back shared work (game mode or
    /// share-only-while-away). Agents send [`nc_core::policy::OWNER_ACTIVE`] whatever the cause,
    /// and the control plane treats any value as that constant, so a device cannot put its own
    /// text in other members' views. Older agents omit it, which never blocks placement.
    #[serde(default)]
    pub owner_busy: Option<String>,
    /// This computer's app can host a group (desktop build with the group host runtime), so
    /// it can be chosen as the backup host (ADR-0027).
    #[serde(default)]
    pub can_host: bool,
    /// What this device's health admits right now, by the agent's own rule. Placement applies
    /// it so it does not grant work the device will refuse. Older agents omit it; placement
    /// then judges from the health state alone.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub admission: Option<nc_core::health::AdmissionPolicy>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LinkReport {
    pub peer: DeviceId,
    pub link: nc_core::net::LinkEstimate,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GpuSummary {
    pub index: u32,
    pub uuid: String,
    pub utilization_pct: Option<u32>,
    pub temperature_c: Option<f32>,
    pub vram_used_bytes: Option<u64>,
    pub vram_total_bytes: Option<u64>,
    pub power_w: Option<f32>,
    /// Core clock, performance state and the driver's clock-event reasons: they tell a card
    /// that is held back from one that is only idle.
    #[serde(default)]
    pub clock_mhz: Option<u32>,
    #[serde(default)]
    pub pstate: Option<u32>,
    #[serde(default)]
    pub clock_events: Vec<nc_core::hardware::GpuThrottleReason>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HeartbeatResponse {
    pub server_time: DateTime<Utc>,
    /// The control plane's view of rooms this device serves.
    pub rooms: Vec<RoomId>,
    /// Online, non-revoked devices sharing at least one room with this device. These are
    /// the only peers the agent pins and connects to.
    #[serde(default)]
    pub peers: Vec<PeerView>,
    /// STUN servers for address discovery (the relay answers STUN).
    #[serde(default)]
    pub stun: Vec<String>,
    /// Checkpoint manifests (hex) this device is a registered holder of and should keep.
    /// Anything else in its store may be garbage-collected after a grace period. `None`
    /// (an older control plane) means: collect nothing.
    #[serde(default)]
    pub retain: Option<Vec<String>>,
    /// This device is the group's backup host (ADR-0027): it keeps a current copy of the
    /// group from `GET /v1/devices/{id}/host-backup`. False from older control planes.
    #[serde(default)]
    pub host_backup: bool,
}

/// What a backup host keeps to take over hosting (ADR-0027). Served only to the designated
/// backup device, over the pinned control plane connection.
#[derive(Clone, Serialize, Deserialize)]
pub struct HostBackupArchive {
    /// The control plane's generation when this copy was made.
    pub generation: i64,
    /// PEM of the control plane's TLS key (the key members pin).
    pub tls_key: String,
    /// DER of its certificate.
    pub tls_cert: Vec<u8>,
    /// Group membership: accounts, devices, rooms, members, room devices.
    pub database: serde_json::Value,
}
crate::redacted_debug!(HostBackupArchive { generation } hide { tls_key, tls_cert, database });

/// `GET /v1/host/status` (no sign-in): which hosting generation answers at this address.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostStatus {
    pub generation: i64,
}

/// `GET /v1/host` for the host's owner.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HostView {
    pub generation: i64,
    pub backup: Option<BackupHostView>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BackupHostView {
    pub device_id: DeviceId,
    pub name: String,
    pub set_at: DateTime<Utc>,
    /// When it last copied the group; `None` until its first copy.
    pub synced_at: Option<DateTime<Utc>>,
}

/// `PUT /v1/host/backup`: choose the backup host, or `None` to have none.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SetBackupHost {
    pub device_id: Option<DeviceId>,
}

/// A peer the device may connect to over the QUIC fabric.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeerView {
    pub device_id: DeviceId,
    pub name: String,
    /// Hex SHA-256 SPKI fingerprint to pin (ADR-0005).
    pub fingerprint: String,
    /// `ip:port` QUIC candidates the peer reported in its last heartbeat (host and
    /// server-reflexive).
    pub candidates: Vec<String>,
    /// How to reach this peer through the relay when no direct path works (ADR-0014).
    #[serde(default)]
    pub relay: Option<RelayTicketView>,
}

/// A relay ticket for one peer, held by the receiving device.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RelayTicketView {
    /// Relay main address (`host:port`, UDP).
    pub addr: String,
    pub token: String,
    pub expires_at: DateTime<Utc>,
}
crate::redacted_debug!(RelayTicketView { addr, expires_at } hide { token });

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeviceView {
    pub id: DeviceId,
    pub owner_id: AccountId,
    pub owner_email: String,
    pub name: String,
    pub fingerprint: String,
    pub os: String,
    pub arch: String,
    pub agent_version: String,
    pub registered_at: DateTime<Utc>,
    pub last_seen_at: Option<DateTime<Utc>>,
    pub online: bool,
    pub revoked: bool,
    pub health: Option<HealthState>,
    pub capacity: Option<CapacityView>,
    pub summary: Option<TelemetrySummary>,
    pub inventory: Option<HardwareInventory>,
}

// ---------------------------------------------------------------- rooms

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RoomRole {
    Owner,
    Admin,
    Member,
    Viewer,
}

impl RoomRole {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Owner => "owner",
            Self::Admin => "admin",
            Self::Member => "member",
            Self::Viewer => "viewer",
        }
    }
    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "owner" => Self::Owner,
            "admin" => Self::Admin,
            "member" => Self::Member,
            "viewer" => Self::Viewer,
            _ => return None,
        })
    }
    pub fn can_submit(self) -> bool {
        matches!(self, Self::Owner | Self::Admin | Self::Member)
    }
    pub fn can_manage(self) -> bool {
        matches!(self, Self::Owner | Self::Admin)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateRoomRequest {
    pub name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RoomView {
    pub id: RoomId,
    pub name: String,
    pub owner_id: AccountId,
    pub my_role: RoomRole,
    pub created_at: DateTime<Utc>,
    pub members: Vec<RoomMemberView>,
    pub devices: Vec<DeviceView>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RoomMemberView {
    pub account_id: AccountId,
    pub email: String,
    pub display_name: String,
    pub role: RoomRole,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InviteResponse {
    pub code: String,
    pub expires_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JoinRoomRequest {
    pub code: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AttachDeviceRequest {
    pub device_id: DeviceId,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuditView {
    pub seq: i64,
    pub at: DateTime<Utc>,
    pub actor_account: Option<AccountId>,
    pub actor_device: Option<DeviceId>,
    pub action: String,
    pub target: Option<String>,
    pub detail: serde_json::Value,
    pub hash_hex: String,
}

// ---------------------------------------------------------------- jobs & leases

pub use nc_core::job::{JobSpec, JobState};
pub use nc_core::{Epoch, JobId};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SubmitJobRequest {
    pub spec: JobSpec,
    /// The submitting device (must belong to the caller). Gives LOCAL/REMOTE meaning.
    #[serde(default)]
    pub submitter_device: Option<DeviceId>,
    #[serde(default, skip_serializing_if = "crate::workspace::JobFiles::is_empty")]
    pub files: crate::workspace::JobFiles,
    #[serde(default)]
    pub request_id: Option<JobId>,
}

#[derive(Debug, Default, Deserialize)]
pub struct JobListQuery {
    pub limit: Option<i64>,
    pub before: Option<JobId>,
    /// Only jobs in the PyTorch environments that are not services (the app's Train page).
    pub pytorch: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JobHistoryItem {
    pub id: JobId,
    pub name: String,
    pub state: JobState,
    pub epoch: Epoch,
    pub device_name: Option<String>,
    pub progress: Option<JobProgress>,
    pub created_at: DateTime<Utc>,
    pub submitter_email: String,
    pub waiting_reason: Option<String>,
    pub partitions: Option<u32>,
    pub plan_kind: Option<String>,
    /// The job environment it runs in (absent from a group host older than the app).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image: Option<String>,
}

/// `GET /v1/rooms/{id}/models`: the AI models of a group.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct GroupModels {
    /// Running, waiting to start, or failed to start within the last hour; newest first.
    pub servers: Vec<ModelServer>,
    /// Downloaded models the group keeps.
    pub copies: Vec<ModelCopy>,
    /// Models taught from members' examples, and those being taught; newest first. Absent
    /// from a group host that does not know them (it would not keep them either).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub taught: Option<Vec<TaughtModel>>,
}

/// A model taught from examples (`ncompute teach`, the app's Train page): what it learned is
/// the object `adapter` of its job, used together with the model it started from.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaughtModel {
    pub name: String,
    /// The model it started from, like `Qwen/Qwen2.5-0.5B-Instruct`.
    pub base: String,
    /// The job that teaches it (or did).
    pub job: JobId,
    pub state: JobState,
    pub progress: Option<JobProgress>,
    pub waiting_reason: Option<String>,
    pub error: Option<String>,
    /// The job that downloads the model it starts from (or did).
    pub download: Option<ModelDownload>,
    /// Display name of the member who teaches it.
    pub taught_by: String,
    pub mine: bool,
    pub can_remove: bool,
    pub device_name: Option<String>,
    /// Names of the computers whose helper jobs work on it now.
    #[serde(default)]
    pub helpers: Vec<String>,
    pub created_at: DateTime<Utc>,
    pub started_at: Option<DateTime<Utc>>,
    pub finished_at: Option<DateTime<Utc>>,
    /// What it learned, once it is done.
    pub size_bytes: Option<u64>,
    /// Names of the computers that hold it.
    pub computers: Vec<String>,
    /// A running model uses it.
    pub in_use: bool,
    /// The job's report: examples, steps, scores, answers before and after.
    pub result: Option<serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelServer {
    /// The job that serves it.
    pub id: JobId,
    pub model: String,
    pub state: JobState,
    pub stopping: bool,
    pub share: nc_core::job::ServiceShare,
    /// Display name of the member who started it.
    pub started_by: String,
    pub mine: bool,
    pub can_use: bool,
    pub can_stop: bool,
    pub device_name: Option<String>,
    pub created_at: DateTime<Utc>,
    pub started_at: Option<DateTime<Utc>>,
    pub waiting_reason: Option<String>,
    pub error: Option<String>,
    /// The job that downloads it (or did).
    pub download: Option<ModelDownload>,
    pub cpu_millicores: u64,
    pub memory_bytes: u64,
    pub vram_bytes: Option<u64>,
    /// Speed of the last answer.
    pub tokens_per_second: Option<f64>,
    /// Answers given so far.
    pub answers: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelDownload {
    pub id: JobId,
    pub state: JobState,
    pub progress: Option<JobProgress>,
    pub waiting_reason: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelCopy {
    pub model: String,
    /// The job that downloaded it; its object `model` holds the files.
    pub download: JobId,
    pub revision: Option<String>,
    pub size_bytes: u64,
    /// Names of the computers that hold it.
    pub computers: Vec<String>,
    pub in_use: bool,
    pub last_used_at: Option<DateTime<Utc>>,
    /// Released after this, unless it is used again; absent while in use.
    pub kept_until: Option<DateTime<Utc>>,
    pub can_remove: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct JobProgress {
    pub fraction: f64,
    pub step: Option<u64>,
    pub message: Option<String>,
    pub at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExecutionView {
    pub epoch: Epoch,
    pub device_id: DeviceId,
    pub device_name: String,
    pub state: String,
    pub gpu_index: Option<u32>,
    pub granted_at: DateTime<Utc>,
    pub started_at: Option<DateTime<Utc>>,
    pub ended_at: Option<DateTime<Utc>>,
    pub exit: Option<serde_json::Value>,
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JobView {
    pub id: JobId,
    pub room_id: RoomId,
    pub submitter_email: String,
    pub name: String,
    pub state: JobState,
    pub epoch: Epoch,
    pub lease_holder: Option<DeviceId>,
    pub lease_holder_name: Option<String>,
    pub attempts: u32,
    pub max_retries: u32,
    pub progress: Option<JobProgress>,
    pub result: Option<serde_json::Value>,
    pub error: Option<String>,
    pub waiting_reason: Option<String>,
    pub log_tail: Vec<String>,
    pub created_at: DateTime<Utc>,
    pub started_at: Option<DateTime<Utc>>,
    pub finished_at: Option<DateTime<Utc>>,
    pub spec: JobSpec,
    /// Latest scheduler decision (filters, scores, explanation).
    pub decision: Option<serde_json::Value>,
    pub executions: Vec<ExecutionView>,
    /// Registered checkpoints, newest first (at most 10).
    #[serde(default)]
    pub checkpoints: Vec<CheckpointView>,
    #[serde(default)]
    pub migrations: Vec<MigrationView>,
    /// Phase 5: `group` (a DISTRIBUTED job), `partition` / `reduce` (its stages), `single`.
    #[serde(default)]
    pub kind: nc_core::job::JobKind,
    /// The group a partition or reduce job belongs to.
    #[serde(default)]
    pub parent_id: Option<JobId>,
    /// 0-based partition index.
    #[serde(default)]
    pub partition: Option<u32>,
    /// For a group: its stages, partitions first, in order.
    #[serde(default)]
    pub children: Vec<ChildJobView>,
    /// Objects this job (or group) published.
    #[serde(default)]
    pub objects: Vec<ObjectView>,
    /// The packages it lists, installed once for the group (ADR-0029).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub environment: Option<EnvironmentView>,
    /// Pipelines: the jobs this one runs after (`spec.after`), and the jobs that run after it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub after_steps: Vec<StepView>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub next_steps: Vec<StepView>,
    /// A service job asked to stop and keep its files, not yet stopped.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub stopping: bool,
}

/// A job of a pipeline, as listed on the jobs before and after it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StepView {
    pub id: JobId,
    pub name: String,
    pub state: JobState,
}

/// One step of a pipeline (`POST /v1/rooms/{id}/pipelines`). Steps name each other by `key`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PipelineStep {
    /// 1–40 of `a-z 0-9 _ -`, unique within the pipeline.
    pub key: String,
    pub spec: JobSpec,
    /// Keys of the steps it runs after: it gets their results in `/nc/in/after/<job id>.json`
    /// (and `NC_AFTER_<KEY>` names that file).
    #[serde(default)]
    pub after: Vec<String>,
    /// Objects other steps publish, mounted at `/nc/in/objects/<name>`. Runs after them too.
    #[serde(default)]
    pub objects: Vec<StepObject>,
    #[serde(default, skip_serializing_if = "crate::workspace::JobFiles::is_empty")]
    pub files: crate::workspace::JobFiles,
}

/// An object another step of the pipeline publishes.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StepObject {
    pub step: String,
    pub name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SubmitPipelineRequest {
    pub name: String,
    pub steps: Vec<PipelineStep>,
    #[serde(default)]
    pub submitter_device: Option<DeviceId>,
    /// Makes the submission idempotent: the same request ID submits the same jobs once.
    #[serde(default)]
    pub request_id: Option<uuid::Uuid>,
}

/// A submitted pipeline: its jobs, in the order they were submitted (each after the steps it
/// runs after).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PipelineView {
    pub name: String,
    pub steps: Vec<PipelineStepView>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PipelineStepView {
    pub key: String,
    pub job: JobView,
}

/// A device publishes a named object its workload left in `/nc/out/objects/<name>`
/// (`POST /v1/executions/{job}/{epoch}/objects`, fenced by epoch).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ObjectRegistration {
    pub name: String,
    /// Hex BLAKE3 hash of the object's manifest in the publisher's store.
    pub manifest_hash: String,
    pub size_bytes: u64,
}

/// A published object (Phase 12).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ObjectView {
    pub id: uuid::Uuid,
    /// The job (or group) it belongs to.
    pub scope: JobId,
    pub name: String,
    pub manifest_hash: String,
    pub size_bytes: u64,
    /// Devices holding it, online first.
    pub holders: Vec<DeviceId>,
    pub created_at: DateTime<Utc>,
    /// Where it is mounted under `/nc/in` when not at `objects/<name>`: a job's package
    /// environment (`env` or `node_modules`, ADR-0029).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mount: Option<String>,
}

/// A device fetched an environment for a job and keeps it (ADR-0029).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ObjectHeld {
    pub manifest_hash: String,
}

/// A job's package environment, as shown on the job (ADR-0029).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EnvironmentView {
    pub id: uuid::Uuid,
    pub kind: nc_core::environment::EnvironmentKind,
    /// "pandas, numpy and 2 more"
    pub summary: String,
    /// `ready`, `installing` or `failed`.
    pub state: String,
    /// The job that installs (or installed) it.
    pub install_job: Option<JobId>,
    pub size_bytes: Option<u64>,
    /// Computers that keep a copy.
    pub holders: u32,
    pub created_at: DateTime<Utc>,
}

/// One stage of a DISTRIBUTED job, as listed on its group.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChildJobView {
    pub id: JobId,
    pub kind: nc_core::job::JobKind,
    pub partition: Option<u32>,
    pub state: JobState,
    pub lease_holder_name: Option<String>,
    pub fraction: Option<f64>,
    pub error: Option<String>,
}

/// An execution grant delivered to a device (long-poll).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Assignment {
    pub job_id: JobId,
    pub epoch: Epoch,
    pub spec: JobSpec,
    pub gpu_index: Option<u32>,
    pub lease_ttl_ms: u64,
    /// Resume from this checkpoint instead of starting from zero (after a lost or rejected
    /// execution of a checkpointable job).
    #[serde(default)]
    pub restore: Option<RestoreSource>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ExecutionRef {
    pub job_id: JobId,
    pub epoch: Epoch,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AssignmentsResponse {
    /// New grants not yet started by the device.
    pub assignments: Vec<Assignment>,
    /// Pending commands (checkpoint, restore, resume, …), oldest first.
    #[serde(default)]
    pub commands: Vec<CommandEnvelope>,
    /// Every execution this device currently holds a valid lease for. Anything running
    /// locally that is not listed here is fenced and must be stopped.
    pub valid: Vec<ExecutionRef>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RenewRequest {
    pub progress: Option<JobProgress>,
    #[serde(default)]
    pub log_lines: Vec<String>,
    /// Experiment tracking: metrics the workload recorded since the last renewal.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub metrics: Vec<MetricPoint>,
    /// What the computer does before the program starts ("Copying model: 1.2 GB of 3.1 GB
    /// (38%)"); absent once it runs. Shown as the job's `waiting_reason`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preparing: Option<String>,
}

/// Named numbers a workload recorded at one step (`ncompute.metric(loss=0.3, step=5)`).
/// A workload that gives no step gets the next one after its previous point.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MetricPoint {
    pub step: u64,
    pub values: std::collections::BTreeMap<String, f64>,
    pub at: DateTime<Utc>,
}

/// A job's recorded metrics, for charts: every series as `[step, value]` pairs in step order
/// (thinned to at most [`MAX_SERIES_POINTS`] points, always keeping the first and last).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JobMetrics {
    pub runs: Vec<RunMetrics>,
}

/// Most points per series in a [`JobMetrics`] response.
pub const MAX_SERIES_POINTS: usize = 500;

/// The metrics of one job, or of one trial of a sweep (with its parameters).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RunMetrics {
    pub job_id: JobId,
    pub name: String,
    pub state: JobState,
    /// 0-based trial or partition, for the stages of a split job.
    pub partition: Option<u32>,
    pub series: std::collections::BTreeMap<String, Vec<(u64, f64)>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RenewResponse {
    pub lease_ttl_ms: u64,
    /// A service job was asked to stop and keep its files: signal the workload to end, and
    /// report its exit as a success (its outputs are collected, its objects published).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub stop: bool,
}

/// Whether a device may connect to a service job (asked by the device running it).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ServiceAccess {
    pub allowed: bool,
    /// The job's port and who it is shared with, when allowed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub port: Option<u16>,
}

/// The training a helper job helps, and the computer it runs on now (asked by the device that runs
/// the helper). No `holder`: it does not run at the moment.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TeamView {
    pub helps: JobId,
    pub holder: Option<DeviceId>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompleteRequest {
    pub exit_code: i64,
    pub oom_killed: bool,
    pub error: Option<String>,
    pub result: Option<serde_json::Value>,
    #[serde(default)]
    pub log_lines: Vec<String>,
    pub duration_ms: u64,
    #[serde(default, skip_serializing_if = "crate::workspace::JobFiles::is_empty")]
    pub outputs: crate::workspace::JobFiles,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_warning: Option<String>,
    /// Metrics recorded since the last renewal.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub metrics: Vec<MetricPoint>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RejectRequest {
    pub reason: String,
    /// The device cannot take the job *right now* (full, busy owner, health, sharing paused)
    /// but may later: the control plane waits a little before asking it again instead of
    /// excluding it for good. Older agents omit it (exclusion).
    #[serde(default)]
    pub retry_later: bool,
}

// ---------------------------------------------------------------- checkpoints & migration

/// Where a restoring device can fetch a registered checkpoint from.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RestoreSource {
    pub checkpoint_id: uuid::Uuid,
    pub seq: u64,
    /// Hex BLAKE3 hash of the checkpoint manifest.
    pub manifest_hash: String,
    /// Devices that hold the chunks (online first).
    pub holders: Vec<DeviceId>,
    pub state_digest: Option<String>,
}

/// Instructions delivered to a device through the assignments long-poll. Each is acked
/// (`/v1/devices/{id}/commands/{cmd}/ack`) and is idempotent.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum DeviceCommand {
    /// Take a checkpoint now. With `pause`, the workload blocks after saving until told
    /// to resume (migration) or is stopped.
    Checkpoint {
        job_id: JobId,
        epoch: Epoch,
        pause: bool,
        migration_id: Option<uuid::Uuid>,
    },
    /// Pre-warm a migration destination: start the held sandbox now; the workload sets up
    /// and waits in `restore()`. Acked once it waits. The checkpoint follows as
    /// `PrepareRestore` for the same job.
    Prewarm {
        migration_id: uuid::Uuid,
        job_id: JobId,
        target_epoch: Epoch,
        spec: Box<JobSpec>,
        /// The destination's GPU for a GPU job (chosen by the scheduler).
        #[serde(default)]
        gpu_index: Option<u32>,
    },
    /// Fetch + verify + restore a checkpoint into a held (paused) sandbox, then report ready.
    /// Fills a pre-warmed sandbox of the same job if there is one.
    PrepareRestore {
        migration_id: uuid::Uuid,
        job_id: JobId,
        target_epoch: Epoch,
        spec: Box<JobSpec>,
        source: RestoreSource,
        /// The destination's GPU for a GPU job (chosen by the scheduler).
        #[serde(default)]
        gpu_index: Option<u32>,
    },
    /// Continue execution: the source after a rolled-back migration, or the destination
    /// once it owns `epoch`.
    Resume {
        job_id: JobId,
        epoch: Epoch,
        migration_id: Option<uuid::Uuid>,
    },
    /// Discard a prepared (never-owned) restore.
    AbortPrepare {
        job_id: JobId,
        migration_id: uuid::Uuid,
    },
    /// Keep a copy of a published object near this device (`pin`).
    ReplicateObject {
        object_id: uuid::Uuid,
        manifest_hash: String,
        holders: Vec<DeviceId>,
    },
    /// Keep a copy of a checkpoint (replication for recovery from unavailable devices).
    Replicate {
        manifest_hash: String,
        from: DeviceId,
        checkpoint_id: uuid::Uuid,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CommandEnvelope {
    pub id: i64,
    pub command: DeviceCommand,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CommandAck {
    pub ok: bool,
    pub error: Option<String>,
    #[serde(default)]
    pub data: serde_json::Value,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CheckpointRegistration {
    pub seq: u64,
    pub manifest_hash: String,
    pub size_bytes: u64,
    pub new_bytes: u64,
    pub step: Option<u64>,
    pub state_digest: Option<String>,
    /// Workload-side save time and agent-side ingest time.
    pub create_ms: u64,
    pub ingest_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CheckpointView {
    pub id: uuid::Uuid,
    pub epoch: Epoch,
    pub seq: u64,
    pub manifest_hash: String,
    pub size_bytes: u64,
    pub new_bytes: u64,
    pub step: Option<u64>,
    pub state_digest: Option<String>,
    pub created_at: DateTime<Utc>,
    pub holders: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MigrateRequest {
    /// Destination; `None` = scheduler chooses (excluding the current device).
    pub dest_device: Option<DeviceId>,
    #[serde(default)]
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MigrationEventView {
    pub at: DateTime<Utc>,
    pub from_state: Option<String>,
    pub to_state: String,
    pub detail: serde_json::Value,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MigrationView {
    pub id: uuid::Uuid,
    pub job_id: JobId,
    pub job_name: String,
    pub source_device: DeviceId,
    pub source_name: String,
    pub dest_device: DeviceId,
    pub dest_name: String,
    pub from_epoch: Epoch,
    pub to_epoch: Option<Epoch>,
    pub state: String,
    pub reason: Option<String>,
    pub error: Option<String>,
    pub metrics: serde_json::Value,
    pub created_at: DateTime<Utc>,
    pub finished_at: Option<DateTime<Utc>>,
    pub events: Vec<MigrationEventView>,
    /// Started by the control plane's rebalancer rather than a person.
    #[serde(default)]
    pub automatic: bool,
}

/// One rebalancer evaluation outcome for a running job. Recorded when the outcome or its
/// reason changes, so the log shows why work moved, and why it did not.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RebalanceDecisionView {
    pub id: i64,
    pub at: DateTime<Utc>,
    pub job_id: JobId,
    pub job_name: String,
    pub source_device: DeviceId,
    pub source_name: String,
    /// `sustained_throttling`, `predicted_critical`, `low_battery`, `memory_pressure`, `imbalance`.
    pub trigger: String,
    /// `migrate` or `hold`.
    pub outcome: String,
    pub reason: String,
    pub dest_device: Option<DeviceId>,
    pub migration_id: Option<uuid::Uuid>,
    /// Cost-model inputs and outputs (seconds), with the basis of each estimate.
    pub detail: serde_json::Value,
}
