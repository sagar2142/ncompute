//! Local agent API (ADR-0003). Loopback only, bearer token, Host-header check.

use crate::control;
use crate::state::Shared;
use axum::extract::{Query, Request, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use chrono::Utc;
use nc_api::local::*;
use nc_api::{ApiError, codes};
use nc_core::policy::SharingPolicy;
use serde::{Deserialize, Serialize};
use subtle::ConstantTimeEq;

pub struct AppError(StatusCode, ApiError);

impl AppError {
    pub fn new(status: StatusCode, code: &str, msg: impl Into<String>) -> Self {
        Self(status, ApiError::new(code, msg))
    }
    pub fn invalid(msg: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_REQUEST, codes::INVALID, msg)
    }
    pub fn unavailable(msg: impl Into<String>) -> Self {
        Self::new(StatusCode::SERVICE_UNAVAILABLE, codes::UNAVAILABLE, msg)
    }
}

impl IntoResponse for AppError {
    fn into_response(self) -> Response {
        (self.0, Json(self.1)).into_response()
    }
}

impl From<anyhow::Error> for AppError {
    fn from(e: anyhow::Error) -> Self {
        tracing::error!(error = %format!("{e:#}"), "local api error");
        Self::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            codes::INTERNAL,
            format!("{e:#}"),
        )
    }
}

impl From<control::ControlError> for AppError {
    fn from(e: control::ControlError) -> Self {
        match e {
            control::ControlError::Api { status, error } => {
                let s = StatusCode::from_u16(status).unwrap_or(StatusCode::BAD_GATEWAY);
                Self(s, error)
            }
            control::ControlError::NotSignedIn => Self::new(
                StatusCode::CONFLICT,
                codes::UNAUTHORIZED,
                "agent is not signed in to a control plane",
            ),
            other => Self::new(
                StatusCode::BAD_GATEWAY,
                codes::UNAVAILABLE,
                other.to_string(),
            ),
        }
    }
}

type ApiResult<T> = Result<Json<T>, AppError>;

pub fn router(state: Shared, port: u16) -> Router {
    let protected = Router::new()
        .route("/v1/status", get(status))
        .route("/v1/hardware", get(hardware))
        .route("/v1/telemetry/latest", get(telemetry_latest))
        .route("/v1/telemetry/history", get(telemetry_history))
        .route("/v1/notifications", get(notifications))
        .route("/v1/sharing", get(get_sharing).put(put_sharing))
        .route("/v1/sharing/pause", post(pause_sharing_api))
        .route("/v1/resources", get(resources))
        .route("/v1/storage", get(storage))
        .route("/v1/emergency-stop", post(emergency_stop))
        .route("/v1/audit", get(audit))
        .route("/v1/account/sign-in", post(sign_in))
        .route("/v1/account/sign-out", post(sign_out))
        .route("/v1/account/auth", post(account_auth))
        .route(
            "/v1/account/connection",
            get(crate::account::profile)
                .post(crate::account::connect)
                .delete(crate::account::disconnect),
        )
        .route("/v1/account/claim", post(account_claim))
        .route("/v1/account/password", post(account_password))
        .route("/v1/devices", get(list_devices))
        .route("/v1/rooms", get(list_rooms).post(create_room))
        .route("/v1/rooms/join", post(join_room))
        .route("/v1/rooms/{room_id}/invites", post(create_invite))
        .route("/v1/rooms/{room_id}/share-this-device", post(share_device))
        .route("/v1/rooms/{room_id}/join-code", post(room_join_code))
        .route("/v1/onboard/join", post(onboard_join))
        .route("/v1/onboard/check", post(check_group))
        .route("/v1/onboard/code-info", post(code_info))
        .route("/v1/discovery", get(get_discovery).put(put_discovery))
        .route("/v1/discovery/nearby", get(nearby_groups))
        .route("/v1/backup-host", get(crate::backup_host::status))
        .route(
            "/v1/backup-host/take-over",
            post(crate::backup_host::take_over),
        )
        .route(
            "/v1/backup-host/choice",
            get(backup_choice).put(set_backup_choice),
        )
        .route("/v1/onboard/backup", post(crate::backup::export))
        .route(
            "/v1/onboard/restore",
            post(crate::backup::restore).layer(axum::extract::DefaultBodyLimit::max(
                crate::backup::REQUEST_LIMIT,
            )),
        )
        .route("/v1/onboard/host", post(onboard_host))
        .route("/v1/onboard/resume-host", post(resume_host))
        .route("/v1/engine", get(engine_status))
        .route("/v1/engine/enable-wsl", post(engine_enable_wsl))
        .route("/v1/engine/restart", post(engine_restart))
        .route("/v1/engine/remove", post(engine_remove))
        .route("/v1/images", get(images_list))
        .route("/v1/update/manifest", get(crate::updates::manifest))
        .route("/v1/update/files/{name}", get(crate::updates::file))
        .route("/v1/agent/shutdown", post(agent_shutdown))
        .route(
            "/v1/test/telemetry-override",
            post(set_override).delete(clear_override),
        )
        .route(
            "/v1/rooms/{room_id}/members/{account_id}",
            axum::routing::delete(remove_room_member),
        )
        .route(
            "/v1/rooms/{room_id}/devices/{device_id}",
            axum::routing::delete(remove_room_device),
        )
        .route("/v1/peers", get(peers))
        .route("/v1/peers/trust", get(peer_trust))
        .route("/v1/peers/{device_id}/verify", post(verify_peer))
        .route("/v1/peers/{device_id}/ping", post(ping_peer))
        .route("/v1/workloads/local", get(local_workloads))
        .route("/v1/images/import", post(crate::images::import))
        .route("/v1/images/get", post(crate::images::get))
        .route("/v1/rooms/{room_id}/jobs", get(room_jobs).post(submit_job))
        .route("/v1/rooms/{room_id}/jobs/estimate", post(estimate_job))
        .route(
            "/v1/rooms/{room_id}/automations",
            get(room_tools).post(room_tools),
        )
        .route(
            "/v1/rooms/{room_id}/automations/{id}",
            axum::routing::delete(room_tools),
        )
        .route("/v1/rooms/{room_id}/automations/{id}/run", post(room_tools))
        .route("/v1/rooms/{room_id}/training", post(room_tools))
        .route("/v1/rooms/{room_id}/training/{id}/resume", post(room_tools))
        .route(
            "/v1/rooms/{room_id}/datasets",
            get(room_tools).post(room_tools),
        )
        .route(
            "/v1/rooms/{room_id}/datasets/{id}",
            axum::routing::delete(room_tools),
        )
        .route(
            "/v1/rooms/{room_id}/datasets/{id}/publish",
            post(room_tools),
        )
        .route(
            "/v1/rooms/{room_id}/datasets/{id}/chunks/{hash}",
            post(room_tools).layer(axum::extract::DefaultBodyLimit::max(3 * 1024 * 1024)),
        )
        .route("/v1/rooms/{room_id}/job-history", get(job_history))
        .route("/v1/rooms/{room_id}/models", get(room_tools))
        .route(
            "/v1/rooms/{room_id}/models/{id}",
            axum::routing::delete(room_tools),
        )
        .route(
            "/v1/rooms/{room_id}/pipelines",
            post(submit_pipeline).layer(axum::extract::DefaultBodyLimit::max(
                nc_core::workspace::FILE_REQUEST_LIMIT,
            )),
        )
        .route(
            "/v1/rooms/{room_id}/workspace-jobs",
            post(submit_workspace).layer(axum::extract::DefaultBodyLimit::max(
                nc_core::workspace::FILE_REQUEST_LIMIT,
            )),
        )
        .route("/v1/jobs/{job_id}", get(job))
        .route("/v1/jobs/{job_id}/files", get(workspace_files))
        .route("/v1/jobs/{job_id}/metrics", get(job_metrics))
        .route("/v1/jobs/{job_id}/stop", post(stop_service))
        .route("/v1/jobs/{job_id}/service", get(service_status))
        .route(
            "/v1/jobs/{job_id}/service/open",
            post(open_service).delete(close_service),
        )
        .route(
            "/v1/jobs/{job_id}/service/chat",
            post(crate::chat::chat).layer(axum::extract::DefaultBodyLimit::max(
                crate::chat::REQUEST_LIMIT,
            )),
        )
        .route("/v1/services/forwards", get(service_forwards))
        .route(
            "/v1/jobs/{job_id}/project-download/{index}",
            get(crate::workspaces::project_download),
        )
        .route(
            "/v1/jobs/{job_id}/artifacts/{object}/files",
            get(crate::workspaces::artifact_files),
        )
        .route(
            "/v1/jobs/{job_id}/artifacts/{object}/files/{index}",
            get(crate::workspaces::artifact_download),
        )
        .route(
            "/v1/jobs/{job_id}/files/{kind}/{index}",
            get(workspace_file),
        )
        .route("/v1/jobs/{job_id}/cancel", post(cancel_job))
        .route("/v1/jobs/{job_id}/migrate", post(migrate_job))
        .route("/v1/rooms/{room_id}/migrations", get(room_migrations))
        .route("/v1/rooms/{room_id}/rebalance", get(room_rebalance))
        .layer(middleware::from_fn_with_state((state.clone(), port), guard));
    Router::new().merge(protected).with_state(state)
}

