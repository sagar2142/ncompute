//! Local agent API (`127.0.0.1`, bearer token). Consumed by the desktop app.

use chrono::{DateTime, Utc};
use nc_core::hardware::{HardwareInventory, TelemetrySample};
use nc_core::health::HealthReport;
use nc_core::resources::CapacityView;
use nc_core::{DeviceId, RoomId};
use serde::{Deserialize, Serialize};

/// Written by the agent to `<data_dir>/agent.json` (user-only). The desktop reads it to
/// find the port and token. The token never reaches the web frontend.
#[derive(Clone, Serialize, Deserialize)]
pub struct AgentEndpointFile {
    pub port: u16,
    pub token: String,
    pub pid: u32,
    pub started_at: DateTime<Utc>,
    pub version: String,
}
crate::redacted_debug!(AgentEndpointFile { port, pid, started_at, version } hide { token });

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StatusResponse {
    pub agent_version: String,
    pub protocol_version: String,
    pub device_name: String,
    pub device_id: Option<DeviceId>,
    pub fingerprint: String,
    /// Where the device's private key is kept: "tpm" (in the TPM, not exportable), "dpapi"
    /// (a file encrypted for this Windows account) or "file" (readable only by this user).
    #[serde(default)]
    pub key_storage: String,
    pub started_at: DateTime<Utc>,
    pub uptime_s: u64,
    pub control_plane: ControlPlaneStatus,
    pub sandbox: SandboxStatus,
    pub fault_injection_enabled: bool,
    /// Why shared work is held back by the owner's own use of this computer right now
    /// (game mode, share-only-while-away). `None` = not held back.
    #[serde(default)]
    pub owner_busy: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ControlPlaneStatus {
    pub url: Option<String>,
    pub signed_in_as: Option<String>,
    pub registered: bool,
    pub connected: bool,
    pub last_heartbeat_at: Option<DateTime<Utc>>,
    pub last_error: Option<String>,
    /// The signed-in account's name.
    #[serde(default)]
    pub display_name: Option<String>,
    /// Signed in with an account that a join code created for this device, before sign-up
    /// existed (no real email or password yet).
    #[serde(default)]
    pub device_account: bool,
    /// The session ended on the control plane (expired, signed out elsewhere, password
    /// changed): the owner signs in again. The device stays registered.
    #[serde(default)]
    pub session_expired: bool,
    /// The account last signed in on this device (fills in the sign-in form).
    #[serde(default)]
    pub last_email: Option<String>,
    /// The Ncompute account server built into this release, if any (ADR-0022).
    #[serde(default)]
    pub account_server: Option<String>,
    /// This computer owns and runs the control plane it is connected to.
    #[serde(default)]
    pub local_host: bool,
}

/// Profile returned after the configured Ncompute server validates an account session.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConnectedAccount {
    pub email: String,
    pub display_name: String,
}

/// Sign in or create an account (ADR-0019). The group host is the one in `join_code`, or
/// the one this device used last. A join code's invite also joins its group and shares
/// this computer there with modest limits.
#[derive(Clone, Serialize, Deserialize)]
pub struct AccountAuthRequest {
    pub mode: AuthMode,
    #[serde(default)]
    pub join_code: Option<String>,
    pub email: String,
    pub password: String,
    #[serde(default)]
    pub display_name: Option<String>,
    #[serde(default)]
    pub share_gpu: bool,
}
crate::redacted_debug!(AccountAuthRequest { mode, email, display_name, share_gpu } hide { join_code, password });

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuthMode {
    Login,
    Register,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AccountAuthResponse {
    pub account_email: String,
    pub display_name: String,
    /// The group the join code's invite joined.
    pub room: Option<serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SandboxStatus {
    /// Docker Engine reachable.
    pub available: bool,
    pub engine_version: Option<String>,
    pub gpu_runtime: bool,
    pub detail: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TelemetryLatest {
    pub sample: TelemetrySample,
    pub health: HealthReport,
    pub capacity: CapacityView,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TelemetryHistory {
    /// Oldest first, bounded ring buffer.
    pub samples: Vec<TelemetrySample>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HardwareResponse {
    pub inventory: HardwareInventory,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct SignInRequest {
    pub control_plane_url: String,
    pub email: String,
    pub password: String,
    /// Create the account if it does not exist.
    #[serde(default)]
    pub create_account: bool,
    #[serde(default)]
    pub display_name: Option<String>,
    /// Hex prefix (32-64 chars) of the control plane's TLS key fingerprint, for a control
    /// plane without a public certificate (from a join code, ADR-0018).
    #[serde(default)]
    pub control_plane_pin: Option<String>,
}
crate::redacted_debug!(SignInRequest { control_plane_url, email, create_account, display_name, control_plane_pin } hide { password });

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SignInResponse {
    pub device_id: DeviceId,
    pub account_email: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EmergencyStopResponse {
    pub stopped_workloads: u32,
    pub sharing_disabled: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuditEntry {
    pub seq: i64,
    pub at: DateTime<Utc>,
    pub action: String,
    pub detail: serde_json::Value,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateRoomRequest {
    pub name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JoinRoomRequest {
    pub invite_code: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ShareDeviceRequest {
    pub room_id: RoomId,
}
