//! Ncompute control plane library (the binary in `main.rs` is a thin wrapper, so
//! integration tests can drive the real router against a real database).

pub mod audit;
pub mod auth;
mod automations;
mod datasets;
pub mod environments;
pub mod error;
pub(crate) mod experiments;
pub mod fairshare;
pub mod group_backup;
pub(crate) mod groups;
mod host;
pub mod limits;
pub mod mirror;
pub(crate) mod models;
pub(crate) mod objects;
pub(crate) mod pipelines;
mod placement;
mod rebalance;
mod routes;
pub(crate) mod services;
mod teams;
mod updates;
mod workspaces;

use axum::Router;
use axum::routing::{get, post};
use nc_core::DeviceId;
use parking_lot::Mutex;
use sqlx::PgPool;
use std::collections::HashMap;
use std::sync::Arc;
use tokio::sync::Notify;

#[derive(Debug, Clone)]
pub struct Config {
    pub session_ttl: chrono::Duration,
    pub device_token_ttl: chrono::Duration,
    /// A device is "online" if its last heartbeat is newer than this.
    pub online_window: chrono::Duration,
    /// Execution lease duration `L` (ADR-0007). Workers renew well before expiry.
    pub lease_ttl: chrono::Duration,
    /// Extra wait after lease expiry before a job is considered LOST and re-placed.
    /// Must exceed the worker's safety margin so the old worker has already self-fenced.
    pub lease_grace: chrono::Duration,
    /// Maximum hold time of an assignment long-poll.
    pub long_poll: std::time::Duration,
    /// Background placement / reaper period.
    pub tick: std::time::Duration,
    /// A device that turned a job down for a passing reason is not asked again for that job
    /// for this long (two heartbeats: its next report shows whether it can take work).
    pub decline_backoff: chrono::Duration,
    /// Automatic migration (Phases 10–11).
    pub rebalance: RebalanceConfig,
    /// Priorities, fair order and making room for waiting jobs (ADR-0028).
    pub fair_share: fairshare::FairShareConfig,
    /// Relay for devices without a direct path (ADR-0014). `None` = no relay offered.
    pub relay: Option<RelayIssuer>,
    /// Checkpoint retention (`07-storage-and-checkpoints.md` §1.4).
    pub retention: RetentionConfig,
    /// Signed app releases offered to the group's devices (ADR-0020). `None` = none.
    pub updates_dir: Option<std::path::PathBuf>,
    /// Email of the account of the desktop computer hosting this control plane. Only that
    /// account chooses a backup host (ADR-0027). `None` (a shared deployment) = no backup host.
    pub host_owner: Option<String>,
    /// The control plane's TLS key directory, copied to the backup host (ADR-0027).
    pub host_tls_dir: Option<std::path::PathBuf>,
}

/// Which checkpoint replicas devices keep. Everything else becomes garbage on the devices.
#[derive(Debug, Clone)]
pub struct RetentionConfig {
    /// Newest checkpoints kept per job (older ones lose their replicas). At least 1.
    pub per_job: u32,
    /// Replicas of a finished job's checkpoints are released this long after it finished.
    pub linger: std::time::Duration,
    /// How often retention runs.
    pub sweep_every: std::time::Duration,
}

impl Default for RetentionConfig {
    fn default() -> Self {
        Self {
            per_job: 3,
            linger: std::time::Duration::from_secs(3600),
            sweep_every: std::time::Duration::from_secs(60),
        }
    }
}

/// The control plane signs relay tickets; the relay verifies them with the same secret.
#[derive(Clone)]
pub struct RelayIssuer {
    /// Public `host:port` of the relay (UDP), as devices must reach it.
    pub addr: String,
    pub secret: Vec<u8>,
    pub ticket_ttl: chrono::Duration,
}

impl std::fmt::Debug for RelayIssuer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RelayIssuer")
            .field("addr", &self.addr)
            .field("ticket_ttl", &self.ticket_ttl)
            .finish_non_exhaustive() // never print the secret
    }
}

/// Rebalancer settings (`06-scheduling.md` §4). Defaults follow the architecture docs;
/// tests shorten them.
#[derive(Debug, Clone)]
pub struct RebalanceConfig {
    pub enabled: bool,
    /// Evaluation period.
    pub interval: std::time::Duration,
    /// THROTTLING must last this long before it counts as a trigger.
    pub throttle_sustain: std::time::Duration,
    /// No second performance-driven migration of the same job within this window.
    pub cooldown: std::time::Duration,
    /// Performance-driven automatic migrations allowed per hour, cluster-wide:
    /// `max(budget_min_per_hour, ceil(budget_fraction × running jobs))`.
    pub budget_fraction: f64,
    pub budget_min_per_hour: u32,
}

