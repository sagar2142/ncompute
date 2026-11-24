//! App updates (ADR-0020). Releases are signed with the developer's key; the public key is
//! built into the app (`plugins.updater.pubkey`) and the updater refuses an installer whose
//! signature does not verify. Two sources, newest wins:
//!
//! - the group host, relayed by the local agent on loopback (the agent reaches the host over
//!   its pinned connection; the request carries the agent token, so it goes to 127.0.0.1
//!   only);
//! - the public update site: GitHub Releases of `sagar2142/ncompute-releases` (or the https
//!   address in `NC_UPDATE_URL` at build time).
//!
//! Before the installer runs, the app's own agent is asked to stop gracefully (running jobs
//! checkpoint and continue elsewhere, the engine stops), so the installer can replace it.

use crate::{UiError, endpoint, stop_agent};
use base64::Engine as _;
use parking_lot::Mutex;
use serde::Serialize;
use std::io::Write as _;
use std::time::Duration;
use tauri::{AppHandle, Emitter, Manager, State};
use tauri_plugin_updater::{Update, UpdaterExt};

/// The public update site: the newest GitHub release of the releases-only repository
/// (`scripts\release.ps1` uploads there). A build can point elsewhere with `NC_UPDATE_URL`.
const ONLINE: &str = match option_env!("NC_UPDATE_URL") {
    Some(u) => u,
    None => "https://github.com/sagar2142/ncompute-releases/releases/latest/download/latest.json",
};

/// This app's version (tauri.conf.json), for the update log.
static APP_VERSION: std::sync::OnceLock<String> = std::sync::OnceLock::new();

pub fn set_app_version(v: String) {
    let _ = APP_VERSION.set(v);
}

