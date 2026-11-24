//! Agent configuration: CLI flags override `<data_dir>/agent.toml`, which overrides defaults.

use anyhow::Context;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AgentConfig {
    pub device_name: String,
    /// Local API port on 127.0.0.1. 0 = ephemeral.
    pub api_port: u16,
    /// QUIC peer fabric UDP bind address. The installer opens this port in the OS firewall.
    pub quic_bind: String,
    /// Development and LAN testing only: accept a plain-`http://` control plane at a private
    /// IPv4 address (10/8, 172.16/12, 192.168/16). Session tokens then cross the local
    /// network unencrypted. Off by default; production control planes use `https://`.
    pub allow_http_lan: bool,
    pub telemetry: TelemetryConfig,
    pub control: ControlConfig,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct TelemetryConfig {
    /// Sampling interval while active or not HEALTHY.
    pub fast_interval_ms: u32,
    /// Relaxed interval after `idle_after_s` of idle + HEALTHY.
    pub idle_interval_ms: u32,
    pub idle_after_s: u32,
    /// In-memory history length (samples).
    pub history_len: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct ControlConfig {
    pub heartbeat_interval_s: u32,
    pub request_timeout_s: u32,
}

impl Default for AgentConfig {
    fn default() -> Self {
        Self {
            device_name: default_device_name(),
            api_port: 47610,
            quic_bind: "0.0.0.0:47620".into(),
            allow_http_lan: false,
            telemetry: TelemetryConfig::default(),
            control: ControlConfig::default(),
        }
    }
}

impl Default for TelemetryConfig {
    fn default() -> Self {
        Self {
            fast_interval_ms: 2000,
            idle_interval_ms: 5000,
            idle_after_s: 60,
            history_len: 900,
        }
    }
}

impl Default for ControlConfig {
    fn default() -> Self {
        Self {
            heartbeat_interval_s: 5,
            request_timeout_s: 10,
        }
    }
}

fn default_device_name() -> String {
    sysinfo_hostname().unwrap_or_else(|| "ncompute-device".into())
}

fn sysinfo_hostname() -> Option<String> {
    std::env::var("COMPUTERNAME")
        .ok()
        .or_else(|| std::env::var("HOSTNAME").ok())
}

impl AgentConfig {
    pub fn load(data_dir: &Path) -> anyhow::Result<Self> {
        let path = data_dir.join("agent.toml");
        if !path.exists() {
            return Ok(Self::default());
        }
        let text = std::fs::read_to_string(&path)
            .with_context(|| format!("reading {}", path.display()))?;
        toml::from_str(&text).with_context(|| format!("parsing {}", path.display()))
    }
}

/// Default per-user data directory, e.g. `%LOCALAPPDATA%\Ncompute\agent` on Windows,
/// `~/.local/share/ncompute/agent` on Linux.
pub fn default_data_dir() -> PathBuf {
    directories::ProjectDirs::from("com", "Ncompute", "Ncompute")
        .map(|d| d.data_local_dir().join("agent"))
        .unwrap_or_else(|| PathBuf::from(".ncompute/agent"))
}