/// Bearer token (constant-time) + Host header must be loopback (blocks DNS rebinding).
async fn guard(
    State((state, port)): State<(Shared, u16)>,
    headers: HeaderMap,
    req: Request,
    next: Next,
) -> Response {
    let host_ok = headers
        .get(header::HOST)
        .and_then(|h| h.to_str().ok())
        .is_some_and(|h| h == format!("127.0.0.1:{port}") || h == format!("localhost:{port}"));
    if !host_ok {
        return AppError::new(StatusCode::FORBIDDEN, codes::FORBIDDEN, "bad Host header")
            .into_response();
    }
    let presented = headers
        .get(header::AUTHORIZATION)
        .and_then(|h| h.to_str().ok())
        .and_then(|h| h.strip_prefix("Bearer "))
        .unwrap_or("");
    let ok: bool = presented
        .as_bytes()
        .ct_eq(state.api_token.as_bytes())
        .into();
    if !ok {
        return AppError::new(
            StatusCode::UNAUTHORIZED,
            codes::UNAUTHORIZED,
            "missing or invalid token",
        )
        .into_response();
    }
    next.run(req).await
}

async fn status(State(s): State<Shared>) -> ApiResult<StatusResponse> {
    let c = s.control.read().clone();
    let device_account = c.account_email.as_deref().is_some_and(|e| {
        e.to_lowercase()
            .ends_with(nc_api::control::DEVICE_ACCOUNT_DOMAIN)
    });
    let last_email = control::last_email(&s).await;
    let local_host = s.host.is_local(c.url.as_deref());
    Ok(Json(StatusResponse {
        agent_version: env!("NC_VERSION").into(),
        protocol_version: nc_core::PROTOCOL_VERSION.into(),
        device_name: s.config.device_name.clone(),
        device_id: c.device_id,
        fingerprint: s.identity.fingerprint().to_hex(),
        key_storage: s.identity.key_storage().to_string(),
        started_at: s.started_at,
        uptime_s: (Utc::now() - s.started_at).num_seconds().max(0) as u64,
        control_plane: ControlPlaneStatus {
            url: c.url,
            signed_in_as: c.account_email,
            registered: c.device_id.is_some(),
            connected: c.connected,
            last_heartbeat_at: c.last_heartbeat_at,
            last_error: c.last_error,
            device_account,
            display_name: c.display_name,
            session_expired: c.session_expired,
            last_email,
            account_server: control::account_server().map(str::to_string),
            local_host,
        },
        sandbox: {
            let info = s.executor.engine_info();
            SandboxStatus {
                available: s.executor.available(),
                engine_version: info.as_ref().and_then(|e| e.version.clone()),
                gpu_runtime: info.as_ref().is_some_and(|e| e.gpu_capable),
                detail: Some(match s.executor.unavailable_reason() {
                    Some(r) => format!("unavailable: {r}"),
                    None => format!("{} workload(s) running", s.executor.running_count()),
                }),
            }
        },
        fault_injection_enabled: s.fault_injection_enabled,
        owner_busy: crate::control::owner_busy(&s).map(Into::into),
    }))
}

async fn hardware(State(s): State<Shared>) -> ApiResult<HardwareResponse> {
    Ok(Json(HardwareResponse {
        inventory: s.inventory.read().clone(),
    }))
}

async fn telemetry_latest(State(s): State<Shared>) -> ApiResult<TelemetryLatest> {
    let live = s.live.read();
    let l = live
        .as_ref()
        .ok_or_else(|| AppError::unavailable("first telemetry sample not taken yet"))?;
    Ok(Json(TelemetryLatest {
        sample: l.sample.clone(),
        health: l.health.clone(),
        capacity: l.capacity.clone(),
    }))
}

#[derive(Deserialize)]
struct HistoryQuery {
    seconds: Option<u32>,
}

async fn telemetry_history(
    State(s): State<Shared>,
    Query(q): Query<HistoryQuery>,
) -> ApiResult<TelemetryHistory> {
    let h = s.history.read();
    let cutoff = q
        .seconds
        .map(|sec| Utc::now() - chrono::Duration::seconds(i64::from(sec)));
    let samples = h
        .iter()
        .filter(|x| cutoff.is_none_or(|c| x.at >= c))
        .cloned()
        .collect();
    Ok(Json(TelemetryHistory { samples }))
}

async fn notifications(State(s): State<Shared>) -> ApiResult<Vec<crate::state::Notification>> {
    Ok(Json(s.notifications.read().iter().rev().cloned().collect()))
}

async fn get_sharing(State(s): State<Shared>) -> ApiResult<SharingPolicy> {
    Ok(Json(s.policy.read().clone()))
}

/// Owner changes sharing limits. Applies locally and immediately (the owner's copy wins).
async fn put_sharing(
    State(s): State<Shared>,
    Json(mut p): Json<SharingPolicy>,
) -> ApiResult<SharingPolicy> {
    let factory_enabled = SharingPolicy {
        enabled: true,
        ..SharingPolicy::default()
    };
    // Older desktop hosts can have a factory policy with zero capacity. An explicit
    // toggle to On should start sharing with meaningful limits.
    if p == factory_enabled
        && s.policy.read().version == 0
        && s.host.is_local(s.control.read().url.as_deref())
    {
        p = group_defaults(&s, false);
        p.enabled = true;
    }
    Ok(Json(apply_policy(&s, p).await?))
}