#[derive(Default)]
pub struct Pending(Mutex<Option<(Update, &'static str)>>);

#[derive(Serialize, Clone)]
pub struct UpdateInfo {
    version: String,
    current_version: String,
    notes: Option<String>,
    date: Option<String>,
    source: &'static str,
}

#[derive(Serialize, Clone)]
struct Progress {
    downloaded: u64,
    total: Option<u64>,
}

fn err(e: impl std::fmt::Display) -> UiError {
    UiError::new("UPDATE", e.to_string(), None)
}

/// `logs/update.log` next to the agent's data: what was checked, fetched and installed.
pub fn log(line: &str) {
    let dir = crate::agent_data_dir().join("logs");
    let _ = std::fs::create_dir_all(&dir);
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join("update.log"))
    {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        let v = APP_VERSION.get().map_or("?", String::as_str);
        let _ = writeln!(f, "{now} app v{v} {line}");
    }
}

/// The version inside the signature's signed ("trusted") comment, which the release build
/// writes as `timestamp:… file:… version:x.y.z`. The updater verifies that comment together
/// with the installer when it downloads; requiring it to equal the advertised version stops
/// a host from replaying an older genuine release under a newer number.
fn signed_version(signature_b64: &str) -> Option<String> {
    let raw = base64::engine::general_purpose::STANDARD
        .decode(signature_b64.trim())
        .ok()?;
    let text = String::from_utf8(raw).ok()?;
    let comment = text
        .lines()
        .find_map(|l| l.strip_prefix("trusted comment: "))?;
    comment
        .split('\t')
        .find_map(|f| f.strip_prefix("version:"))
        .map(|v| v.trim().to_string())
}

fn newer(a: &str, b: &str) -> bool {
    match (semver::Version::parse(a), semver::Version::parse(b)) {
        (Ok(a), Ok(b)) => a > b,
        _ => false,
    }
}

async fn check_source(app: &AppHandle, source: &'static str) -> Result<Option<Update>, String> {
    let stop_handle = app.clone();
    let mut b = app
        .updater_builder()
        .timeout(Duration::from_secs(900))
        .on_before_exit(move || {
            log("installer starting: stopping the agent first");
            stop_agent(&stop_handle);
        });
    match source {
        "group host" => {
            let ep = endpoint().map_err(|e| e.message)?;
            let url = format!("http://127.0.0.1:{}/v1/update/manifest", ep.port)
                .parse()
                .map_err(|e: url::ParseError| e.to_string())?;
            b = b
                .endpoints(vec![url])
                .map_err(|e| e.to_string())?
                .header("Authorization", format!("Bearer {}", ep.token))
                .map_err(|e| e.to_string())?;
        }
        _ => {
            let Some(online) = Some(ONLINE).filter(|u| u.starts_with("https://")) else {
                return Ok(None);
            };
            b = b
                .endpoints(vec![
                    online.parse().map_err(|e: url::ParseError| e.to_string())?,
                ])
                .map_err(|e| e.to_string())?;
        }
    }
    let found = b
        .build()
        .map_err(|e| e.to_string())?
        .check()
        .await
        .map_err(|e| e.to_string())?;
    if let Some(u) = &found {
        match signed_version(&u.signature) {
            Some(v) if v == u.version => {}
            Some(v) => {
                return Err(format!(
                    "refused: the release is announced as {} but its signature is for {v}",
                    u.version
                ));
            }
            None => return Err("refused: the release's signature names no version".into()),
        }
    }
    Ok(found)
}

/// Look for a newer signed release on the group host and online.
#[tauri::command]
pub async fn update_check(
    app: AppHandle,
    pending: State<'_, Pending>,
) -> Result<Option<UpdateInfo>, UiError> {
    let mut best: Option<(Update, &'static str)> = None;
    let mut errors = Vec::new();
    for source in ["group host", "online"] {
        match check_source(&app, source).await {
            Ok(Some(u)) => {
                if best
                    .as_ref()
                    .is_none_or(|(b, _)| newer(&u.version, &b.version))
                {
                    best = Some((u, source));
                }
            }
            Ok(None) => {}
            Err(e) => errors.push(format!("{source}: {e}")),
        }
    }
    let info = best.as_ref().map(|(u, source)| UpdateInfo {
        version: u.version.clone(),
        current_version: u.current_version.clone(),
        notes: u.body.clone(),
        date: u.date.map(|d| d.to_string()),
        source,
    });
    match &info {
        Some(i) => log(&format!(
            "check: {} available from the {}",
            i.version, i.source
        )),
        None if errors.is_empty() => log("check: up to date"),
        None => log(&format!("check: nothing found ({})", errors.join("; "))),
    }
    *pending.0.lock() = best;
    if info.is_none() && errors.len() == 2 {
        return Err(err(errors.join("; ")));
    }
    Ok(info)
}

/// Download the pending release, verify the developer's signature, stop the agent and run
/// the installer; the app restarts on the new version.
#[tauri::command]
pub async fn update_install(app: AppHandle, pending: State<'_, Pending>) -> Result<(), UiError> {
    let (update, source) = pending
        .0
        .lock()
        .clone()
        .ok_or_else(|| err("no update is pending; check again"))?;
    log(&format!("download: {} from the {source}", update.version));
    let mut done: u64 = 0;
    let progress = app.clone();
    let bytes = update
        .download(
            |chunk, total| {
                done += chunk as u64;
                let _ = progress.emit(
                    "update-progress",
                    Progress {
                        downloaded: done,
                        total,
                    },
                );
            },
            || {},
        )
        .await
        .map_err(|e| {
            log(&format!("download or signature check failed: {e}"));
            err(e)
        })?;
    log(&format!(
        "verified: {} bytes signed by the developer key; installing",
        bytes.len()
    ));
    update.install(bytes).map_err(|e| {
        log(&format!("install failed: {e}"));
        err(e)
    })?;
    Ok(())
}

#[tauri::command]
pub fn app_version(app: AppHandle) -> String {
    app.package_info().version.to_string()
}

/// Test hook (two-machine and release tests): with `NC_UPDATE_TEST_AUTO_INSTALL=1`, check
/// at start and install a newer signed release without a click.
pub fn auto_install_for_tests(app: &AppHandle) {
    if std::env::var("NC_UPDATE_TEST_AUTO_INSTALL").as_deref() != Ok("1") {
        return;
    }
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        // Give the agent time to start and reach the host.
        for _ in 0..30 {
            if endpoint().is_ok() {
                break;
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
        tokio::time::sleep(Duration::from_secs(5)).await;
        let pending = app.state::<Pending>();
        match update_check(app.clone(), pending.clone()).await {
            Ok(Some(_)) => {
                if let Err(e) = update_install(app.clone(), pending).await {
                    log(&format!("test auto-install: {}", e.message));
                }
            }
            Ok(None) => log("test auto-install: nothing newer"),
            Err(e) => log(&format!("test auto-install: {}", e.message)),
        }
    });
}

#[cfg(test)]
mod tests {
    #[test]
    fn signed_version_is_read_from_the_trusted_comment() {
        use base64::Engine as _;
        let enc = |s: &str| base64::engine::general_purpose::STANDARD.encode(s);
        let sig = enc(
            "untrusted comment: signature from tauri secret key\nRUQabc\ntrusted comment: timestamp:1795464841\tfile:Ncompute_0.1.2_x64-setup.exe\tversion:0.1.2\ngbro89\n",
        );
        assert_eq!(super::signed_version(&sig).as_deref(), Some("0.1.2"));
        let no_version =
            enc("untrusted comment: x\nRUQabc\ntrusted comment: timestamp:1\tfile:a.exe\nzz\n");
        assert_eq!(super::signed_version(&no_version), None);
        assert_eq!(super::signed_version("not base64 !"), None);
    }

    #[test]
    fn versions_compare_as_semver() {
        assert!(super::newer("0.1.10", "0.1.9"));
        assert!(!super::newer("0.1.2", "0.1.2"));
        assert!(!super::newer("bad", "0.1.0"));
    }
}