impl Default for RebalanceConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            interval: std::time::Duration::from_secs(15),
            throttle_sustain: std::time::Duration::from_secs(60),
            cooldown: std::time::Duration::from_secs(600),
            budget_fraction: 0.2,
            budget_min_per_hour: 1,
        }
    }
}

impl Default for Config {
    fn default() -> Self {
        Self {
            session_ttl: chrono::Duration::days(14),
            device_token_ttl: chrono::Duration::hours(1),
            online_window: chrono::Duration::seconds(20),
            lease_ttl: chrono::Duration::seconds(30),
            lease_grace: chrono::Duration::seconds(10),
            long_poll: std::time::Duration::from_secs(20),
            tick: std::time::Duration::from_secs(1),
            decline_backoff: chrono::Duration::seconds(10),
            rebalance: RebalanceConfig::default(),
            fair_share: fairshare::FairShareConfig::default(),
            relay: None,
            retention: RetentionConfig::default(),
            updates_dir: None,
            host_owner: None,
            host_tls_dir: None,
        }
    }
}

/// Wakes a device's assignment long-poll when something concerns it.
#[derive(Debug, Default)]
pub struct Notifier(Mutex<HashMap<DeviceId, Arc<Notify>>>);

impl Notifier {
    pub fn handle(&self, d: DeviceId) -> Arc<Notify> {
        self.0.lock().entry(d).or_default().clone()
    }
    pub fn wake(&self, d: DeviceId) {
        self.handle(d).notify_waiters();
        self.handle(d).notify_one();
    }
}

#[derive(Debug)]
pub struct AppState {
    pub pool: PgPool,
    pub config: Config,
    pub notifier: Notifier,
    /// Sign-in and sign-up limits (ADR-0019).
    pub limits: limits::Limits,
    /// Copy of account activity to the developer's MongoDB, when configured (ADR-0021).
    pub mirror: std::sync::OnceLock<mirror::Mirror>,
}

impl AppState {
    pub fn new(pool: PgPool, config: Config) -> Arc<Self> {
        Arc::new(Self {
            pool,
            config,
            notifier: Notifier::default(),
            limits: limits::Limits::default(),
            mirror: std::sync::OnceLock::new(),
        })
    }
}

pub static MIGRATOR: sqlx::migrate::Migrator = sqlx::migrate!("./migrations");

/// Start the placement + lease-reaper loop.
pub use placement::placement_pass;

pub fn spawn_background(state: Arc<AppState>) -> tokio::task::JoinHandle<()> {
    tokio::spawn(automations::run(state.clone()));
    tokio::spawn(rebalance::run(state.clone()));
    tokio::spawn(auth::maintain(state.pool.clone()));
    tokio::spawn(placement::background(state))
}

