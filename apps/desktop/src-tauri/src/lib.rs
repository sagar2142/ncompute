//! Tauri shell. The web frontend reaches the agent through `agent_request`, which forwards to
//! the local agent's loopback API with the per-install token (ADR-0003); only a chat with a
//! shared model has a command of its own (`chat`), because its answer is streamed.
//! The token never crosses into the web layer, and only `/v1/*` paths on 127.0.0.1 are
//! reachable from the UI.
//!
//! The installed app runs its own agent (bundled next to the app executable) for exactly
//! as long as the app is open: started on launch with the bundled Ncompute engine and
//! pinned image list (ADR-0017), and asked to stop gracefully when the app quits. An agent
//! that is already running (development) is used as it is.

mod chat;
mod files;
mod invite;
mod links;
mod tray;
mod updates;

use nc_api::local::AgentEndpointFile;
use parking_lot::Mutex;
use serde::Serialize;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};
use tauri::Manager;

#[derive(Debug, Serialize)]
pub(crate) struct UiError {
    pub(crate) code: String,
    pub(crate) message: String,
    pub(crate) status: Option<u16>,
}

impl UiError {
    pub(crate) fn new(code: &str, message: impl Into<String>, status: Option<u16>) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
            status,
        }
    }
}

pub(crate) fn agent_data_dir() -> PathBuf {
    if let Ok(d) = std::env::var("NC_AGENT_DATA_DIR") {
        return PathBuf::from(d);
    }
    directories::ProjectDirs::from("com", "Ncompute", "Ncompute")
        .map(|d| d.data_local_dir().join("agent"))
        .unwrap_or_else(|| PathBuf::from(".ncompute/agent"))
}

pub(crate) fn endpoint() -> Result<AgentEndpointFile, UiError> {
    let path = agent_data_dir().join("agent.json");
    let text = std::fs::read_to_string(&path).map_err(|_| {
        UiError::new(
            "AGENT_OFFLINE",
            format!("nc-agent is not running (no {})", path.display()),
            None,
        )
    })?;
    serde_json::from_str(&text)
        .map_err(|e| UiError::new("AGENT_OFFLINE", format!("bad agent.json: {e}"), None))
}

fn valid_path(p: &str) -> bool {
    p.starts_with("/v1/")
        && !p.contains("..")
        && !p.contains("://")
        && !p.contains('#')
        && p.len() < 512
}

struct Http(reqwest::Client);

/// The agent process this app started (None when an agent was already running).
struct OwnAgent(Mutex<Option<Child>>);

fn agent_reachable() -> bool {
    let Ok(ep) = endpoint() else {
        return false;
    };
    let Ok(rt) = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    else {
        return false;
    };
    rt.block_on(async {
        reqwest::Client::builder()
            .timeout(Duration::from_secs(2))
            .no_proxy()
            .build()
            .ok()?
            .get(format!("http://127.0.0.1:{}/v1/status", ep.port))
            .bearer_auth(&ep.token)
            .send()
            .await
            .ok()
            .map(|r| r.status().is_success())
    })
    .unwrap_or(false)
}

