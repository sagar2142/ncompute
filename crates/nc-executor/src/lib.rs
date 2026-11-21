//! Sandboxed workload execution (ADR-0004).
//!
//! Every workload runs in an OCI container created through the Docker Engine API with a
//! fixed hardening baseline that callers cannot weaken:
//!
//! - `--cap-drop=ALL`, `no-new-privileges`, read-only root filesystem, non-root user
//! - CPU (`NanoCpus`), memory (no swap), and PID limits
//! - `--init` (tini) as PID 1 so signals reach the workload
//! - network disabled unless explicitly allowed by the owner's policy
//! - the only host mounts are the per-job workspace directories under the agent's data
//!   directory: `/nc/in` (read-only), `/nc/out`, `/nc/ckpt`, `/nc/control` (read-only)
//!
//! On Windows (Docker Desktop) the engine runs inside the WSL2 VM, so a container escape
//! still lands in a VM rather than on the Windows host.

pub mod protocol;

use bollard::Docker;
use bollard::container::{
    Config, CreateContainerOptions, InspectContainerOptions, KillContainerOptions,
    ListContainersOptions, LogOutput, LogsOptions, RemoveContainerOptions, StatsOptions,
    StopContainerOptions,
};
use bollard::image::CreateImageOptions;
use bollard::models::{DeviceRequest, HostConfig, Mount, MountTypeEnum};
use futures::StreamExt;
pub use protocol::{TaskEvent, WorkloadEvent, parse_line};
use serde::Serialize;
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use tokio::sync::mpsc;

pub const LABEL_MANAGED: &str = "com.ncompute.managed";
pub const LABEL_JOB: &str = "com.ncompute.job";
pub const LABEL_EPOCH: &str = "com.ncompute.epoch";
/// Identifies the agent instance (device) that owns the container, so several agents can
/// share one engine without touching each other's workloads.
pub const LABEL_OWNER: &str = "com.ncompute.owner";
/// UID:GID the workload runs as (nobody).
pub const SANDBOX_USER: &str = "65534:65534";