pub fn router(state: Arc<AppState>) -> Router {
    use routes::{accounts, devices, jobs, migration, rooms};
    Router::new()
        .route("/healthz", get(|| async { "ok" }))
        .route("/v1/host/status", get(host::status))
        .route("/v1/host", get(host::get))
        .route("/v1/host/backup", axum::routing::put(host::set_backup))
        .route("/v1/devices/{id}/host-backup", get(host::device_backup))
        .route("/v1/accounts", post(accounts::register))
        .route("/v1/auth/login", post(accounts::login))
        .route("/v1/auth/logout", post(accounts::logout))
        .route("/v1/me", get(accounts::me))
        .route("/v1/updates/latest.json", get(updates::manifest))
        .route("/v1/updates/files/{name}", get(updates::file))
        .route("/v1/me/password", post(accounts::change_password))
        .route("/v1/me/claim", post(accounts::claim))
        .route("/v1/devices", get(devices::list).post(devices::register))
        .route("/v1/devices/auth/challenge", post(devices::challenge))
        .route("/v1/devices/auth/token", post(devices::token))
        .route("/v1/devices/auth/session", post(accounts::device_session))
        .route("/v1/devices/{id}/heartbeat", post(devices::heartbeat))
        .route("/v1/devices/{id}/revoke", post(devices::revoke))
        .route("/v1/devices/{id}/assignments", get(jobs::assignments))
        .route(
            "/v1/devices/{id}/commands/{cmd}/ack",
            post(migration::ack_command),
        )
        .route("/v1/rooms", get(rooms::list).post(rooms::create))
        .route("/v1/rooms/join", post(rooms::join))
        .route("/v1/rooms/{id}", get(rooms::get))
        .route("/v1/rooms/{id}/invites", post(rooms::invite))
        .route("/v1/rooms/{id}/devices", post(rooms::attach_device))
        .route(
            "/v1/rooms/{id}/members/{account_id}",
            axum::routing::delete(rooms::remove_member),
        )
        .route(
            "/v1/rooms/{id}/devices/{device_id}",
            axum::routing::delete(rooms::detach_device),
        )
        .route("/v1/rooms/{id}/jobs", get(jobs::list).post(jobs::submit))
        .route("/v1/rooms/{id}/jobs/estimate", post(jobs::estimate))
        .route(
            "/v1/rooms/{id}/pipelines",
            post(crate::pipelines::submit).layer(axum::extract::DefaultBodyLimit::max(
                nc_core::workspace::FILE_REQUEST_LIMIT,
            )),
        )
        .route(
            "/v1/rooms/{id}/automations",
            get(automations::list).post(automations::create),
        )
        .route(
            "/v1/rooms/{id}/training",
            post(automations::create_training),
        )
        .route(
            "/v1/rooms/{id}/training/{run}/resume",
            post(automations::resume_training),
        )
        .route(
            "/v1/rooms/{id}/automations/{id}/run",
            post(automations::run_now),
        )
        .route(
            "/v1/rooms/{id}/automations/{id}",
            axum::routing::delete(automations::remove),
        )
        .route(
            "/v1/rooms/{id}/datasets",
            get(datasets::list).post(datasets::create),
        )
        .route(
            "/v1/rooms/{id}/datasets/{id}",
            axum::routing::delete(datasets::remove),
        )
        .route(
            "/v1/rooms/{id}/datasets/{id}/publish",
            post(datasets::publish),
        )
        .route(
            "/v1/rooms/{id}/datasets/{id}/chunks/{hash}",
            post(datasets::upload).layer(axum::extract::DefaultBodyLimit::max(3 * 1024 * 1024)),
        )
        .route("/v1/rooms/{id}/job-history", get(jobs::history))
        .route("/v1/rooms/{id}/models", get(crate::models::list))
        .route(
            "/v1/rooms/{id}/models/{download}",
            axum::routing::delete(crate::models::remove),
        )
        .route(
            "/v1/rooms/{id}/workspace-jobs",
            post(jobs::submit).layer(axum::extract::DefaultBodyLimit::max(
                nc_core::workspace::FILE_REQUEST_LIMIT,
            )),
        )
        .route("/v1/jobs/{id}", get(jobs::get))
        .route("/v1/jobs/{id}/project-files", get(workspaces::project))
        .route(
            "/v1/jobs/{id}/project-manifest",
            get(workspaces::project_manifest),
        )
        .route(
            "/v1/jobs/{id}/project-chunks/{file}/{at}",
            get(workspaces::project_chunk),
        )
        .route(
            "/v1/jobs/{id}/project-download/{index}",
            get(workspaces::project_download),
        )
        .route("/v1/jobs/{id}/files", get(workspaces::files))
        .route(
            "/v1/jobs/{id}/files/{kind}/{index}",
            get(workspaces::download),
        )
        .route("/v1/jobs/{id}/cancel", post(jobs::cancel))
        .route("/v1/jobs/{id}/migrate", post(migration::migrate))
        .route("/v1/rooms/{id}/migrations", get(migration::room_migrations))
        .route("/v1/rooms/{id}/rebalance", get(migration::room_rebalance))
        .route(
            "/v1/executions/{job}/{epoch}/checkpoints",
            post(migration::register_checkpoint),
        )
        .route(
            "/v1/executions/{job}/{epoch}/objects",
            post(crate::objects::register),
        )
        .route("/v1/jobs/{id}/inputs", get(crate::objects::inputs))
        .route(
            "/v1/jobs/{id}/after-results",
            get(crate::pipelines::results),
        )
        .route("/v1/jobs/{id}/metrics", get(crate::experiments::metrics))
        .route("/v1/jobs/{id}/stop", post(crate::services::stop))
        .route(
            "/v1/jobs/{id}/service/peers/{device}",
            get(crate::services::access),
        )
        .route("/v1/jobs/{id}/team", get(crate::teams::view))
        .route("/v1/objects/{id}/held", post(crate::environments::held))
        .route(
            "/v1/jobs/{id}/objects/{name}/pin",
            post(crate::objects::pin),
        )
        .route("/v1/executions/{job}/{epoch}/start", post(jobs::start))
        .route("/v1/executions/{job}/{epoch}/renew", post(jobs::renew))
        .route(
            "/v1/executions/{job}/{epoch}/complete",
            post(jobs::complete).layer(axum::extract::DefaultBodyLimit::max(
                nc_core::workspace::FILE_REQUEST_LIMIT,
            )),
        )
        .route("/v1/executions/{job}/{epoch}/reject", post(jobs::reject))
        .route("/v1/audit", get(routes::audit_list))
        .route("/v1/audit/verify", get(routes::audit_verify))
        .layer(tower_http::trace::TraceLayer::new_for_http())
        .with_state(state)
}
