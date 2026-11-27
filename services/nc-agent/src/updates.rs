//! App updates from the group host (ADR-0020), relayed to the desktop app on loopback.
//!
//! The app's updater cannot pin the host's key (it uses ordinary TLS), so it asks this
//! agent, which reaches the host over its pinned connection with its device token. The
//! agent only relays: the app verifies the developer's signature on the installer before
//! installing, so neither the agent nor the host can change an update.

use crate::api::AppError;
use crate::control::{self, ControlError};
use crate::state::Shared;
use axum::body::Body;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use std::time::Duration;

/// Downloads of a ~100 MB installer over Wi-Fi.
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(900);
const MAX_MANIFEST_BYTES: usize = 128 * 1024;

fn valid_name(n: &str) -> bool {
    !n.is_empty()
        && n.len() <= 128
        && !n.starts_with('.')
        && n.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
}

fn relay_url(entry: &mut serde_json::Value, host: &str) {
    let Some(fields) = entry.as_object_mut() else {
        return;
    };
    let url = fields
        .get("url")
        .and_then(serde_json::Value::as_str)
        .and_then(|u| u.rsplit('/').next())
        .filter(|n| valid_name(n))
        .map(|n| format!("http://{host}/v1/update/files/{n}"));
    fields.insert("url".into(), serde_json::Value::from(url));
}

/// The host's `latest.json`, with download URLs pointing back at this agent. 204 when the
/// host offers no update (the updater's "nothing new").
pub async fn manifest(State(s): State<Shared>, headers: HeaderMap) -> Result<Response, AppError> {
    let http = control::client(&s);
    let (base, _, token) = control::device_ctx(&s, &http).await?;
    let r = http
        .get(format!("{base}/v1/updates/latest.json"))
        .bearer_auth(token)
        .send()
        .await
        .map_err(ControlError::from)?;
    if r.status() == StatusCode::NOT_FOUND {
        return Ok(StatusCode::NO_CONTENT.into_response());
    }
    let mut r = r.error_for_status().map_err(ControlError::from)?;
    let mut body = Vec::new();
    while let Some(chunk) = r.chunk().await.map_err(ControlError::from)? {
        if chunk.len() > MAX_MANIFEST_BYTES - body.len() {
            return Err(AppError::invalid("The group update manifest is too large."));
        }
        body.extend_from_slice(&chunk);
    }
    let mut v: serde_json::Value = serde_json::from_slice(&body)
        .map_err(|_| AppError::invalid("The group update manifest is invalid."))?;
    // The guard admitted only a loopback Host header for this agent's port.
    let host = headers
        .get(header::HOST)
        .and_then(|h| h.to_str().ok())
        .unwrap_or("127.0.0.1")
        .to_string();
    if v.get("url").is_some() {
        relay_url(&mut v, &host);
    }
    if let Some(platforms) = v.get_mut("platforms").and_then(|p| p.as_object_mut()) {
        for entry in platforms.values_mut() {
            relay_url(entry, &host);
        }
    }
    Ok(axum::Json(v).into_response())
}

/// One release file from the host, streamed through.
pub async fn file(State(s): State<Shared>, Path(name): Path<String>) -> Result<Response, AppError> {
    if !valid_name(&name) {
        return Err(AppError::invalid("bad file name"));
    }
    let http = control::client_with_timeout(&s, DOWNLOAD_TIMEOUT);
    let (base, _, token) = control::device_ctx(&s, &http).await?;
    let r = http
        .get(format!("{base}/v1/updates/files/{name}"))
        .bearer_auth(token)
        .send()
        .await
        .map_err(ControlError::from)?;
    if !r.status().is_success() {
        let e: Result<serde_json::Value, _> = control::decode(r).await;
        return Err(e
            .err()
            .map_or_else(|| AppError::invalid("download failed"), AppError::from));
    }
    let mut out = Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "application/octet-stream");
    if let Some(len) = r.content_length() {
        out = out.header(header::CONTENT_LENGTH, len);
    }
    out.body(Body::from_stream(r.bytes_stream()))
        .map_err(|e| AppError::invalid(e.to_string()))
}
