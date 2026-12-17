//! Local commands for a headless worker. The daemon owns its device identity and session.

use anyhow::Context;
use nc_api::ApiError;
use nc_api::local::{AgentEndpointFile, EmergencyStopResponse, StatusResponse, TelemetryLatest};
use nc_core::policy::SharingPolicy;
use reqwest::{Method, RequestBuilder};
use serde::de::DeserializeOwned;
use std::io::{BufRead, Read};
use std::path::Path;
use std::time::Duration;

pub const CPU_IMAGE: &str = "ncompute/worker-python:3.12-cpu";

pub fn limit_policy(policy: &mut SharingPolicy) {
    policy.gpus.clear();
    policy.workloads.allow_gpu = false;
    policy.workloads.allowed_images = vec![CPU_IMAGE.to_owned()];
}

#[derive(Debug, clap::Subcommand)]
pub enum Command {
    /// Join a group and opt in to CPU sharing. Reads the join code from standard input.
    Join {
        #[arg(long)]
        name: String,
    },
    /// Show group and engine connectivity, sharing state, and shared CPU and memory limits.
    Status,
    /// Stop this worker's jobs immediately and keep resource sharing off.
    Pause,
    /// Turn resource sharing back on using the saved limits.
    Resume,
}

#[allow(
    clippy::print_stdout,
    reason = "interactive commands report results on the terminal"
)]
pub async fn run(dir: &Path, command: Command) -> anyhow::Result<()> {
    let endpoint: AgentEndpointFile = serde_json::from_slice(
        &std::fs::read(dir.join("agent.json"))
            .context("Start the worker before running this command.")?,
    )
    .context("The worker's local endpoint is unreadable.")?;
    let client = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(90))
        .build()?;
    let local = |method, path| {
        client
            .request(method, format!("http://127.0.0.1:{}{path}", endpoint.port))
            .bearer_auth(&endpoint.token)
    };
    match command {
        Command::Join { name } => {
            let name = name.trim();
            anyhow::ensure!(
                !name.is_empty()
                    && name.chars().count() <= 60
                    && !name.chars().any(char::is_control),
                "Enter a name of 1 to 60 characters."
            );
            let code = tokio::task::spawn_blocking(|| {
                let mut code = String::new();
                std::io::stdin().lock().take(1024).read_line(&mut code)?;
                Ok::<_, std::io::Error>(code)
            })
            .await??;
            let code = code.trim();
            crate::joincode::JoinCode::decode(code)?;
            let room: nc_api::control::RoomView = response(
                local(Method::POST, "/v1/onboard/join").json(&serde_json::json!({
                    "join_code": code, "display_name": name, "share_gpu": false
                })),
            )
            .await?;
            println!(
                "Joined {}. This device can receive jobs within its sharing limits.",
                room.name
            );
        }
        Command::Status => {
            let status: StatusResponse = response(local(Method::GET, "/v1/status")).await?;
            let policy: SharingPolicy = response(local(Method::GET, "/v1/sharing")).await?;
            let group = if status.control_plane.connected {
                "connected"
            } else if status.control_plane.url.is_some() {
                "reconnecting"
            } else {
                "waiting for a join code"
            };
            println!("Device: {}", status.device_name);
            println!("Group: {group}");
            println!(
                "Engine: {}",
                if status.sandbox.available {
                    "reachable"
                } else {
                    "unavailable"
                }
            );
            let images: Vec<serde_json::Value> = response(local(Method::GET, "/v1/images")).await?;
            if let Some(image) = images.iter().find(|image| image["reference"] == CPU_IMAGE)
                && let Some(state) = image["state"].as_str()
            {
                println!("Python runtime: {state}");
                if let Some(detail) = image["detail"].as_str() {
                    println!("Python runtime details: {detail}");
                }
            }
            println!("Sharing: {}", if policy.enabled { "on" } else { "off" });
            println!(
                "Limits: {} CPU cores, {} MiB RAM",
                policy.cpu.max_cores,
                policy.memory.max_bytes / (1 << 20)
            );
            if let Ok(telemetry) =
                response::<TelemetryLatest>(local(Method::GET, "/v1/telemetry/latest")).await
            {
                let admission = telemetry.health.admission;
                if !admission.allow_new_work {
                    println!("Job admission: paused by hardware health");
                } else if admission.only_checkpointable {
                    match admission.max_new_job_minutes {
                        Some(minutes) => println!(
                            "Job admission: checkpoint-capable jobs or jobs estimated at up to {minutes} minutes"
                        ),
                        None => println!("Job admission: checkpoint-capable jobs only"),
                    }
                }
            }
        }
        Command::Pause => {
            let result: EmergencyStopResponse =
                response(local(Method::POST, "/v1/emergency-stop")).await?;
            println!(
                "Stopped {} job(s). Sharing is off.",
                result.stopped_workloads
            );
        }
        Command::Resume => {
            let status: StatusResponse = response(local(Method::GET, "/v1/status")).await?;
            anyhow::ensure!(
                status.control_plane.registered,
                "Join a group before starting to share."
            );
            let mut policy: SharingPolicy = response(local(Method::GET, "/v1/sharing")).await?;
            policy.enabled = true;
            let _: SharingPolicy =
                response(local(Method::PUT, "/v1/sharing").json(&policy)).await?;
            println!("Sharing is on.");
        }
    }
    Ok(())
}

async fn response<T: DeserializeOwned>(request: RequestBuilder) -> anyhow::Result<T> {
    let response = request
        .send()
        .await
        .context("Could not reach the local worker.")?;
    let status = response.status();
    if !status.is_success() {
        let message = response.json::<ApiError>().await.map(|e| e.message);
        anyhow::bail!(
            "{}",
            message.unwrap_or_else(|_| format!("The worker returned {status}."))
        );
    }
    response
        .json()
        .await
        .context("Unexpected reply from the local worker.")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cpu_worker_restricts_images_without_opt_in_or_quota_changes() {
        let mut policy = SharingPolicy::default();
        policy.cpu.max_cores = 2;
        policy.workloads.allow_gpu = true;
        policy.workloads.allowed_images = vec!["ncompute/worker-*".into()];

        limit_policy(&mut policy);

        assert!(!policy.enabled);
        assert_eq!(policy.cpu.max_cores, 2);
        assert!(policy.workloads.image_allowed(CPU_IMAGE));
        assert!(
            !policy
                .workloads
                .image_allowed("ncompute/worker-pytorch:2.14.1-cpu")
        );
        assert!(!policy.workloads.allow_gpu);
    }
}
