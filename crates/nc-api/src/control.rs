//! Control API (agent ↔ control plane).

use chrono::{DateTime, Utc};
use nc_core::hardware::HardwareInventory;
use nc_core::health::{Confidence, HealthState};
use nc_core::policy::SharingPolicy;
use nc_core::resources::CapacityView;
use nc_core::{AccountId, DeviceId, RoomId};
use serde::{Deserialize, Serialize};

// ---------------------------------------------------------------- accounts

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RegisterAccountRequest {
    pub email: String,
    pub password: String,
    pub display_name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LoginRequest {
    pub email: String,
    pub password: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionResponse {
    pub account_id: AccountId,
    pub email: String,
    pub display_name: String,
    /// Opaque bearer token. The server stores only its hash.
    pub token: String,
    pub expires_at: DateTime<Utc>,
}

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

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeviceTokenResponse {
    pub token: String,
    pub expires_at: DateTime<Utc>,
}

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
}

/// A peer the device may connect to over the QUIC fabric.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeerView {
    pub device_id: DeviceId,
    pub name: String,
    /// Hex SHA-256 SPKI fingerprint to pin (ADR-0005).
    pub fingerprint: String,
    /// `ip:port` QUIC candidates the peer reported in its last heartbeat.
    pub candidates: Vec<String>,
}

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
