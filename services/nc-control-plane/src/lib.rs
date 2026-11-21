//! Ncompute control plane library (the binary in `main.rs` is a thin wrapper, so
//! integration tests can drive the real router against a real database).

pub mod audit;
pub mod auth;
pub mod error;
mod routes;

use axum::Router;
use axum::routing::{get, post};
use sqlx::PgPool;
use std::sync::Arc;

#[derive(Debug, Clone)]
pub struct Config {
    pub session_ttl: chrono::Duration,
    pub device_token_ttl: chrono::Duration,
    /// A device is "online" if its last heartbeat is newer than this.
    pub online_window: chrono::Duration,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            session_ttl: chrono::Duration::days(14),
            device_token_ttl: chrono::Duration::hours(1),
            online_window: chrono::Duration::seconds(20),
        }
    }
}

#[derive(Debug)]
pub struct AppState {
    pub pool: PgPool,
    pub config: Config,
}

pub static MIGRATOR: sqlx::migrate::Migrator = sqlx::migrate!("./migrations");

pub fn router(state: Arc<AppState>) -> Router {
    use routes::{accounts, devices, rooms};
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
        .route("/v1/rooms", get(rooms::list).post(rooms::create))
        .route("/v1/rooms/join", post(rooms::join))
        .route("/v1/rooms/{id}", get(rooms::get))
        .route("/v1/rooms/{id}/invites", post(rooms::invite))
        .route("/v1/rooms/{id}/devices", post(rooms::attach_device))
        .route(
            "/v1/rooms/{id}/devices/{device_id}",
            axum::routing::delete(rooms::detach_device),
        )
        .route("/v1/audit", get(routes::audit_list))
        .route("/v1/audit/verify", get(routes::audit_verify))
        .layer(tower_http::trace::TraceLayer::new_for_http())
        .with_state(state)
}