/// Validate, persist and enforce a new sharing policy (evicting what no longer fits).
async fn apply_policy(s: &Shared, mut p: SharingPolicy) -> Result<SharingPolicy, AppError> {
    let _update = s.policy_update.lock().await;
    let current = s.policy.read().clone();
    if p.version != current.version {
        return Err(AppError::new(
            StatusCode::CONFLICT,
            codes::CONFLICT,
            "Sharing settings changed. Reload them before saving.",
        ));
    }
    if s.cpu_worker {
        crate::worker_cli::limit_policy(&mut p);
    }
    p.validate(&s.inventory.read())
        .map_err(|e| AppError::invalid(e.to_string()))?;
    p.version = current.version + 1;
    s.db.save_policy(&p).await?;
    *s.policy.write() = p.clone();
    s.upload.set_mbps(p.network.max_upload_mbps);
    if let Err(error) = s.db
        .audit("sharing.update", serde_json::json!({ "from_version": current.version, "to_version": p.version, "enabled": p.enabled }))
        .await
    {
        tracing::warn!(%error, "could not audit sharing policy update");
    }
    tracing::info!(
        version = p.version,
        enabled = p.enabled,
        "sharing policy updated"
    );
    // Revocation path: evict reservations that no longer fit (newest first).
    let evict = {
        let inv = s.inventory.read();
        let live = s.live.read();
        let util = s.utilization.read();
        let ledger = s.ledger.lock();
        let admission = live
            .as_ref()
            .map(|l| l.health.admission.clone())
            .unwrap_or_else(nc_core::health::AdmissionPolicy::closed);
        ledger.over_contribution(nc_resources::CapacityInputs {
            inventory: &inv,
            sample: live.as_ref().map(|l| &l.sample),
            policy: &p,
            admission: &admission,
            utilized: &util,
        })
    };
    if !evict.is_empty() {
        s.notify(
            nc_core::health::Severity::Warning,
            format!(
                "sharing reduced: {} workload(s) must stop or migrate",
                evict.len()
            ),
        );
        // Stop the affected containers, saving progress first where it fits in the
        // revocation window; each task releases its reservation on exit and hands the job
        // back to the control plane, which resumes it elsewhere from that checkpoint.
        let jobs: Vec<nc_core::JobId> = {
            let ledger = s.ledger.lock();
            evict
                .iter()
                .filter_map(|id| ledger.get(*id).map(|r| r.job_id))
                .collect()
        };
        crate::executor::drain(
            s,
            jobs,
            "owner reduced sharing limits",
            crate::executor::REVOCATION_DRAIN,
            false,
        );
    }
    s.images.wake.notify_one();
    s.heartbeat_now.notify_one();
    Ok(p)
}

/// Suggested group limits: half the cores (at most 8), a quarter of the memory
/// (at most 8 GiB), 10 GiB of storage, and standard job images. Battery use stays
/// disabled and the GPU is included only if the owner opts in.
fn group_defaults(s: &Shared, share_gpu: bool) -> SharingPolicy {
    let inv = s.inventory.read();
    let mut p = s.policy.read().clone();
    p.cpu.max_cores = (inv.cpu.logical_cores / 2)
        .clamp(1, 8)
        .min(inv.cpu.logical_cores);
    p.cpu.max_utilization_pct = 80;
    p.memory.max_bytes = (inv.memory.total_bytes / 4)
        .clamp(1 << 30, 8 << 30)
        .min(inv.memory.total_bytes);
    p.storage.max_bytes = 10 << 30;
    p.power.allow_on_battery = false;
    p.workloads.allowed_images = vec![
        "ncompute/worker-python:*".into(),
        "ncompute/worker-pytorch:*".into(),
        "ncompute/worker-node:*".into(),
    ];
    if share_gpu && let Some(g) = inv.gpus.first() {
        p.workloads.allow_gpu = true;
        p.thermal.max_gpu_temp_c = Some(80.0);
        p.gpus = vec![nc_core::policy::GpuShare {
            uuid: g.uuid.clone(),
            shared: true,
            max_vram_bytes: g.vram_total_bytes * 3 / 4,
            max_power_w: None,
        }];
    }
    p
}

#[derive(Deserialize)]
struct OnboardJoin {
    join_code: String,
    /// The owner's name, for this computer's account (first join with a host).
    #[serde(default)]
    display_name: Option<String>,
    #[serde(default)]
    share_gpu: bool,
}

fn decode_code(text: &str) -> Result<crate::joincode::JoinCode, AppError> {
    crate::joincode::JoinCode::decode(text).map_err(|e| AppError::invalid(e.to_string()))
}

#[derive(Deserialize)]
struct CheckGroup {
    join_code: String,
}

async fn check_group(
    State(s): State<Shared>,
    Json(req): Json<CheckGroup>,
) -> ApiResult<serde_json::Value> {
    let given = decode_code(&req.join_code)?;
    let code = reachable_code(&s, given.clone()).await;
    let pin = code.pin.as_ref().map(|pin| pin.as_slice());
    let response = control::client_with_pin(&s, pin)
        .get(format!("{}/healthz", code.url()))
        .send()
        .await
        .map_err(|_| {
            AppError::unavailable(
                "Could not verify the group host. Check its network, firewall, and join code.",
            )
        })?;
    if !response.status().is_success() {
        return Err(AppError::unavailable("The group host isn't ready."));
    }
    Ok(Json(serde_json::json!({
        "host_reachable": true,
        "engine_ready": s.executor.available(),
        "found_on_network": code != given,
    })))
}

/// What a join code points at, without contacting anyone (the app asks before showing an invite
/// link's join form): whether it is the group host this computer is signed in to now, so the app
/// can warn that joining another host moves this computer to that group.
async fn code_info(
    State(s): State<Shared>,
    Json(req): Json<CheckGroup>,
) -> ApiResult<serde_json::Value> {
    let code = decode_code(&req.join_code)?;
    let (url, pin) = control::code_target(&code);
    let (connected, current) = {
        let c = s.control.read();
        let connected = c.session_token.is_some() && c.url.is_some();
        let here = same_host(
            &url,
            pin.as_deref(),
            c.url.as_deref(),
            c.pin.as_ref().map(hex::encode).as_deref(),
        );
        (connected, here)
    };
    Ok(Json(serde_json::json!({
        "connected": connected,
        "current_host": connected && current,
    })))
}

/// Same control plane: the same pinned key when both have one (an address can change, the key
/// cannot), otherwise the same address.
fn same_host(
    url: &str,
    pin: Option<&str>,
    current_url: Option<&str>,
    current_pin: Option<&str>,
) -> bool {
    match (pin, current_pin) {
        (Some(a), Some(b)) => a.eq_ignore_ascii_case(b),
        _ => current_url == Some(url),
    }
}

/// Does the code's control plane answer, with the code's pinned key?
async fn host_answers(s: &Shared, code: &crate::joincode::JoinCode) -> bool {
    control::client_with_pin(s, code.pin.as_ref().map(|p| p.as_slice()))
        .get(format!("{}/healthz", code.url()))
        .timeout(std::time::Duration::from_secs(4))
        .send()
        .await
        .is_ok_and(|r| r.status().is_success())
}

