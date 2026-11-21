//! Local agent API (`127.0.0.1`, bearer token). Consumed by the desktop app.

use chrono::{DateTime, Utc};
use nc_core::hardware::{HardwareInventory, TelemetrySample};
use nc_core::health::HealthReport;
use nc_core::resources::CapacityView;
use nc_core::{DeviceId, RoomId};
use serde::{Deserialize, Serialize};

/// Written by the agent to `<data_dir>/agent.json` (user-only). The desktop reads it to
/// find the port and token. The token never reaches the web frontend.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentEndpointFile {
    pub port: u16,
    pub token: String,
    pub pid: u32,
    pub started_at: DateTime<Utc>,
    pub version: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StatusResponse {
    pub agent_version: String,
    pub protocol_version: String,
    pub device_name: String,
    pub device_id: Option<DeviceId>,
    pub fingerprint: String,
    pub started_at: DateTime<Utc>,
    pub uptime_s: u64,
    pub control_plane: ControlPlaneStatus,
    pub sandbox: SandboxStatus,
    pub fault_injection_enabled: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ControlPlaneStatus {
    pub url: Option<String>,
    pub signed_in_as: Option<String>,
    pub registered: bool,
    pub connected: bool,
    pub last_heartbeat_at: Option<DateTime<Utc>>,
    pub last_error: Option<String>,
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

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SignInRequest {
    pub control_plane_url: String,
    pub email: String,
    pub password: String,
    /// Create the account if it does not exist.
    #[serde(default)]
    pub create_account: bool,
    #[serde(default)]
    pub display_name: Option<String>,
}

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
