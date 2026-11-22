//! Ncompute control plane library (the binary in `main.rs` is a thin wrapper, so
//! integration tests can drive the real router against a real database).

pub mod audit;
pub mod auth;
pub mod error;
mod placement;
mod rebalance;
mod routes;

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
    /// Automatic migration (Phases 10–11).
    pub rebalance: RebalanceConfig,
    /// Relay for devices without a direct path (ADR-0014). `None` = no relay offered.
    pub relay: Option<RelayIssuer>,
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
            rebalance: RebalanceConfig::default(),
            relay: None,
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
}

impl AppState {
    pub fn new(pool: PgPool, config: Config) -> Arc<Self> {
        Arc::new(Self {
            pool,
            config,
            notifier: Notifier::default(),
        })
    }
}

pub static MIGRATOR: sqlx::migrate::Migrator = sqlx::migrate!("./migrations");

/// Start the placement + lease-reaper loop.
pub fn spawn_background(state: Arc<AppState>) -> tokio::task::JoinHandle<()> {
    tokio::spawn(rebalance::run(state.clone()));
    tokio::spawn(placement::background(state))
}

pub fn router(state: Arc<AppState>) -> Router {
    use routes::{accounts, devices, jobs, migration, rooms};
    Router::new()
        .route("/healthz", get(|| async { "ok" }))
        .route("/v1/accounts", post(accounts::register))
        .route("/v1/auth/login", post(accounts::login))
        .route("/v1/me", get(accounts::me))
        .route("/v1/devices", get(devices::list).post(devices::register))
        .route("/v1/devices/auth/challenge", post(devices::challenge))
        .route("/v1/devices/auth/token", post(devices::token))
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
            "/v1/rooms/{id}/devices/{device_id}",
            axum::routing::delete(rooms::detach_device),
        )
        .route("/v1/rooms/{id}/jobs", get(jobs::list).post(jobs::submit))
        .route("/v1/jobs/{id}", get(jobs::get))
        .route("/v1/jobs/{id}/cancel", post(jobs::cancel))
        .route("/v1/jobs/{id}/migrate", post(migration::migrate))
        .route("/v1/rooms/{id}/migrations", get(migration::room_migrations))
        .route("/v1/rooms/{id}/rebalance", get(migration::room_rebalance))
        .route(
            "/v1/executions/{job}/{epoch}/checkpoints",
            post(migration::register_checkpoint),
        )
        .route("/v1/executions/{job}/{epoch}/start", post(jobs::start))
        .route("/v1/executions/{job}/{epoch}/renew", post(jobs::renew))
        .route(
            "/v1/executions/{job}/{epoch}/complete",
            post(jobs::complete),
        )
        .route("/v1/executions/{job}/{epoch}/reject", post(jobs::reject))
        .route("/v1/audit", get(routes::audit_list))
        .route("/v1/audit/verify", get(routes::audit_verify))
        .layer(tower_http::trace::TraceLayer::new_for_http())
        .with_state(state)
}