/// The join code to use: as given, or, when its host does not answer and a computer on the
/// local network announces the same pinned control plane at another address (the host's
/// address changed), that address. The TLS pin from the code still decides whom we talk to,
/// so a false announcement cannot redirect the join (ADR-0025).
async fn reachable_code(s: &Shared, code: crate::joincode::JoinCode) -> crate::joincode::JoinCode {
    if code.pin.is_none() || host_answers(s, &code).await {
        return code;
    }
    let d = s.clone();
    let nearby =
        tokio::task::spawn_blocking(move || d.discovery.browse(std::time::Duration::from_secs(3)))
            .await
            .unwrap_or_default();
    match crate::discovery::relocated(&nearby, &code) {
        Some(moved) if host_answers(s, &moved).await => {
            tracing::info!(to = %moved.url(), "group host found at a new address on the local network");
            moved
        }
        _ => code,
    }
}

#[derive(Serialize, Deserialize)]
struct DiscoverySettings {
    /// Announce this computer's group host on the local network while it hosts one.
    announce: bool,
    #[serde(default)]
    announcing: bool,
}

async fn get_discovery(State(s): State<Shared>) -> ApiResult<DiscoverySettings> {
    Ok(Json(DiscoverySettings {
        announce: crate::discovery::enabled(&s).await,
        announcing: s.discovery.is_announcing(),
    }))
}

async fn put_discovery(
    State(s): State<Shared>,
    Json(r): Json<DiscoverySettings>,
) -> ApiResult<DiscoverySettings> {
    s.db.set_setting(
        crate::discovery::SETTING,
        if r.announce { "on" } else { "off" },
    )
    .await?;
    s.discovery_changed.notify_one();
    get_discovery(State(s)).await
}

fn require_local_host(s: &Shared) -> Result<(), AppError> {
    if s.host.is_local(s.control.read().url.as_deref()) {
        Ok(())
    } else {
        Err(AppError::invalid(
            "Choose a backup host on the computer hosting the group.",
        ))
    }
}

/// The host's owner: which computer is the backup host (ADR-0027).
async fn backup_choice(State(s): State<Shared>) -> ApiResult<serde_json::Value> {
    require_local_host(&s)?;
    Ok(Json(control::user_get(&s, "/v1/host").await?))
}

async fn set_backup_choice(
    State(s): State<Shared>,
    Json(r): Json<nc_api::control::SetBackupHost>,
) -> ApiResult<serde_json::Value> {
    require_local_host(&s)?;
    if r.device_id.is_some() && r.device_id == s.control.read().device_id {
        return Err(AppError::invalid(
            "Choose another computer: this one already hosts the group.",
        ));
    }
    Ok(Json(control::user_put(&s, "/v1/host/backup", &r).await?))
}

/// Group hosts announcing themselves on the local network (about 2.5 s to collect).
async fn nearby_groups(State(s): State<Shared>) -> ApiResult<Vec<crate::discovery::Nearby>> {
    let d = s.clone();
    let mut found = tokio::task::spawn_blocking(move || {
        d.discovery.browse(std::time::Duration::from_millis(2500))
    })
    .await
    .unwrap_or_default();
    // This computer's own announcement is not a group to join.
    if let Some(own) = s.host.running_pin().await {
        found.retain(|n| !own.starts_with(&n.pin));
    }
    Ok(Json(found))
}

async fn room_tools(
    State(s): State<Shared>,
    axum::extract::OriginalUri(uri): axum::extract::OriginalUri,
    method: axum::http::Method,
    body: axum::body::Bytes,
) -> ApiResult<serde_json::Value> {
    let path = uri.path();
    let response = match method {
        axum::http::Method::GET | axum::http::Method::HEAD => control::user_get(&s, path).await?,
        axum::http::Method::DELETE => control::user_delete(&s, path).await?,
        axum::http::Method::POST => {
            let mut body = if body.is_empty() {
                serde_json::json!({})
            } else {
                serde_json::from_slice(&body)
                    .map_err(|_| AppError::invalid("Invalid group tools request."))?
            };
            if path.ends_with("/automations") || path.ends_with("/training") {
                let data = body
                    .as_object_mut()
                    .ok_or_else(|| AppError::invalid("Expected a schedule."))?;
                data.insert(
                    "device_id".into(),
                    serde_json::json!(s.control.read().device_id),
                );
            }
            control::user_post(&s, path, &body).await?
        }
        _ => return Err(AppError::invalid("Unsupported group tools request.")),
    };
    Ok(Json(response))
}

/// Join the room of a join code with the signed-in account, turn sharing on with modest
/// limits (unless the owner already shares), and share this computer into the room.
async fn join_and_share(
    s: &Shared,
    code: &crate::joincode::JoinCode,
    share_gpu: bool,
    display_name: Option<&str>,
) -> Result<serde_json::Value, AppError> {
    let room = control::join_with_code(s, code, display_name).await?;
    let room_id = room["id"]
        .as_str()
        .and_then(|i| i.parse::<uuid::Uuid>().ok())
        .ok_or_else(|| AppError::invalid("the control plane returned no room"))?;
    let current = s.policy.read().clone();
    if !current.enabled || (share_gpu && !current.workloads.allow_gpu) {
        let mut policy = group_defaults(s, share_gpu);
        policy.enabled = true;
        apply_policy(s, policy).await?;
    }
    let device_id = s
        .control
        .read()
        .device_id
        .ok_or(control::ControlError::NotSignedIn)?;
    control::user_post(
        s,
        &format!("/v1/rooms/{room_id}/devices"),
        &nc_api::control::AttachDeviceRequest { device_id },
    )
    .await?;
    s.db.audit(
        "room.join_with_code",
        serde_json::json!({ "room_id": room_id, "control_plane": code.url() }),
    )
    .await?;
    s.images.wake.notify_one();
    s.heartbeat_now.notify_one();
    Ok(room)
}

/// Join another group with a join code (signed in to that group's host already).
async fn onboard_join(
    State(s): State<Shared>,
    Json(r): Json<OnboardJoin>,
) -> ApiResult<serde_json::Value> {
    let code = reachable_code(&s, decode_code(&r.join_code)?).await;
    if let Some(n) = &r.display_name
        && n.trim().chars().count() > 60
    {
        return Err(AppError::invalid(
            "Use at most 60 characters for your name.",
        ));
    }
    let _setup = s.host.setup.lock().await;
    Ok(Json(
        join_and_share(&s, &code, r.share_gpu, r.display_name.as_deref()).await?,
    ))
}

#[derive(Deserialize)]
struct OnboardHost {
    display_name: String,
    group_name: String,
}

