//! Tauri shell. The web frontend calls exactly one command, `agent_request`, which
//! forwards to the local agent's loopback API with the per-install token (ADR-0003).
//! The token never crosses into the web layer, and only `/v1/*` paths on 127.0.0.1 are
//! reachable from the UI.

use nc_api::local::AgentEndpointFile;
use serde::Serialize;
use std::path::PathBuf;
use std::time::Duration;

#[derive(Debug, Serialize)]
struct UiError {
    code: String,
    message: String,
    status: Option<u16>,
}

impl UiError {
    fn new(code: &str, message: impl Into<String>, status: Option<u16>) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
            status,
        }
    }
}

fn agent_data_dir() -> PathBuf {
    if let Ok(d) = std::env::var("NC_AGENT_DATA_DIR") {
        return PathBuf::from(d);
    }
    directories::ProjectDirs::from("com", "Ncompute", "Ncompute")
        .map(|d| d.data_local_dir().join("agent"))
        .unwrap_or_else(|| PathBuf::from(".ncompute/agent"))
}

fn endpoint() -> Result<AgentEndpointFile, UiError> {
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
        .build()
        .unwrap_or_default();
    tauri::Builder::default()
        .manage(Http(http))
        .invoke_handler(tauri::generate_handler![agent_request])
        .run(tauri::generate_context!())
        .unwrap_or_else(|e| {
            eprintln!("ncompute desktop failed to start: {e}");
            std::process::exit(1);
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