#[derive(Debug, thiserror::Error)]
pub enum ExecError {
    #[error("docker engine: {0}")]
    Docker(#[from] bollard::errors::Error),
    #[error("docker engine unavailable: {0}")]
    Unavailable(String),
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
    #[error("invalid sandbox spec: {0}")]
    Invalid(String),
}

#[derive(Debug, Clone, Serialize)]
pub struct EngineInfo {
    pub version: Option<String>,
    pub os_type: Option<String>,
    pub kernel: Option<String>,
    pub cpus: Option<i64>,
    pub memory_bytes: Option<i64>,
    /// Whether the engine advertises an NVIDIA runtime or is Docker Desktop (which supports
    /// `--gpus` through WSL2). Confirmed per job when the container actually starts.
    pub gpu_capable: bool,
}

#[derive(Debug, Clone)]
pub struct SandboxSpec {
    pub name: String,
    pub image: String,
    /// Arguments passed to the image entrypoint.
    pub args: Vec<String>,
    pub env: BTreeMap<String, String>,
    pub job_id: String,
    pub epoch: u64,
    pub cpu_millicores: u64,
    pub memory_bytes: u64,
    pub pids_limit: i64,
    /// GPU UUID to expose, if the job was granted one.
    pub gpu_uuid: Option<String>,
    pub network: bool,
    /// Host directory that holds `in/`, `out/`, `ckpt/`, `control/`.
    pub workspace: PathBuf,
    /// Owner label value (the agent's device fingerprint).
    pub owner: String,
}

impl SandboxSpec {
    fn validate(&self) -> Result<(), ExecError> {
        if self.cpu_millicores == 0 || self.memory_bytes < 32 * 1024 * 1024 {
            return Err(ExecError::Invalid(
                "cpu must be > 0 and memory ≥ 32 MiB".into(),
            ));
        }
        for d in ["in", "out", "ckpt", "control"] {
            if !self.workspace.join(d).is_dir() {
                return Err(ExecError::Invalid(format!("workspace/{d} missing")));
            }
        }
        Ok(())
    }
}

/// Create the standard workspace layout.
pub fn prepare_workspace(root: &Path) -> std::io::Result<()> {
    for d in ["in", "out", "ckpt", "control"] {
        std::fs::create_dir_all(root.join(d))?;
    }
    Ok(())
}

#[derive(Debug, Clone, Serialize)]
pub struct ExitInfo {
    pub exit_code: i64,
    pub oom_killed: bool,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct Usage {
    pub cpu_millicores: u64,
    pub memory_bytes: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct ManagedContainer {
    pub id: String,
    pub job_id: Option<String>,
    pub epoch: Option<u64>,
    pub running: bool,
}

#[derive(Debug)]
pub struct RunningTask {
    pub container_id: String,
    pub events: mpsc::Receiver<TaskEvent>,
}

#[derive(Debug, Clone)]
pub struct Sandbox {
    docker: Docker,
}

fn mount(source: &Path, target: &str, read_only: bool) -> Mount {
    Mount {
        target: Some(target.to_string()),
        source: Some(source.to_string_lossy().into_owned()),
        typ: Some(MountTypeEnum::BIND),
        read_only: Some(read_only),
        ..Default::default()
    }
}

impl Sandbox {
    pub async fn connect() -> Result<Self, ExecError> {
        let docker = Docker::connect_with_local_defaults()?;
        docker
            .ping()
            .await
            .map_err(|e| ExecError::Unavailable(e.to_string()))?;
        Ok(Self { docker })
    }

    pub async fn info(&self) -> Result<EngineInfo, ExecError> {
        let v = self.docker.version().await?;
        let i = self.docker.info().await?;
        let runtimes_nvidia = i
            .runtimes
            .as_ref()
            .is_some_and(|r| r.contains_key("nvidia"));
        let desktop = i
            .operating_system
            .as_deref()
            .is_some_and(|o| o.contains("Docker Desktop"));
        Ok(EngineInfo {
            version: v.version,
            os_type: i.os_type,
            kernel: i.kernel_version,
            cpus: i.ncpu,
            memory_bytes: i.mem_total,
            gpu_capable: runtimes_nvidia || desktop,
        })
    }

    pub async fn has_image(&self, image: &str) -> bool {
        self.docker.inspect_image(image).await.is_ok()
    }

    /// Pull an image (callers must check the owner's allow-list first).
    pub async fn pull(&self, image: &str) -> Result<(), ExecError> {
        let mut s = self.docker.create_image(
            Some(CreateImageOptions {
                from_image: image.to_string(),
                ..Default::default()
            }),
            None,
            None,
        );
        while let Some(r) = s.next().await {
            r?;
        }
        Ok(())
    }

    /// Create and start a hardened container, then stream its output as events.
    pub async fn launch(&self, spec: &SandboxSpec) -> Result<RunningTask, ExecError> {
        spec.validate()?;
        let ws = &spec.workspace;
        let mut labels = HashMap::new();
        labels.insert(LABEL_MANAGED.to_string(), "true".to_string());
        labels.insert(LABEL_JOB.to_string(), spec.job_id.clone());
        labels.insert(LABEL_EPOCH.to_string(), spec.epoch.to_string());
        labels.insert(LABEL_OWNER.to_string(), spec.owner.clone());
        let mut env: Vec<String> = spec.env.iter().map(|(k, v)| format!("{k}={v}")).collect();
        env.push(format!("NC_JOB_ID={}", spec.job_id));
        env.push(format!("NC_EPOCH={}", spec.epoch));
        let mut tmpfs = HashMap::new();
        tmpfs.insert(
            "/tmp".to_string(),
            "rw,noexec,nosuid,size=268435456".to_string(),
        );

        let host = HostConfig {
            nano_cpus: Some((spec.cpu_millicores as i64) * 1_000_000),
            memory: Some(spec.memory_bytes as i64),
            memory_swap: Some(spec.memory_bytes as i64), // = memory → no swap
            pids_limit: Some(spec.pids_limit),
            cap_drop: Some(vec!["ALL".into()]),
            security_opt: Some(vec!["no-new-privileges:true".into()]),
            readonly_rootfs: Some(true),
            init: Some(true),
            tmpfs: Some(tmpfs),
            network_mode: Some(if spec.network {
                "bridge".into()
            } else {
                "none".into()
            }),
            mounts: Some(vec![
                mount(&ws.join("in"), "/nc/in", true),
                mount(&ws.join("out"), "/nc/out", false),
                mount(&ws.join("ckpt"), "/nc/ckpt", false),
                mount(&ws.join("control"), "/nc/control", true),
            ]),
            device_requests: spec.gpu_uuid.as_ref().map(|u| {
                vec![DeviceRequest {
                    device_ids: Some(vec![u.clone()]),
                    capabilities: Some(vec![vec!["gpu".into()]]),
                    ..Default::default()
                }]
            }),
            ..Default::default()
        };
        let cfg = Config {
            image: Some(spec.image.clone()),
            cmd: Some(spec.args.clone()),
            env: Some(env),
            labels: Some(labels),
            user: Some(SANDBOX_USER.into()),
            working_dir: Some("/nc/out".into()),
            network_disabled: Some(!spec.network),
            host_config: Some(host),
            ..Default::default()
        };
        let created = self
            .docker
            .create_container(
                Some(CreateContainerOptions {
                    name: spec.name.clone(),
                    platform: None,
                }),
                cfg,
            )
            .await?;
        self.docker
            .start_container::<String>(&created.id, None)
            .await?;
        tracing::info!(container = %created.id, job = %spec.job_id, epoch = spec.epoch, "sandbox started");

        let (tx, rx) = mpsc::channel(1024);
        let docker = self.docker.clone();
        let id = created.id.clone();
        tokio::spawn(async move {
            let mut logs = docker.logs(
                &id,
                Some(LogsOptions::<String> {
                    follow: true,
                    stdout: true,
                    stderr: true,
                    ..Default::default()
                }),
            );
            let mut partial: [String; 2] = [String::new(), String::new()];
            while let Some(item) = logs.next().await {
                let (idx, bytes) = match item {
                    Ok(LogOutput::StdOut { message }) | Ok(LogOutput::Console { message }) => {
                        (0, message)
                    }
                    Ok(LogOutput::StdErr { message }) => (1, message),
                    Ok(LogOutput::StdIn { .. }) => continue,
                    Err(_) => break,
                };
                partial[idx].push_str(&String::from_utf8_lossy(&bytes));
                while let Some(nl) = partial[idx].find('\n') {
                    let line: String = partial[idx].drain(..=nl).collect();
                    // Bounded channel: if the agent falls behind, drop output lines rather
                    // than buffer unboundedly. Protocol events are tiny and rarely dropped.
                    let _ = tx.try_send(parse_line(&line, idx == 1));
                }
            }
            for (idx, rest) in partial.iter().enumerate() {
                if !rest.is_empty() {
                    let _ = tx.try_send(parse_line(rest, idx == 1));
                }
            }
        });
        Ok(RunningTask {
            container_id: created.id,
            events: rx,
        })
    }

    /// Wait for exit and report code + OOM status.
    pub async fn wait(&self, id: &str) -> Result<ExitInfo, ExecError> {
        let mut w = self.docker.wait_container::<String>(id, None);
        while let Some(r) = w.next().await {
            // Non-zero exits surface as Err(DockerContainerWaitError); inspect below.
            if r.is_err() {
                break;
            }
        }
        let st = self
            .docker
            .inspect_container(id, None::<InspectContainerOptions>)
            .await?
            .state
            .unwrap_or_default();
        Ok(ExitInfo {
            exit_code: st.exit_code.unwrap_or(-1),
            oom_killed: st.oom_killed.unwrap_or(false),
            error: st.error.filter(|e| !e.is_empty()),
        })
    }

    pub async fn signal(&self, id: &str, signal: &str) -> Result<(), ExecError> {
        self.docker
            .kill_container(id, Some(KillContainerOptions { signal }))
            .await?;
        Ok(())
    }

    /// SIGTERM, then SIGKILL after `grace_s`.
    pub async fn stop(&self, id: &str, grace_s: i64) -> Result<(), ExecError> {
        self.docker
            .stop_container(id, Some(StopContainerOptions { t: grace_s }))
            .await?;
        Ok(())
    }

    pub async fn remove(&self, id: &str) -> Result<(), ExecError> {
        self.docker
            .remove_container(
                id,
                Some(RemoveContainerOptions {
                    force: true,
                    v: true,
                    ..Default::default()
                }),
            )
            .await?;
        Ok(())
    }

    /// One CPU/memory sample (takes ~1 s: the engine needs two readings for CPU).
    pub async fn usage(&self, id: &str) -> Result<Usage, ExecError> {
        let mut s = self.docker.stats(
            id,
            Some(StatsOptions {
                stream: false,
                one_shot: false,
            }),
        );
        let Some(st) = s.next().await.transpose()? else {
            return Ok(Usage::default());
        };
        let cpu_delta = st
            .cpu_stats
            .cpu_usage
            .total_usage
            .saturating_sub(st.precpu_stats.cpu_usage.total_usage);
        let sys_delta = st
            .cpu_stats
            .system_cpu_usage
            .unwrap_or(0)
            .saturating_sub(st.precpu_stats.system_cpu_usage.unwrap_or(0));
        let online = st.cpu_stats.online_cpus.unwrap_or(1).max(1);
        let cpu_millicores = if sys_delta > 0 {
            (cpu_delta as f64 / sys_delta as f64 * online as f64 * 1000.0) as u64
        } else {
            0
        };
        Ok(Usage {
            cpu_millicores,
            memory_bytes: st.memory_stats.usage.unwrap_or(0),
        })
    }

    /// All containers this agent created (for crash recovery / reconciliation).
    pub async fn list_managed(&self, owner: &str) -> Result<Vec<ManagedContainer>, ExecError> {
        let mut filters = HashMap::new();
        filters.insert(
            "label".to_string(),
            vec![
                format!("{LABEL_MANAGED}=true"),
                format!("{LABEL_OWNER}={owner}"),
            ],
        );
        let list = self
            .docker
            .list_containers(Some(ListContainersOptions::<String> {
                all: true,
                filters,
                ..Default::default()
            }))
            .await?;
        Ok(list
            .into_iter()
            .map(|c| {
                let labels = c.labels.unwrap_or_default();
                ManagedContainer {
                    id: c.id.unwrap_or_default(),
                    job_id: labels.get(LABEL_JOB).cloned(),
                    epoch: labels.get(LABEL_EPOCH).and_then(|e| e.parse().ok()),
                    running: c.state.as_deref() == Some("running"),
                }
            })
            .collect())
    }
}

#[cfg(test)]
mod tests;