async fn onboard_host(
    State(s): State<Shared>,
    Json(req): Json<OnboardHost>,
) -> ApiResult<serde_json::Value> {
    let name = req.display_name.trim();
    let group = req.group_name.trim();
    if name.is_empty() || name.chars().count() > 60 {
        return Err(AppError::invalid("Enter your name (up to 60 characters)."));
    }
    if group.is_empty() || group.len() > 80 {
        return Err(AppError::invalid("Enter a shorter group name."));
    }
    if crate::host::lan_address().is_none() {
        return Err(AppError::unavailable(
            "Connect this computer to your local network to host a group.",
        ));
    }
    let _setup = s.host.setup.lock().await;
    let changing_host = {
        let c = s.control.read();
        let remote = c
            .url
            .as_deref()
            .is_some_and(|url| !s.host.is_local(Some(url)));
        if remote && c.session_token.is_some() {
            return Err(AppError::invalid(
                "Disconnect from your current group before hosting a new one.",
            ));
        }
        remote
    };
    if changing_host {
        pause_sharing(&s).await?;
        if s.executor.running_count() > 0 {
            return Err(AppError::unavailable(
                "This computer is finishing its previous group's jobs. Try again once they stop.",
            ));
        }
    }
    control::prepare_host_owner(&s, name).await?;
    let pin = s.host.start(&s.db).await?;
    control::sign_in_local_host(&s, pin, Some(name)).await?;

    use nc_api::control::{RoomRole, RoomView};
    let rooms: Vec<RoomView> = serde_json::from_value(control::user_get(&s, "/v1/rooms").await?)
        .map_err(anyhow::Error::from)?;
    let room = match rooms
        .into_iter()
        .find(|room| room.my_role == RoomRole::Owner && room.name == group)
    {
        Some(room) => room,
        None => serde_json::from_value(
            control::user_post(
                &s,
                "/v1/rooms",
                &nc_api::control::CreateRoomRequest { name: group.into() },
            )
            .await?,
        )
        .map_err(anyhow::Error::from)?,
    };
    if s.policy.read().version == 0 {
        // Fill the limits for the host's first explicit opt-in. Leave sharing paused.
        apply_policy(&s, group_defaults(&s, false)).await?;
    }
    attach_this_device(&s, room.id.0).await?;
    s.heartbeat_now.notify_one();
    Ok(Json(control::room_join_code(&s, room.id.0).await?))
}

async fn resume_host(State(s): State<Shared>) -> Result<StatusCode, AppError> {
    let _setup = s.host.setup.lock().await;
    if !s.host.is_local(s.control.read().url.as_deref()) {
        return Err(AppError::invalid("This computer has no local group host."));
    }
    let pin = s.host.start(&s.db).await?;
    control::sign_in_local_host(&s, pin, None).await?;
    s.heartbeat_now.notify_one();
    Ok(StatusCode::NO_CONTENT)
}

/// Sign in or create an account (ADR-0019); with a join code, also join its group and
/// share this computer there.
async fn account_auth(
    State(s): State<Shared>,
    Json(r): Json<AccountAuthRequest>,
) -> ApiResult<AccountAuthResponse> {
    let code = match r.join_code.as_deref().map(str::trim) {
        Some(t) if !t.is_empty() => Some(reachable_code(&s, decode_code(t)?).await),
        _ => None,
    };
    if r.email.trim().is_empty() || r.password.is_empty() {
        return Err(AppError::invalid("Enter your email address and password."));
    }
    if r.mode == AuthMode::Register
        && r.display_name
            .as_deref()
            .is_none_or(|n| n.trim().is_empty())
    {
        return Err(AppError::invalid("Enter your name."));
    }
    let _setup = s.host.setup.lock().await;
    let signed = control::authenticate(&s, code.as_ref(), &r).await?;
    let room = match &code {
        Some(c) => Some(join_and_share(&s, c, r.share_gpu, None).await?),
        None => None,
    };
    let display_name = s.control.read().display_name.clone().unwrap_or_default();
    Ok(Json(AccountAuthResponse {
        account_email: signed.account_email,
        display_name,
        room,
    }))
}

async fn account_claim(
    State(s): State<Shared>,
    Json(r): Json<nc_api::control::ClaimAccountRequest>,
) -> ApiResult<serde_json::Value> {
    let _setup = s.host.setup.lock().await;
    Ok(Json(control::claim_account(&s, &r).await?))
}

