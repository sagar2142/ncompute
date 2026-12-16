//! Shared agent state. Readers (API handlers) take short `parking_lot` locks; the telemetry
//! thread is the only writer of telemetry fields.

use crate::config::AgentConfig;
use crate::db::Db;
use chrono::{DateTime, Utc};
use nc_core::hardware::{HardwareInventory, TelemetrySample};
use nc_core::health::{HealthAction, HealthReport, Severity};
use nc_core::policy::SharingPolicy;
use nc_core::resources::CapacityView;
use nc_identity::DeviceIdentity;
use nc_resources::{ResourceLedger, Utilization};
use nc_telemetry::SampleOverride;
use parking_lot::{Mutex, RwLock};
use serde::Serialize;
use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

#[derive(Debug, Clone, Serialize)]
pub struct Notification {
    pub at: DateTime<Utc>,
    pub severity: Severity,
    pub message: String,
}

#[derive(Debug, Default, Clone)]
pub struct ControlState {
    pub url: Option<String>,
    /// Pinned TLS key (fingerprint prefix) of a control plane without a public certificate.
    pub pin: Option<Vec<u8>>,
    pub account_email: Option<String>,
    /// The signed-in account's name.
    pub display_name: Option<String>,
    pub session_token: Option<String>,
    /// The control plane ended the session (expired, signed out elsewhere, password
    /// changed); the owner signs in again.
    pub session_expired: bool,
    pub device_id: Option<nc_core::DeviceId>,
    pub device_token: Option<String>,
    pub device_token_expires: Option<DateTime<Utc>>,
    pub connected: bool,
    pub last_heartbeat_at: Option<DateTime<Utc>>,
    pub last_error: Option<String>,
}

#[derive(Debug)]
pub struct Live {
    pub sample: TelemetrySample,
    pub health: HealthReport,
    pub capacity: CapacityView,
}

pub struct AppState {
    pub config: AgentConfig,
    pub started_at: DateTime<Utc>,
    pub api_token: String,
    pub identity: Arc<DeviceIdentity>,
    pub db: Db,
    /// QUIC peer fabric; started once the device is registered (needs its DeviceId).
    pub fabric: RwLock<Option<Arc<nc_transport::Fabric>>>,
    /// Display names of current peers (from the control plane).
    pub peer_names: RwLock<std::collections::HashMap<nc_core::DeviceId, String>>,
    pub inventory: RwLock<HardwareInventory>,
    pub live: RwLock<Option<Live>>,
    pub history: RwLock<VecDeque<TelemetrySample>>,
    pub policy: RwLock<SharingPolicy>,
    pub cpu_worker: bool,
    pub policy_update: tokio::sync::Mutex<()>,
    pub ledger: Mutex<ResourceLedger>,
    pub utilization: RwLock<Utilization>,
    pub notifications: RwLock<VecDeque<Notification>>,
    pub control: RwLock<ControlState>,
    /// Serialize changes to the Ncompute account session independently of local group setup.
    pub account_connection: tokio::sync::Mutex<()>,
    pub host: crate::host::Host,
    pub fault_injection_enabled: bool,
    pub telemetry_override: Mutex<Option<SampleOverride>>,
    pub shutdown: AtomicBool,
    /// Sandboxed execution of granted work (Phase 3).
    pub executor: crate::executor::Executor,
    /// Content-addressed store for checkpoints and artifacts.
    pub cas: Arc<nc_cas::Cas>,
    /// Maps the dataset transport's SHA-256 checksums to local CAS chunk identities.
    pub dataset_chunks: Mutex<std::collections::HashMap<String, nc_core::Hash32>>,
    /// Owner's upload cap, shared by everything the transfer server sends.
    pub upload: Arc<nc_transfer::UploadLimiter>,
    /// Checkpoint store housekeeping: retention list, drops to report, last pass.
    pub store: Mutex<crate::storage::StoreState>,
    /// Package environments and large objects on the engine's disk (ADR-0033, ADR-0035).
    pub environments: crate::environments::Environments,
    /// Pinned and verified peer keys (defence against a compromised control plane).
    pub trust: Mutex<crate::trust::Trust>,
    /// Runtime handle, so the telemetry thread can start async work (drains).
    pub runtime: tokio::runtime::Handle,
    /// Send a heartbeat now (e.g. a temperature trend predicts a critical state).
    pub heartbeat_now: tokio::sync::Notify,
    /// LAN discovery of group hosts (ADR-0025).
    pub discovery: crate::discovery::Discovery,
    /// Wakes the discovery loop after the owner changes the announcement setting.
    pub discovery_changed: tokio::sync::Notify,
    /// The group's backup host copy, when this computer is the backup host (ADR-0027).
    pub backup_host: crate::backup_host::BackupHost,
    /// Test only: peers are reached exclusively through the relay.
    pub force_relay: bool,
    /// NAT traversal state: server-reflexive address, per-peer outage and relay attempts.
    pub reach: Mutex<crate::peers::Reach>,
    /// The Ncompute engine (ADR-0017), when this agent manages one.
    pub engine: Option<Arc<nc_engine::ManagedEngine>>,
    /// The owner removed the engine: do not start it again until asked.
    pub engine_paused: AtomicBool,
    pub engine_wake: tokio::sync::Notify,
    /// Standard job images: pinned list, exports for peers, transfers from peers.
    pub images: crate::images::Images,
    /// Service jobs: local ports forwarded to services, and access answers (`tunnel`).
    pub tunnels: crate::tunnel::Tunnels,
    /// `POST /v1/agent/shutdown`.
    pub shutdown_requested: tokio::sync::Notify,
}