/// Start the bundled agent unless one is already running.
fn start_agent(app: &tauri::AppHandle) -> Option<Child> {
    if agent_reachable() {
        return None;
    }
    let exe_dir = std::env::current_exe().ok()?.parent()?.to_path_buf();
    let agent = exe_dir.join(if cfg!(windows) {
        "nc-agent.exe"
    } else {
        "nc-agent"
    });
    if !agent.is_file() {
        eprintln!("no bundled agent at {}", agent.display());
        return None;
    }
    let res = app.path().resource_dir().ok();
    let bundle = res
        .as_ref()
        .map(|r| r.join("engine").join("engine-rootfs.tar.gz"))
        .filter(|p| p.is_file());
    let lock = res
        .as_ref()
        .map(|r| r.join("images.lock.json"))
        .filter(|p| p.is_file());
    let mut cmd = Command::new(&agent);
    match &bundle {
        Some(b) => {
            cmd.arg("--engine")
                .arg("ncompute")
                .arg("--engine-bundle")
                .arg(b);
        }
        None => {
            cmd.arg("--engine").arg("docker");
        }
    }
    if let Some(l) = &lock {
        cmd.arg("--image-lock").arg(l);
    }
    if let Some(bin) = res
        .map(|r| r.join("postgres").join("bin"))
        .filter(|p| p.is_dir())
    {
        cmd.arg("--host-postgres-bin").arg(bin);
    }
    let logs = agent_data_dir().join("logs");
    let _ = std::fs::create_dir_all(&logs);
    let log = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(logs.join("agent.log"))
        .ok();
    match log.as_ref().and_then(|f| f.try_clone().ok()) {
        Some(f) => {
            cmd.stdout(Stdio::from(f));
        }
        None => {
            cmd.stdout(Stdio::null());
        }
    }
    match log {
        Some(f) => {
            cmd.stderr(Stdio::from(f));
        }
        None => {
            cmd.stderr(Stdio::null());
        }
    }
    cmd.stdin(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    // A stale endpoint file from an earlier crash must not be mistaken for the new agent.
    let _ = std::fs::remove_file(agent_data_dir().join("agent.json"));
    match cmd.spawn() {
        Ok(c) => Some(c),
        Err(e) => {
            eprintln!("could not start {}: {e}", agent.display());
            None
        }
    }
}

/// Ask our agent to stop (it checkpoints and stops running work, then its engine); kill it
/// only if it does not exit in time.
pub(crate) fn stop_agent(app: &tauri::AppHandle) {
    let Some(state) = app.try_state::<OwnAgent>() else {
        return;
    };
    let Some(mut child) = state.0.lock().take() else {
        return;
    };
    if let Ok(ep) = endpoint()
        && let Ok(rt) = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
    {
        let _ = rt.block_on(async {
            reqwest::Client::builder()
                .timeout(Duration::from_secs(3))
                .no_proxy()
                .build()
                .ok()?
                .post(format!("http://127.0.0.1:{}/v1/agent/shutdown", ep.port))
                .bearer_auth(&ep.token)
                .send()
                .await
                .ok()
        });
    }
    let deadline = Instant::now() + Duration::from_secs(45);
    while Instant::now() < deadline {
        if matches!(child.try_wait(), Ok(Some(_))) {
            return;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    if child.kill().is_ok() {
        let _ = child.wait();
    }
}

#[tauri::command]
async fn agent_request(
    http: tauri::State<'_, Http>,
    method: String,
    path: String,
    body: Option<serde_json::Value>,
) -> Result<serde_json::Value, UiError> {
    if !valid_path(&path) {
        return Err(UiError::new("INVALID", "path not allowed", None));
    }
    let m = match method.as_str() {
        "GET" => reqwest::Method::GET,
        "POST" => reqwest::Method::POST,
        "PUT" => reqwest::Method::PUT,
        "DELETE" => reqwest::Method::DELETE,
        _ => return Err(UiError::new("INVALID", "method not allowed", None)),
    };
    let ep = endpoint()?;
    let mut req = http
        .0
        .request(m, format!("http://127.0.0.1:{}{}", ep.port, path))
        .bearer_auth(&ep.token);
    if matches!(
        path.as_str(),
        "/v1/onboard/host" | "/v1/onboard/backup" | "/v1/onboard/restore"
    ) {
        req = req.timeout(Duration::from_secs(150));
    }
    if let Some(b) = body.filter(|b| !b.is_null()) {
        req = req.json(&b);
    }
    let resp = req.send().await.map_err(|e| {
        UiError::new(
            "AGENT_OFFLINE",
            format!("nc-agent not reachable: {e}"),
            None,
        )
    })?;
    let status = resp.status();
    let bytes = resp
        .bytes()
        .await
        .map_err(|e| UiError::new("AGENT_OFFLINE", e.to_string(), None))?;
    let value: serde_json::Value = if bytes.is_empty() {
        serde_json::Value::Null
    } else {
        serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null)
    };
    if status.is_success() {
        Ok(value)
    } else {
        let code = value
            .get("code")
            .and_then(|c| c.as_str())
            .unwrap_or("HTTP")
            .to_string();
        let message = value
            .get("message")
            .and_then(|c| c.as_str())
            .unwrap_or(status.canonical_reason().unwrap_or("error"))
            .to_string();
        Err(UiError {
            code,
            message,
            status: Some(status.as_u16()),
        })
    }
}

pub fn run() {
    let http = reqwest::Client::builder()
        .timeout(Duration::from_secs(30))
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap_or_default();
    let app = tauri::Builder::default()
        // First: a second start (the Start menu, or an invite link while the app runs) brings
        // this window forward and hands it the link, instead of starting another app and agent.
        .plugin(tauri_plugin_single_instance::init(|app, args, _cwd| {
            invite::open(app, args);
            if let Some(window) = app.get_webview_window("main") {
                let _ = window.unminimize();
                let _ = window.show();
                let _ = window.set_focus();
            }
        }))
        .plugin(tauri_plugin_deep_link::init())
        .plugin(tauri_plugin_updater::Builder::new().build())
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_notification::init())
        .manage(Http(http))
        .manage(chat::Running::default())
        .manage(updates::Pending::default())
        .manage(OwnAgent(Mutex::new(None)))
        .manage(invite::Pending::default())
        .manage(tray::Preferences::load())
        .on_window_event(tray::window_event)
        .setup(|app| {
            // Invite links open this app: register `ncompute://` for this user (no administrator
            // rights), pointing at this executable, then take a link this start was given.
            #[cfg(windows)]
            {
                use tauri_plugin_deep_link::DeepLinkExt;
                if let Err(e) = app.deep_link().register_all() {
                    eprintln!("invite links are unavailable: {e}");
                }
            }
            invite::open(app.handle(), std::env::args().skip(1));
            if let Err(e) = tray::install(app.handle()) {
                eprintln!("system tray is unavailable: {e}");
            }
            let handle = app.handle().clone();
            // Off the UI thread: the window shows "starting" until the agent answers.
            std::thread::spawn(move || {
                let child = start_agent(&handle);
                if let Some(state) = handle.try_state::<OwnAgent>() {
                    *state.0.lock() = child;
                }
            });
            updates::set_app_version(app.package_info().version.to_string());
            updates::auto_install_for_tests(app.handle());
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            agent_request,
            chat::chat_send,
            chat::chat_stop,
            tray::tray_preference,
            updates::update_check,
            updates::update_install,
            updates::app_version,
            files::import_cuda_runtime,
            files::save_job_file,
            invite::take_invite,
            links::open_local_url
        ])
        .build(tauri::generate_context!())
        .unwrap_or_else(|e| {
            eprintln!("ncompute desktop failed to start: {e}");
            std::process::exit(1);
        });
    app.run(|handle, event| {
        if let tauri::RunEvent::Exit = event {
            stop_agent(handle);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::valid_path;

    #[test]
    fn path_allowlist() {
        assert!(valid_path("/v1/status"));
        assert!(valid_path("/v1/telemetry/history?seconds=900"));
        assert!(!valid_path("/v2/status"));
        assert!(!valid_path("/v1/../admin"));
        assert!(!valid_path("http://evil/v1/x"));
        assert!(!valid_path("/v1/x#frag"));
    }
}