async fn account_password(
    State(s): State<Shared>,
    Json(r): Json<nc_api::control::ChangePasswordRequest>,
) -> Result<StatusCode, AppError> {
    control::change_password(&s, &r).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn room_join_code(
    State(s): State<Shared>,
    axum::extract::Path(room_id): axum::extract::Path<uuid::Uuid>,
) -> ApiResult<serde_json::Value> {
    Ok(Json(control::room_join_code(&s, room_id).await?))
}

async fn engine_status(State(s): State<Shared>) -> ApiResult<serde_json::Value> {
    let info = s.executor.engine_info();
    Ok(Json(serde_json::json!({
        "kind": if s.engine.is_some() { "ncompute" } else { "docker" },
        "status": s.engine.as_ref().map(|e| e.status()),
        "available": s.executor.available(),
        "detail": s.executor.unavailable_reason(),
        "version": info.as_ref().and_then(|i| i.version.clone()),
        "gpu": info.as_ref().is_some_and(|i| i.gpu_capable),
        "cpus": info.as_ref().and_then(|i| i.cpus),
        "memory_bytes": info.as_ref().and_then(|i| i.memory_bytes),
        "paused": s.engine_paused.load(std::sync::atomic::Ordering::Relaxed),
        "images": s.images.views(),
        "image_lock": s.images.lock.is_some(),
    })))
}

fn managed(s: &Shared) -> Result<std::sync::Arc<nc_engine::ManagedEngine>, AppError> {
    s.engine.clone().ok_or_else(|| {
        AppError::invalid("this agent uses the local Docker engine, not the Ncompute engine")
    })
}

/// Turn on WSL behind a Windows administrator prompt (runs in the background).
async fn engine_enable_wsl(State(s): State<Shared>) -> Result<StatusCode, AppError> {
    let e = managed(&s)?;
    let wake = s.clone();
    tokio::spawn(async move {
        if let Err(err) = e.enable_wsl().await {
            tracing::warn!(error = %err, "turning on WSL failed");
        }
        wake.engine_wake.notify_one();
    });
    Ok(StatusCode::ACCEPTED)
}

async fn engine_restart(State(s): State<Shared>) -> Result<StatusCode, AppError> {
    let e = managed(&s)?;
    s.engine_paused
        .store(false, std::sync::atomic::Ordering::Relaxed);
    e.stop().await; // the supervisor starts it again
    s.engine_wake.notify_one();
    Ok(StatusCode::ACCEPTED)
}

/// Delete the engine and everything in it (job images, containers): stops local work,
/// stops sharing, and leaves the engine off until it is restarted.
async fn engine_remove(State(s): State<Shared>) -> ApiResult<serde_json::Value> {
    let e = managed(&s)?;
    s.engine_paused
        .store(true, std::sync::atomic::Ordering::Relaxed);
    let stopped = s.executor.stop_all_local("the owner removed the engine");
    if stopped > 0 {
        tokio::time::sleep(std::time::Duration::from_secs(6)).await;
    }
    let mut p = s.policy.read().clone();
    if p.enabled {
        p.enabled = false;
        apply_policy(&s, p).await?;
    }
    e.remove()
        .await
        .map_err(|err| AppError::invalid(err.to_string()))?;
    s.executor.detach("the Ncompute engine was removed");
    s.db.audit("engine.remove", serde_json::json!({ "stopped": stopped }))
        .await?;
    Ok(Json(
        serde_json::json!({ "removed": true, "stopped_workloads": stopped }),
    ))
}

async fn images_list(State(s): State<Shared>) -> ApiResult<Vec<crate::images::ImageView>> {
    Ok(Json(s.images.views()))
}

/// Graceful stop (the desktop app calls this when it closes): running work is stopped
/// with a checkpoint where possible, then the engine.
async fn agent_shutdown(State(s): State<Shared>) -> StatusCode {
    tracing::info!("shutdown requested through the local API");
    s.shutdown_requested.notify_one();
    StatusCode::ACCEPTED
}

/// Checkpoint store: current usage, the owner's cap, and the last collection pass.
async fn storage(State(s): State<Shared>) -> ApiResult<serde_json::Value> {
    let cas = s.cas.clone();
    let usage = tokio::task::spawn_blocking(move || cas.usage())
        .await
        .map_err(anyhow::Error::from)?
        .map_err(anyhow::Error::from)?;
    let quota = Some(s.policy.read().storage.max_bytes).filter(|b| *b > 0);
    let st = s.store.lock();
    Ok(Json(serde_json::json!({
        "usage_bytes": usage,
        "environments_bytes": s.environments.bytes(),
        "quota_bytes": quota,
        "retained": st.retain.as_ref().map(|(_, set)| set.len()),
        "pending_drops": st.dropped.len(),
        "last": st.last,
    })))
}

async fn resources(State(s): State<Shared>) -> ApiResult<serde_json::Value> {
    let live = s.live.read();
    let l = live
        .as_ref()
        .ok_or_else(|| AppError::unavailable("no telemetry yet"))?;
    let reservations: Vec<_> = s.ledger.lock().reservations().cloned().collect();
    Ok(Json(
        serde_json::json!({ "capacity": l.capacity, "reservations": reservations, "admission": l.health.admission }),
    ))
}

/// Stop all remote workloads now and disable sharing. Works without the control plane.
async fn emergency_stop(State(s): State<Shared>) -> ApiResult<EmergencyStopResponse> {
    let _update = s.policy_update.lock().await;
    let mut p = s.policy.read().clone();
    p.enabled = false;
    p.version += 1;
    *s.policy.write() = p.clone();
    let stopped = s.executor.stop_all_local("emergency stop by device owner");
    s.heartbeat_now.notify_one();
    s.notify(
        nc_core::health::Severity::Critical,
        "Emergency stop: sharing disabled, remote workloads stopped",
    );
    if let Err(error) = s.db.save_policy(&p).await {
        tracing::error!(%error, "could not persist emergency stop");
        return Err(AppError::unavailable(
            "Local jobs were stopped and sharing is off for this session. Retry to save the stop across restarts.",
        ));
    }
    if let Err(error) =
        s.db.audit("emergency_stop", serde_json::json!({ "stopped": stopped }))
            .await
    {
        tracing::warn!(%error, "could not audit emergency stop");
    }
    Ok(Json(EmergencyStopResponse {
        stopped_workloads: stopped,
        sharing_disabled: true,
    }))
}

async fn audit(State(s): State<Shared>) -> ApiResult<Vec<AuditEntry>> {
    Ok(Json(s.db.recent_audit(200).await?))
}

async fn sign_in(
    State(s): State<Shared>,
    Json(req): Json<SignInRequest>,
) -> ApiResult<SignInResponse> {
    let _setup = s.host.setup.lock().await;
    Ok(Json(control::sign_in(&s, req).await?))
}

/// Sign out: sharing pauses first (running jobs continue on other computers), then the
/// session ends here and on the control plane. The device stays registered.
async fn sign_out(State(s): State<Shared>) -> Result<StatusCode, AppError> {
    let _setup = s.host.setup.lock().await;
    pause_sharing(&s).await?;
    control::sign_out(&s).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn pause_sharing(s: &Shared) -> Result<(), AppError> {
    let mut p = s.policy.read().clone();
    if p.enabled {
        p.enabled = false;
        apply_policy(s, p).await?;
    }
    Ok(())
}

async fn pause_sharing_api(State(s): State<Shared>) -> Result<StatusCode, AppError> {
    pause_sharing(&s).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn list_devices(State(s): State<Shared>) -> ApiResult<serde_json::Value> {
    Ok(Json(control::user_get(&s, "/v1/devices").await?))
}

async fn list_rooms(State(s): State<Shared>) -> ApiResult<serde_json::Value> {
    Ok(Json(control::user_get(&s, "/v1/rooms").await?))
}

async fn create_room(
    State(s): State<Shared>,
    Json(req): Json<CreateRoomRequest>,
) -> ApiResult<serde_json::Value> {
    let body = nc_api::control::CreateRoomRequest { name: req.name };
    Ok(Json(control::user_post(&s, "/v1/rooms", &body).await?))
}

async fn join_room(
    State(s): State<Shared>,
    Json(req): Json<JoinRoomRequest>,
) -> ApiResult<serde_json::Value> {
    let body = nc_api::control::JoinRoomRequest {
        code: req.invite_code,
    };
    Ok(Json(control::user_post(&s, "/v1/rooms/join", &body).await?))
}

async fn create_invite(
    State(s): State<Shared>,
    axum::extract::Path(room_id): axum::extract::Path<uuid::Uuid>,
) -> ApiResult<serde_json::Value> {
    Ok(Json(
        control::user_post(
            &s,
            &format!("/v1/rooms/{room_id}/invites"),
            &serde_json::json!({}),
        )
        .await?,
    ))
}

async fn share_device(
    State(s): State<Shared>,
    axum::extract::Path(room_id): axum::extract::Path<uuid::Uuid>,
) -> ApiResult<serde_json::Value> {
    Ok(Json(attach_this_device(&s, room_id).await?))
}

async fn attach_this_device(
    s: &Shared,
    room_id: uuid::Uuid,
) -> Result<serde_json::Value, AppError> {
    let device_id = s
        .control
        .read()
        .device_id
        .ok_or(control::ControlError::NotSignedIn)?;
    let body = nc_api::control::AttachDeviceRequest { device_id };
    let v = control::user_post(s, &format!("/v1/rooms/{room_id}/devices"), &body).await?;
    s.db.audit(
        "room.share_device",
        serde_json::json!({ "room_id": room_id }),
    )
    .await?;
    Ok(v)
}

async fn set_override(
    State(s): State<Shared>,
    Json(o): Json<nc_telemetry::SampleOverride>,
) -> Result<StatusCode, AppError> {
    if !s.fault_injection_enabled || !cfg!(feature = "fault-injection") {
        return Err(AppError::new(
            StatusCode::FORBIDDEN,
            codes::FORBIDDEN,
            "fault injection disabled (start agent with --enable-fault-injection)",
        ));
    }
    s.db.audit(
        "test.telemetry_override",
        serde_json::to_value(&o).unwrap_or_default(),
    )
    .await?;
    tracing::warn!(
        ?o,
        "telemetry override installed: samples are now partially SIMULATED"
    );
    *s.telemetry_override.lock() = if o.is_empty() { None } else { Some(o) };
    Ok(StatusCode::NO_CONTENT)
}

async fn clear_override(State(s): State<Shared>) -> Result<StatusCode, AppError> {
    *s.telemetry_override.lock() = None;
    Ok(StatusCode::NO_CONTENT)
}

/// Remove a device from a room (device owner or room manager; enforced by the control plane).
async fn remove_room_member(
    State(s): State<Shared>,
    axum::extract::Path((room_id, account_id)): axum::extract::Path<(uuid::Uuid, uuid::Uuid)>,
) -> Result<StatusCode, AppError> {
    control::user_delete(&s, &format!("/v1/rooms/{room_id}/members/{account_id}")).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn remove_room_device(
    State(s): State<Shared>,
    axum::extract::Path((room_id, device_id)): axum::extract::Path<(uuid::Uuid, uuid::Uuid)>,
) -> ApiResult<serde_json::Value> {
    let v = control::user_delete(&s, &format!("/v1/rooms/{room_id}/devices/{device_id}")).await?;
    s.db.audit(
        "room.remove_device",
        serde_json::json!({ "room_id": room_id, "device_id": device_id }),
    )
    .await?;
    Ok(Json(v))
}

/// Peer fabric status: listening address, advertised candidates, and per-peer link stats.
async fn peers(State(s): State<Shared>) -> ApiResult<serde_json::Value> {
    let fabric = s.fabric.read().clone();
    let Some(f) = fabric else {
        return Ok(Json(serde_json::json!({ "running": false, "peers": [] })));
    };
    let names = s.peer_names.read().clone();
    let peers: Vec<_> = f
        .snapshot()
        .into_iter()
        .map(|p| {
            let mut v = serde_json::to_value(&p).unwrap_or_default();
            v["name"] = serde_json::json!(names.get(&p.device_id));
            v
        })
        .collect();
    Ok(Json(serde_json::json!({
        "running": true,
        "listen": f.local_addr().ok().map(|a| a.to_string()),
        "candidates": crate::peers::candidates(&s),
        "peers": peers,
    })))
}

/// Peers the control plane offers, with the trust status of each key and the safety codes
/// owners compare out of band.
async fn peer_trust(State(s): State<Shared>) -> ApiResult<serde_json::Value> {
    let t = s.trust.lock();
    let mut ids: Vec<nc_core::DeviceId> = t.offered.keys().chain(t.known.keys()).copied().collect();
    ids.sort();
    ids.dedup();
    let peers: Vec<_> = ids
        .into_iter()
        .map(|id| {
            let known = t.known.get(&id);
            let offered = t.offered.get(&id);
            serde_json::json!({
                "device_id": id,
                "name": offered.map(|o| &o.0).or(known.map(|k| &k.name)),
                "status": t.status(id),
                "offered": offered.is_some(),
                "pinned_fingerprint": known.map(|k| &k.fingerprint),
                "pinned_code": known.map(|k| crate::trust::safety_code(&k.fingerprint)),
                "offered_fingerprint": offered.map(|o| &o.1),
                "offered_code": offered.map(|o| crate::trust::safety_code(&o.1)),
                "first_seen": known.map(|k| k.first_seen),
                "verified_at": known.and_then(|k| k.verified_at),
            })
        })
        .collect();
    let own = s.identity.fingerprint().to_hex();
    Ok(Json(serde_json::json!({
        "self_code": crate::trust::safety_code(&own),
        "strict": s.policy.read().network.require_verified_peers,
        "peers": peers,
    })))
}

#[derive(serde::Deserialize)]
struct VerifyPeer {
    /// The fingerprint whose safety code the owner compared.
    fingerprint: String,
}

/// The owner compared safety codes with the peer device and confirms its key.
async fn verify_peer(
    State(s): State<Shared>,
    axum::extract::Path(device_id): axum::extract::Path<uuid::Uuid>,
    Json(req): Json<VerifyPeer>,
) -> ApiResult<serde_json::Value> {
    let id = nc_core::DeviceId(device_id);
    let k = s
        .trust
        .lock()
        .verify(id, &req.fingerprint, Utc::now())
        .map_err(AppError::invalid)?;
    s.db.save_known_peer(id, &k).await?;
    s.db.audit(
        "peer.verified",
        serde_json::json!({ "device": id, "name": k.name, "fingerprint": k.fingerprint }),
    )
    .await?;
    s.heartbeat_now.notify_one(); // pin it now instead of at the next heartbeat
    Ok(Json(
        serde_json::json!({ "verified": true, "code": crate::trust::safety_code(&k.fingerprint) }),
    ))
}

/// Measure a control-channel round trip to a peer now.
async fn ping_peer(
    State(s): State<Shared>,
    axum::extract::Path(device_id): axum::extract::Path<uuid::Uuid>,
) -> ApiResult<serde_json::Value> {
    let fabric = s.fabric.read().clone();
    let f = fabric.ok_or_else(|| AppError::unavailable("peer fabric not running"))?;
    let rtt = f
        .ping(nc_core::DeviceId(device_id))
        .await
        .map_err(|e| AppError::unavailable(e.to_string()))?;
    Ok(Json(
        serde_json::json!({ "rtt_ms": rtt.as_secs_f64() * 1000.0 }),
    ))
}

/// Workloads currently executing on this computer (for the owner).
async fn local_workloads(State(s): State<Shared>) -> ApiResult<Vec<crate::executor::TaskView>> {
    Ok(Json(s.executor.views()))
}

/// Submit a job to a room as the signed-in user, from this device.
async fn submit_job(
    State(s): State<Shared>,
    axum::extract::Path(room_id): axum::extract::Path<uuid::Uuid>,
    Json(spec): Json<nc_core::job::JobSpec>,
) -> ApiResult<serde_json::Value> {
    spec.validate().map_err(AppError::invalid)?;
    let device = s.control.read().device_id;
    let body = nc_api::control::SubmitJobRequest {
        spec,
        submitter_device: device,
        files: Default::default(),
        request_id: None,
    };
    Ok(Json(
        control::user_post(&s, &format!("/v1/rooms/{room_id}/jobs"), &body).await?,
    ))
}

/// Dry-run placement: where the job would run and roughly how long it would take.
async fn estimate_job(
    State(s): State<Shared>,
    axum::extract::Path(room_id): axum::extract::Path<uuid::Uuid>,
    Json(spec): Json<nc_core::job::JobSpec>,
) -> ApiResult<serde_json::Value> {
    spec.validate().map_err(AppError::invalid)?;
    let body = nc_api::control::SubmitJobRequest {
        spec,
        submitter_device: s.control.read().device_id,
        files: Default::default(),
        request_id: None,
    };
    Ok(Json(
        control::user_post(&s, &format!("/v1/rooms/{room_id}/jobs/estimate"), &body).await?,
    ))
}

async fn submit_workspace(
    State(s): State<Shared>,
    axum::extract::Path(room_id): axum::extract::Path<uuid::Uuid>,
    Json(mut req): Json<nc_api::control::SubmitJobRequest>,
) -> ApiResult<serde_json::Value> {
    req.spec.validate().map_err(AppError::invalid)?;
    req.submitter_device = s.control.read().device_id;
    Ok(Json(
        control::user_post(&s, &format!("/v1/rooms/{room_id}/workspace-jobs"), &req).await?,
    ))
}

/// Submit a pipeline (steps that run after each other) from this computer.
async fn submit_pipeline(
    State(s): State<Shared>,
    axum::extract::Path(room_id): axum::extract::Path<uuid::Uuid>,
    Json(mut req): Json<nc_api::control::SubmitPipelineRequest>,
) -> ApiResult<serde_json::Value> {
    req.submitter_device = s.control.read().device_id;
    Ok(Json(
        control::user_post(&s, &format!("/v1/rooms/{room_id}/pipelines"), &req).await?,
    ))
}

async fn job_history(
    State(s): State<Shared>,
    axum::extract::Path(room_id): axum::extract::Path<uuid::Uuid>,
    Query(q): Query<nc_api::control::JobListQuery>,
) -> ApiResult<serde_json::Value> {
    let mut path = format!(
        "/v1/rooms/{room_id}/job-history?limit={}",
        q.limit.unwrap_or(30)
    );
    if let Some(id) = q.before {
        path.push_str(&format!("&before={id}"));
    }
    if q.pytorch == Some(true) {
        path.push_str("&pytorch=true");
    }
    Ok(Json(control::user_get(&s, &path).await?))
}

/// Service jobs: stop one and keep its files.
async fn stop_service(
    State(s): State<Shared>,
    axum::extract::Path(id): axum::extract::Path<uuid::Uuid>,
) -> ApiResult<serde_json::Value> {
    Ok(Json(
        control::user_post(&s, &format!("/v1/jobs/{id}/stop"), &serde_json::Value::Null).await?,
    ))
}

impl From<crate::tunnel::TunnelError> for AppError {
    fn from(e: crate::tunnel::TunnelError) -> Self {
        match e {
            crate::tunnel::TunnelError::Invalid(m) => AppError::invalid(m),
            crate::tunnel::TunnelError::Unavailable(m) => AppError::unavailable(m),
            crate::tunnel::TunnelError::Control(c) => c.into(),
        }
    }
}

#[derive(Deserialize, Default)]
struct OpenService {
    /// A port of this computer to listen on; 0 or absent: any free one.
    #[serde(default)]
    port: u16,
}

/// Service jobs: forward a local port to the service (returns its URL).
async fn open_service(
    State(s): State<Shared>,
    axum::extract::Path(id): axum::extract::Path<uuid::Uuid>,
    body: Option<Json<OpenService>>,
) -> ApiResult<crate::tunnel::ForwardView> {
    let port = body.map(|b| b.0.port).unwrap_or(0);
    Ok(Json(
        crate::tunnel::open(&s, nc_core::JobId(id), port).await?,
    ))
}

async fn close_service(
    State(s): State<Shared>,
    axum::extract::Path(id): axum::extract::Path<uuid::Uuid>,
) -> ApiResult<serde_json::Value> {
    let closed = crate::tunnel::close(&s, nc_core::JobId(id));
    Ok(Json(serde_json::json!({ "closed": closed })))
}

/// Service jobs: state, whether the port accepts connections, and the local forward.
async fn service_status(
    State(s): State<Shared>,
    axum::extract::Path(id): axum::extract::Path<uuid::Uuid>,
) -> ApiResult<crate::tunnel::ServiceStatus> {
    Ok(Json(crate::tunnel::status(&s, nc_core::JobId(id)).await?))
}

async fn service_forwards(State(s): State<Shared>) -> ApiResult<Vec<crate::tunnel::ForwardView>> {
    Ok(Json(crate::tunnel::forwards(&s)))
}

/// Experiment tracking: the metrics a job (or each trial of a sweep) recorded.
async fn job_metrics(
    State(s): State<Shared>,
    axum::extract::Path(id): axum::extract::Path<uuid::Uuid>,
) -> ApiResult<serde_json::Value> {
    Ok(Json(
        control::user_get(&s, &format!("/v1/jobs/{id}/metrics")).await?,
    ))
}

async fn workspace_files(
    State(s): State<Shared>,
    axum::extract::Path(id): axum::extract::Path<uuid::Uuid>,
) -> ApiResult<serde_json::Value> {
    Ok(Json(
        control::user_get(&s, &format!("/v1/jobs/{id}/files")).await?,
    ))
}

async fn workspace_file(
    State(s): State<Shared>,
    axum::extract::Path((id, kind, index)): axum::extract::Path<(uuid::Uuid, String, usize)>,
) -> ApiResult<serde_json::Value> {
    if !matches!(kind.as_str(), "project" | "inline" | "output") {
        return Err(AppError::invalid("Invalid job file type."));
    }
    Ok(Json(
        control::user_get(&s, &format!("/v1/jobs/{id}/files/{kind}/{index}")).await?,
    ))
}

async fn room_jobs(
    State(s): State<Shared>,
    axum::extract::Path(room_id): axum::extract::Path<uuid::Uuid>,
) -> ApiResult<serde_json::Value> {
    Ok(Json(
        control::user_get(&s, &format!("/v1/rooms/{room_id}/jobs")).await?,
    ))
}

async fn job(
    State(s): State<Shared>,
    axum::extract::Path(job_id): axum::extract::Path<uuid::Uuid>,
) -> ApiResult<serde_json::Value> {
    Ok(Json(
        control::user_get(&s, &format!("/v1/jobs/{job_id}")).await?,
    ))
}

async fn cancel_job(
    State(s): State<Shared>,
    axum::extract::Path(job_id): axum::extract::Path<uuid::Uuid>,
) -> ApiResult<serde_json::Value> {
    Ok(Json(
        control::user_post(
            &s,
            &format!("/v1/jobs/{job_id}/cancel"),
            &serde_json::json!({}),
        )
        .await?,
    ))
}

async fn migrate_job(
    State(s): State<Shared>,
    axum::extract::Path(job_id): axum::extract::Path<uuid::Uuid>,
    Json(req): Json<nc_api::control::MigrateRequest>,
) -> ApiResult<serde_json::Value> {
    let v = control::user_post(&s, &format!("/v1/jobs/{job_id}/migrate"), &req).await?;
    s.db.audit(
        "job.migrate_requested",
        serde_json::json!({ "job": job_id, "dest": req.dest_device }),
    )
    .await?;
    Ok(Json(v))
}

async fn room_migrations(
    State(s): State<Shared>,
    axum::extract::Path(room_id): axum::extract::Path<uuid::Uuid>,
) -> ApiResult<serde_json::Value> {
    Ok(Json(
        control::user_get(&s, &format!("/v1/rooms/{room_id}/migrations")).await?,
    ))
}

/// The control plane rebalancer's decision log for a room.
async fn room_rebalance(
    State(s): State<Shared>,
    axum::extract::Path(room_id): axum::extract::Path<uuid::Uuid>,
) -> ApiResult<serde_json::Value> {
    Ok(Json(
        control::user_get(&s, &format!("/v1/rooms/{room_id}/rebalance")).await?,
    ))
}

#[cfg(test)]
mod tests {
    use super::same_host;

    #[test]
    fn a_join_code_is_for_the_current_host_by_key_then_by_address() {
        let url = "https://192.168.1.20:7443";
        // Same key at a new address: still the same host.
        assert!(same_host(
            url,
            Some("ab12"),
            Some("https://192.168.1.31:7443"),
            Some("AB12")
        ));
        // Another key at the same address: another host.
        assert!(!same_host(url, Some("ab12"), Some(url), Some("cd34")));
        // Without a pin (a public host), the address decides.
        assert!(same_host(
            "https://ncompute.example",
            None,
            Some("https://ncompute.example"),
            None
        ));
        assert!(!same_host(
            "https://ncompute.example",
            None,
            Some("https://other.example"),
            None
        ));
        // Not connected anywhere.
        assert!(!same_host(url, Some("ab12"), None, None));
    }
}