pub type Shared = Arc<AppState>;

const MAX_NOTIFICATIONS: usize = 200;

impl AppState {
    pub fn notify(&self, severity: Severity, message: impl Into<String>) {
        let n = Notification {
            at: Utc::now(),
            severity,
            message: message.into(),
        };
        match severity {
            Severity::Critical => tracing::error!(message = %n.message, "health"),
            Severity::Warning => tracing::warn!(message = %n.message, "health"),
            Severity::Info => tracing::info!(message = %n.message, "health"),
        }
        let mut q = self.notifications.write();
        q.push_back(n);
        while q.len() > MAX_NOTIFICATIONS {
            q.pop_front();
        }
    }

    /// Handle actions emitted by the health engine. CRITICAL stops every workload on this
    /// device immediately (hardware safety beats throughput); the jobs are re-placed
    /// elsewhere by the control plane. Migration evaluation arrives with Phase 8/11.
    pub fn apply_health_actions(self: &Arc<Self>, actions: &[HealthAction]) {
        for a in actions {
            match a {
                HealthAction::Notify { severity, message } => {
                    self.notify(*severity, message.clone())
                }
                HealthAction::StopWorkloads { subsystem, reason } => {
                    // Stop now; save progress first only where a checkpoint is known to fit
                    // in a few seconds. Never start a transfer from a critical device.
                    let stopped = crate::executor::drain(
                        self,
                        self.executor.local_jobs(),
                        &format!("hardware health: {reason}"),
                        crate::executor::CRITICAL_DRAIN,
                        true,
                    );
                    self.db.audit_blocking(
                        "health.stop_workloads",
                        serde_json::json!({ "subsystem": subsystem.to_string(), "reason": reason, "stopped": stopped }),
                    );
                }
                HealthAction::EvaluateMigration { subsystem, urgency } => {
                    // The control plane's rebalancer decides; make sure it sees this now.
                    tracing::info!(%subsystem, ?urgency, "health engine requests migration evaluation");
                    self.heartbeat_now.notify_one();
                }
                HealthAction::EvaluateCheckpoint { subsystem } => {
                    tracing::info!(%subsystem, "health engine requests checkpoint evaluation");
                }
                HealthAction::ReduceConcurrency { by } => {
                    tracing::info!(by, "health engine requests reduced concurrency");
                }
            }
        }
    }
}
