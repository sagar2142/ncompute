//! App updates distributed by the group host (ADR-0020). The developer publishes a signed
//! release into `--updates-dir` (`latest.json` plus the installer, written by
//! `scripts/release.ps1`); the group's devices fetch them through their agents. Every
//! installer is signed with the developer's key and the app verifies that signature before
//! installing: the host only distributes releases, it cannot change one.

use crate::AppState;
use crate::auth::DeviceAuth;
use crate::error::AppError;
use axum::body::Body;
use axum::extract::{Path, State};
use axum::http::header;
use axum::response::{IntoResponse, Response};
use std::sync::Arc;

fn dir(s: &AppState) -> Result<&std::path::Path, AppError> {
    s.config
        .updates_dir
        .as_deref()
        .ok_or_else(|| AppError::not_found("this group host offers no app updates"))
}

/// File names a release may contain: no paths, no hidden files.
pub(crate) fn valid_name(n: &str) -> bool {
    !n.is_empty()
        && n.len() <= 128
        && !n.starts_with('.')
        && n.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
}

/// `latest.json` of the newest published release (the updater's manifest).
pub async fn manifest(
    State(s): State<Arc<AppState>>,
    _dev: DeviceAuth,
) -> Result<Response, AppError> {
    let bytes = tokio::fs::read(dir(&s)?.join("latest.json"))
        .await
        .map_err(|_| AppError::not_found("no update published"))?;
    serde_json::from_slice::<serde_json::Value>(&bytes)
        .map_err(|_| AppError::not_found("no update published"))?;
    Ok((
        [
            (header::CONTENT_TYPE, "application/json"),
            (header::CACHE_CONTROL, "no-store"),
        ],
        bytes,
    )
        .into_response())
}

/// One file of the release (the installer), streamed.
pub async fn file(
    State(s): State<Arc<AppState>>,
    _dev: DeviceAuth,
    Path(name): Path<String>,
) -> Result<Response, AppError> {
    if !valid_name(&name) {
        return Err(AppError::not_found("no such file"));
    }
    let f = tokio::fs::File::open(dir(&s)?.join(&name))
        .await
        .map_err(|_| AppError::not_found("no such file"))?;
    let len = f
        .metadata()
        .await
        .map_err(|e| anyhow::anyhow!("update file: {e}"))?
        .len();
    Ok((
        [
            (header::CONTENT_TYPE, "application/octet-stream".to_string()),
            (header::CONTENT_LENGTH, len.to_string()),
        ],
        Body::from_stream(tokio_util::io::ReaderStream::new(f)),
    )
        .into_response())
}

#[cfg(test)]
mod tests {
    #[test]
    fn release_file_names() {
        for ok in ["latest.json", "Ncompute_0.1.2_x64-setup.exe", "a.sig"] {
            assert!(super::valid_name(ok), "{ok}");
        }
        for bad in ["", "..", ".env", "../x", "a/b", "a\\b", "c:x", "a b"] {
            assert!(!super::valid_name(bad), "{bad}");
        }
    }
}
