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
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(900);
const CHECK_TIMEOUT: Duration = Duration::from_secs(20);
const MAX_INSTALLER_BYTES: u64 = 512 * 1024 * 1024;

/// This app's version (tauri.conf.json), for the update log.
static APP_VERSION: std::sync::OnceLock<String> = std::sync::OnceLock::new();

pub fn set_app_version(v: String) {
    let _ = APP_VERSION.set(v);
}

#[derive(Default)]
pub struct Pending {
    release: Mutex<Option<(Update, &'static str)>>,
    installing: tokio::sync::Mutex<()>,
}

#[derive(Serialize, Clone)]
pub struct UpdateInfo {
    version: String,
    current_version: String,
    notes: Option<String>,
    date: Option<String>,
    source: &'static str,
}

#[derive(Serialize, Clone)]
#[serde(tag = "phase", rename_all = "snake_case")]
enum Progress {
    Downloading { downloaded: u64, total: Option<u64> },
    Verifying,
    Installing,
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

fn is_agent_asset(url: &url::Url, port: u16) -> bool {
    url.scheme() == "http"
        && url.host_str() == Some("127.0.0.1")
        && url.port_or_known_default() == Some(port)
        && url.username().is_empty()
        && url.password().is_none()
        && url.query().is_none()
        && url.fragment().is_none()
        && url
            .path()
            .strip_prefix("/v1/update/files/")
            .is_some_and(|file| {
                !file.is_empty()
                    && !file.starts_with('.')
                    && file.len() <= 128
                    && file
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || b"._-".contains(&byte))
            })
}

async fn check_source(app: &AppHandle, source: &'static str) -> Result<Option<Update>, String> {
    let stop_handle = app.clone();
    let mut b = app
        .updater_builder()
        .timeout(CHECK_TIMEOUT)
        .on_before_exit(move || {
            log("installer starting: stopping the agent first");
            stop_agent(&stop_handle);
        });
    let agent_port = match source {
        "group host" => {
            let ep = endpoint().map_err(|e| e.message)?;
            let url = format!("http://127.0.0.1:{}/v1/update/manifest", ep.port)
                .parse()
                .map_err(|e: url::ParseError| e.to_string())?;
            b = b
                .no_proxy()
                .endpoints(vec![url])
                .map_err(|e| e.to_string())?
                .header("Authorization", format!("Bearer {}", ep.token))
                .map_err(|e| e.to_string())?;
            Some(ep.port)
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
            None
        }
    };
    let found = b
        .build()
        .map_err(|e| e.to_string())?
        .check()
        .await
        .map_err(|e| e.to_string())?;
    if let Some(u) = &found {
        let allowed = match agent_port {
            Some(port) => is_agent_asset(&u.download_url, port),
            None => u.download_url.scheme() == "https",
        };
        if !allowed {
            return Err("refused: the installer URL does not match the update source".into());
        }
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
    let (group, online) = tokio::join!(
        check_source(&app, "group host"),
        check_source(&app, "online")
    );
    for (source, result) in [("group host", group), ("online", online)] {
        match result {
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
    *pending.release.lock() = best;
    if info.is_none() && errors.len() == 2 {
        return Err(err(errors.join("; ")));
    }
    Ok(info)
}

async fn download_installer(
    app: &AppHandle,
    update: &Update,
    source: &str,
) -> Result<Vec<u8>, UiError> {
    let mut client = reqwest::Client::builder().timeout(DOWNLOAD_TIMEOUT);
    let mut token = None;
    if source == "group host" {
        let ep = endpoint()?;
        if !is_agent_asset(&update.download_url, ep.port) {
            return Err(err("the local agent changed; check for updates again"));
        }
        client = client
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none());
        token = Some(ep.token);
    } else {
        client = client.https_only(true);
    }
    let mut request = client
        .build()
        .map_err(err)?
        .get(update.download_url.clone());
    if let Some(token) = token {
        request = request.bearer_auth(token);
    }
    let mut response = request.send().await.map_err(err)?;
    if !response.status().is_success() {
        return Err(err(format!(
            "Installer download failed ({})",
            response.status()
        )));
    }
    let total = response.content_length();
    if total.is_some_and(|size| size > MAX_INSTALLER_BYTES) {
        return Err(err("The installer exceeds the download size limit."));
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(err)? {
        let downloaded = (bytes.len() + chunk.len()) as u64;
        if downloaded > MAX_INSTALLER_BYTES {
            return Err(err("The installer exceeds the download size limit."));
        }
        bytes.extend_from_slice(&chunk);
        let _ = app.emit(
            "update-progress",
            Progress::Downloading { downloaded, total },
        );
    }
    Ok(bytes)
}

/// Download the pending release, verify the developer's signature, stop the agent and run
/// the installer; the app restarts on the new version.
#[tauri::command]
pub async fn update_install(
    app: AppHandle,
    pending: State<'_, Pending>,
    version: String,
) -> Result<(), UiError> {
    let _installing = pending
        .installing
        .try_lock()
        .map_err(|_| err("an update is already in progress"))?;
    let (update, source) = pending
        .release
        .lock()
        .clone()
        .filter(|(update, _)| update.version == version)
        .ok_or_else(|| err("no update is pending; check again"))?;
    log(&format!("download: {} from the {source}", update.version));
    let bytes = download_installer(&app, &update, source)
        .await
        .inspect_err(|e| {
            log(&format!("download failed: {}", e.message));
        })?;
    let _ = app.emit("update-progress", Progress::Verifying);
    // The Windows before-exit callback waits synchronously for the agent. Running it
    // on a Tokio worker would panic when stop_agent uses its own runtime.
    let result = tokio::task::spawn_blocking(move || {
        update.verify(&bytes)?;
        log(&format!(
            "verified: {} bytes signed by the developer key; installing",
            bytes.len()
        ));
        let _ = app.emit("update-progress", Progress::Installing);
        update.install(bytes)
    })
    .await;
    match result {
        Ok(Ok(())) => {}
        Ok(Err(e)) => {
            log(&format!("install failed: {e}"));
            return Err(err(e));
        }
        Err(e) => {
            log(&format!("installer task failed: {e}"));
            return Err(err(e));
        }
    }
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
            Ok(Some(info)) => {
                if let Err(e) = update_install(app.clone(), pending, info.version).await {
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
    fn group_updates_require_the_agents_installer_route() {
        let url = url::Url::parse("http://127.0.0.1:47700/v1/update/files/Ncompute.exe").unwrap();
        assert!(super::is_agent_asset(&url, 47700));
        assert!(!super::is_agent_asset(&url, 47701));
        assert!(!super::is_agent_asset(
            &url.join("/v1/status").unwrap(),
            47700
        ));
        assert!(!super::is_agent_asset(
            &url::Url::parse("https://example.invalid/v1/update/files/Ncompute.exe").unwrap(),
            47700
        ));
    }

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
