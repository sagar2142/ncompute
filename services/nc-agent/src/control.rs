//! Agent ↔ control plane client: sign-in, device registration, device auth, heartbeats.

use crate::state::Shared;
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;
use chrono::Utc;
use nc_api::ApiError;
use nc_api::control::*;
use nc_api::local::{SignInRequest, SignInResponse};
use serde::Serialize;
use serde::de::DeserializeOwned;
use std::time::Duration;

#[derive(Debug, thiserror::Error)]
pub enum ControlError {
    #[error("not signed in to a control plane")]
    NotSignedIn,
    #[error("control plane returned {status}: {}", error.message)]
    Api { status: u16, error: ApiError },
    #[error("network: {0}")]
    Http(#[from] reqwest::Error),
    #[error("{0}")]
    Other(String),
}

const K_URL: &str = "control.url";
const K_EMAIL: &str = "control.email";
const K_SESSION: &str = "control.session_token";
const K_DEVICE: &str = "control.device_id";

pub(crate) fn client(s: &Shared) -> reqwest::Client {
    reqwest::Client::builder()
        .timeout(Duration::from_secs(u64::from(
            s.config.control.request_timeout_s,
        )))
        .user_agent(concat!("nc-agent/", env!("CARGO_PKG_VERSION")))
        .build()
        .unwrap_or_default()
}

pub(crate) async fn decode<T: DeserializeOwned>(
    resp: reqwest::Response,
) -> Result<T, ControlError> {
    let status = resp.status();
    if status.is_success() {
        return Ok(resp.json().await?);
    }
    let error = resp
        .json::<ApiError>()
        .await
        .unwrap_or_else(|_| ApiError::new("HTTP", status.canonical_reason().unwrap_or("error")));
    Err(ControlError::Api {
        status: status.as_u16(),
        error,
    })
}

/// Restore persisted sign-in state at startup.
pub async fn restore(s: &Shared) -> anyhow::Result<()> {
    let url = s.db.get_setting(K_URL).await?;
    let email = s.db.get_setting(K_EMAIL).await?;
    let session = s.db.get_setting(K_SESSION).await?;
    let device =
        s.db.get_setting(K_DEVICE)
            .await?
            .and_then(|d| d.parse().ok());
    let mut c = s.control.write();
    c.url = url;
    c.account_email = email;
    c.session_token = session;
    c.device_id = device;
    Ok(())
}

pub async fn sign_in(s: &Shared, req: SignInRequest) -> Result<SignInResponse, ControlError> {
    let base = req.control_plane_url.trim_end_matches('/').to_string();
    if !(base.starts_with("https://")
        || base.starts_with("http://127.0.0.1")
        || base.starts_with("http://localhost"))
    {
        return Err(ControlError::Other(
            "control plane URL must use https:// (plain http is allowed only for localhost development)".into(),
        ));
    }
    let http = client(s);
    if req.create_account {
        let body = RegisterAccountRequest {
            email: req.email.clone(),
            password: req.password.clone(),
            display_name: req
                .display_name
                .clone()
                .unwrap_or_else(|| req.email.clone()),
        };
        let r = http
            .post(format!("{base}/v1/accounts"))
            .json(&body)
            .send()
            .await?;
        let _: SessionResponse = decode(r).await?;
    }
    let r = http
        .post(format!("{base}/v1/auth/login"))
        .json(&LoginRequest {
            email: req.email.clone(),
            password: req.password,
        })
        .send()
        .await?;
    let session: SessionResponse = decode(r).await?;

    let inventory = s.inventory.read().clone();
    let reg = RegisterDeviceRequest {
        name: s.config.device_name.clone(),
        cert_der_b64: B64.encode(s.identity.cert_der()),
        agent_version: env!("CARGO_PKG_VERSION").into(),
        inventory,
    };
    let r = http
        .post(format!("{base}/v1/devices"))
        .bearer_auth(&session.token)
        .json(&reg)
        .send()
        .await?;
    let device: RegisterDeviceResponse = decode(r).await?;
    if device.fingerprint != s.identity.fingerprint().to_hex() {
        return Err(ControlError::Other(
            "control plane recorded a different fingerprint".into(),
        ));
    }

    s.db.set_setting(K_URL, &base)
        .await
        .map_err(|e| ControlError::Other(e.to_string()))?;
    s.db.set_setting(K_EMAIL, &session.email)
        .await
        .map_err(|e| ControlError::Other(e.to_string()))?;
    s.db.set_setting(K_SESSION, &session.token)
        .await
        .map_err(|e| ControlError::Other(e.to_string()))?;
    s.db.set_setting(K_DEVICE, &device.device_id.to_string())
        .await
        .map_err(|e| ControlError::Other(e.to_string()))?;
    let _ = s.db.audit("account.sign_in", serde_json::json!({ "url": base, "email": session.email, "device_id": device.device_id })).await;
    {
        let mut c = s.control.write();
        c.url = Some(base);
        c.account_email = Some(session.email.clone());
        c.session_token = Some(session.token);
        c.device_id = Some(device.device_id);
        c.device_token = None;
        c.last_error = None;
    }
    Ok(SignInResponse {
        device_id: device.device_id,
        account_email: session.email,
    })
}

pub async fn sign_out(s: &Shared) -> anyhow::Result<()> {
    for k in [K_SESSION, K_EMAIL] {
        s.db.delete_setting(k).await?;
    }
    {
        let mut c = s.control.write();
        c.session_token = None;
        c.account_email = None;
        c.device_token = None;
        c.connected = false;
    }
    s.db.audit("account.sign_out", serde_json::json!({}))
        .await?;
    Ok(())
}

fn user_ctx(s: &Shared) -> Result<(String, String), ControlError> {
    let c = s.control.read();
    match (&c.url, &c.session_token) {
        (Some(u), Some(t)) => Ok((u.clone(), t.clone())),
        _ => Err(ControlError::NotSignedIn),
    }
}

/// Proxy a GET to the control plane with the signed-in user's session.
pub async fn user_get(s: &Shared, path: &str) -> Result<serde_json::Value, ControlError> {
    let (base, token) = user_ctx(s)?;
    let r = client(s)
        .get(format!("{base}{path}"))
        .bearer_auth(token)
        .send()
        .await?;
    decode(r).await
}

pub async fn user_post<B: Serialize>(
    s: &Shared,
    path: &str,
    body: &B,
) -> Result<serde_json::Value, ControlError> {
    let (base, token) = user_ctx(s)?;
    let r = client(s)
        .post(format!("{base}{path}"))
        .bearer_auth(token)
        .json(body)
        .send()
        .await?;
    decode(r).await
}

pub async fn user_delete(s: &Shared, path: &str) -> Result<serde_json::Value, ControlError> {
    let (base, token) = user_ctx(s)?;
    let r = client(s)
        .delete(format!("{base}{path}"))
        .bearer_auth(token)
        .send()
        .await?;
    decode(r).await
}

/// Challenge–response to obtain a short-lived device token.
pub(crate) async fn device_token(
    s: &Shared,
    http: &reqwest::Client,
) -> Result<String, ControlError> {
    {
        let c = s.control.read();
        if let (Some(t), Some(exp)) = (&c.device_token, c.device_token_expires) {
            if exp > Utc::now() + chrono::Duration::seconds(60) {
                return Ok(t.clone());
            }
        }
    }
    let (base, device_id) = {
        let c = s.control.read();
        (
            c.url.clone().ok_or(ControlError::NotSignedIn)?,
            c.device_id.ok_or(ControlError::NotSignedIn)?,
        )
    };
    let r = http
        .post(format!("{base}/v1/devices/auth/challenge"))
        .json(&DeviceChallengeRequest { device_id })
        .send()
        .await?;
    let ch: DeviceChallengeResponse = decode(r).await?;
    let nonce = B64
        .decode(&ch.nonce_b64)
        .map_err(|e| ControlError::Other(e.to_string()))?;
    let msg = nc_identity::challenge_message(&device_id.to_string(), &nonce);
    let sig = s
        .identity
        .sign(&msg)
        .map_err(|e| ControlError::Other(e.to_string()))?;
    let r = http
        .post(format!("{base}/v1/devices/auth/token"))
        .json(&DeviceAuthRequest {
            device_id,
            challenge_id: ch.challenge_id,
            signature_b64: B64.encode(sig),
        })
        .send()
        .await?;
    let tok: DeviceTokenResponse = decode(r).await?;
    let mut c = s.control.write();
    c.device_token = Some(tok.token.clone());
    c.device_token_expires = Some(tok.expires_at);
    Ok(tok.token)
}

fn summarize(s: &Shared) -> Option<DeviceHeartbeat> {
    let live = s.live.read();
    let l = live.as_ref()?;
    let sm = &l.sample;
    Some(DeviceHeartbeat {
        at: Utc::now(),
        agent_version: env!("CARGO_PKG_VERSION").into(),
        health: l.health.overall,
        health_confidence: l.health.overall_confidence,
        capacity: l.capacity.clone(),
        policy: s.policy.read().clone(),
        summary: TelemetrySummary {
            cpu_utilization_pct: sm.cpu.utilization_pct,
            cpu_temperature_c: sm.cpu.temperature_c,
            memory_used_bytes: sm
                .memory
                .total_bytes
                .saturating_sub(sm.memory.available_bytes),
            memory_total_bytes: sm.memory.total_bytes,
            gpus: sm
                .gpus
                .iter()
                .map(|g| GpuSummary {
                    index: g.index,
                    uuid: g.uuid.clone(),
                    utilization_pct: g.utilization_pct,
                    temperature_c: g.temperature_c,
                    vram_used_bytes: g.vram_used_bytes,
                    vram_total_bytes: g.vram_total_bytes,
                    power_w: g.power_w,
                })
                .collect(),
            on_ac: sm.power.on_ac,
            battery_pct: sm.power.battery_pct,
            simulated: !sm.simulated_fields.is_empty(),
            sandbox_available: s.executor.available(),
            utc_offset_minutes: chrono::Local::now().offset().local_minus_utc() / 60,
            cached_images: s.executor.cached_images(),
            subsystems: l.health.subsystems.iter().map(Into::into).collect(),
            cpu_perf_factor: cpu_perf_factor(sm),
            links: crate::peers::link_reports(s),
        },
        candidates: crate::peers::candidates(s),
    })
}

/// CPU speed factor in (0, 1]: the stricter of the OS performance limit and any firmware
/// passive-cooling limit. `None` when the platform exposes neither.
fn cpu_perf_factor(sm: &nc_core::hardware::TelemetrySample) -> Option<f32> {
    let passive = sm.thermal_zones.iter().filter_map(|z| z.passive_limit_pct);
    sm.cpu
        .performance_limit_pct
        .into_iter()
        .chain(passive)
        .reduce(f32::min)
        .map(|p| (p / 100.0).clamp(0.01, 1.0))
}

/// Heartbeat loop: device token auth, summary upload, connectivity status.
pub async fn heartbeat_loop(s: Shared, cancel: tokio_util::sync::CancellationToken) {
    let http = client(&s);
    let period = Duration::from_secs(u64::from(s.config.control.heartbeat_interval_s.max(1)));
    let mut tick = tokio::time::interval(period);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            _ = cancel.cancelled() => break,
            _ = tick.tick() => {}
            _ = s.heartbeat_now.notified() => {}
        }
        let (base, device_id) = {
            let c = s.control.read();
            match (&c.url, c.device_id) {
                (Some(u), Some(d)) => (u.clone(), d),
                _ => continue,
            }
        };
        let Some(hb) = summarize(&s) else { continue };
        let result = async {
            let token = device_token(&s, &http).await?;
            let r = http
                .post(format!("{base}/v1/devices/{device_id}/heartbeat"))
                .bearer_auth(token)
                .json(&hb)
                .send()
                .await?;
            decode::<HeartbeatResponse>(r).await
        }
        .await;
        match result {
            Ok(resp) => {
                {
                    let mut c = s.control.write();
                    c.connected = true;
                    c.last_heartbeat_at = Some(Utc::now());
                    c.last_error = None;
                }
                crate::peers::apply(&s, &resp.peers, &resp.stun);
            }
            Err(e) => {
                let mut c = s.control.write();
                if let ControlError::Api { status: 401, .. } = &e {
                    c.device_token = None; // force re-auth next tick
                }
                c.connected = false;
                c.last_error = Some(e.to_string());
                tracing::debug!(error = %e, "heartbeat failed");
            }
        }
    }
}

/// Base URL + device id + a valid device token, for device-authenticated calls.
pub(crate) async fn device_ctx(
    s: &Shared,
    http: &reqwest::Client,
) -> Result<(String, nc_core::DeviceId, String), ControlError> {
    let (base, id) = {
        let c = s.control.read();
        (
            c.url.clone().ok_or(ControlError::NotSignedIn)?,
            c.device_id.ok_or(ControlError::NotSignedIn)?,
        )
    };
    let token = device_token(s, http).await?;
    Ok((base, id, token))
}
