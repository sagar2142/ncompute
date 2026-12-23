//! Sandboxed workload execution (ADR-0004).
//!
//! Every workload runs in an OCI container created through the Docker Engine API with a
//! fixed hardening baseline that callers cannot weaken:
//!
//! - `--cap-drop=ALL`, `no-new-privileges`, read-only root filesystem, non-root user
//! - CPU (`NanoCpus`), memory (no swap), and PID limits
//! - `--init` (tini) as PID 1 so signals reach the workload
//! - no network unless the owner allows it, and then only through the egress proxy
//!   ([`egress`]): public HTTP(S), never the owner's LAN, this host or metadata addresses
//! - the only host mounts are the per-job workspace directories under the agent's data
//!   directory: `/nc/in` (read-only), `/nc/out`, `/nc/ckpt`, `/nc/control` (read-only);
//!   package environments come from engine volumes, read-only ([`volumes`])
//!
//! On Windows the engine runs inside the WSL2 VM, so a container escape still lands in a VM
//! rather than on the Windows host. Two engines are supported ([`Endpoint`]):
//!
//! - the **Ncompute engine** (ADR-0017): a private WSL2 distro the desktop app installs,
//!   reached over mutual TLS on 127.0.0.1 with per-start certificates. Job folders cross
//!   into it through one mount ([`EngineLayout::path_map`]); GPUs are CDI devices.
//! - the **local Docker engine** (Docker Desktop, or Docker Engine on Linux): development
//!   and CI.

pub mod egress;
mod handover;
pub mod protocol;
pub mod relay;
pub mod volumes;

use bollard::Docker;
use bollard::container::{
    Config, CreateContainerOptions, InspectContainerOptions, KillContainerOptions,
    ListContainersOptions, LogOutput, LogsOptions, RemoveContainerOptions, StatsOptions,
    StopContainerOptions,
};
use bollard::image::CreateImageOptions;
use bollard::models::{DeviceRequest, HostConfig, HostConfigLogConfig, Mount, MountTypeEnum};
pub use egress::{EGRESS_IMAGE, NetworkAccess};
use futures::StreamExt;
pub use handover::WRITABLE;
pub use protocol::{TaskEvent, WorkloadEvent, parse_line};
use serde::Serialize;
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::mpsc;
pub use volumes::VolumeMount;

pub const LABEL_MANAGED: &str = "com.ncompute.managed";
pub const LABEL_JOB: &str = "com.ncompute.job";
pub const LABEL_EPOCH: &str = "com.ncompute.epoch";
/// Identifies the agent instance (device) that owns the container, so several agents can
/// share one engine without touching each other's workloads.
pub const LABEL_OWNER: &str = "com.ncompute.owner";
/// UID:GID the workload runs as (nobody).
pub const SANDBOX_USER: &str = "65534:65534";
/// Image label: the bundled SDK waits in `restore()` when started as a pre-warmed migration
/// destination (`NC_RESTORE_WAIT`). Images without it are migrated cold.
pub const LABEL_PREWARM: &str = "com.ncompute.prewarm";
/// Multi-gigabyte runtime archives can take several minutes to open or extract.
const IMAGE_ARCHIVE_TIMEOUT: Duration = Duration::from_secs(15 * 60);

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
    /// The share of the card's memory the job may use (0 to 1), if less than all of it.
    /// Docker cannot cap graphics memory; PyTorch can (see [`limits_gpu_memory`]).
    pub gpu_memory_fraction: Option<f64>,
    pub network: NetworkAccess,
    /// Host directory that holds `in/`, `out/`, `ckpt/`, `control/`.
    pub workspace: PathBuf,
    /// Filled volumes, read-only. A target under `/nc/in` needs that (empty) folder in `in/`.
    pub volumes: Vec<VolumeMount>,
    /// A writable folder on the engine's own disk, gone with the container (`NC_BUILD_DIR`).
    pub scratch: bool,
    /// Owner label value (the agent's device fingerprint).
    pub owner: String,
}

/// Every image of this app carries it.
pub const LABEL_OURS: &str = "com.ncompute.sandbox=1";
/// Names the runtime of a job image, like "ncompute worker (PyTorch 2.14.1, cu130)".
const LABEL_TITLE: &str = "org.opencontainers.image.title";

/// Whether the image's PyTorch takes a memory limit from its environment. An older one refuses
/// to start with a setting it does not know (seen with 2.5.1), so it must not be given one.
fn limits_gpu_memory(title: &str) -> bool {
    let version = title.split_once("PyTorch ").map(|(_, v)| v);
    let mut parts = version.unwrap_or_default().split('.').map(|p| {
        let digits = p.find(|c: char| !c.is_ascii_digit()).unwrap_or(p.len());
        p[..digits].parse::<u32>().ok()
    });
    matches!((parts.next().flatten(), parts.next().flatten()), (Some(major), Some(minor)) if (major, minor) >= (2, 14))
}

/// Tell PyTorch how much of the card it may use. A job that needs more fails with PyTorch's
/// "out of memory", which names the limit, and leaves the owner's programs their memory. What
/// the job set for the allocator itself stays; the limit comes last, so it wins.
fn limit_gpu_memory(env: &mut Vec<String>, fraction: f64) {
    const NAMES: [&str; 2] = ["PYTORCH_ALLOC_CONF=", "PYTORCH_CUDA_ALLOC_CONF="];
    let own = NAMES
        .iter()
        .find_map(|n| env.iter().find_map(|e| e.strip_prefix(n)))
        .filter(|v| !v.is_empty())
        .map(|v| format!("{v},"))
        .unwrap_or_default();
    env.retain(|e| !NAMES.iter().any(|n| e.starts_with(n)));
    let fraction = fraction.clamp(0.0, 1.0);
    env.push(format!(
        "PYTORCH_ALLOC_CONF={own}per_process_memory_fraction:{fraction:.4}"
    ));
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

/// Create the standard layout in a dedicated job directory.
pub fn prepare_workspace(root: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(root)?;
        set_workspace_mode(root, 0o700)?;
    }
    for d in ["in", "out", "ckpt", "control"] {
        std::fs::create_dir_all(root.join(d))?;
    }
    // Linux bind mounts keep the host permissions. The sandbox UID must be able to
    // write these two mounts, while only the host owner can traverse the job directory.
    #[cfg(unix)]
    for d in ["out", "ckpt"] {
        set_workspace_mode(&root.join(d), 0o1777)?;
    }
    Ok(())
}

#[cfg(unix)]
fn set_workspace_mode(path: &Path, mode: u32) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    if !std::fs::symlink_metadata(path)?.is_dir() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "workspace path must be a directory",
        ));
    }
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))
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

/// Where the engine API is.
#[derive(Debug, Clone)]
pub enum Endpoint {
    /// The local Docker engine (Docker Desktop's named pipe, or the unix socket).
    LocalDefault,
    /// An engine reached over mutual TLS: the Ncompute engine (ADR-0017). `addr` is
    /// `127.0.0.1:<port>`; the certificate files are the agent's per-start client identity
    /// and the CA that signed the engine's server certificate.
    Tls {
        addr: String,
        client_key: PathBuf,
        client_cert: PathBuf,
        ca: PathBuf,
    },
}

/// How the engine sees this host.
#[derive(Debug, Clone, Default)]
pub struct EngineLayout {
    /// Host directory -> its path inside the engine. Job workspaces must live under it (the
    /// Ncompute engine sees only this one host folder). `None`: host paths are used as-is.
    pub path_map: Option<(PathBuf, String)>,
    /// GPUs are requested as the CDI device `nvidia.com/gpu=all` (and narrowed to the
    /// granted GPU with `CUDA_VISIBLE_DEVICES`) instead of the `--gpus` device request.
    pub gpu_cdi: bool,
}

impl EngineLayout {
    /// The engine-side path of a host path.
    pub fn engine_path(&self, host: &Path) -> Result<String, ExecError> {
        let Some((root, inside)) = &self.path_map else {
            return Ok(host.to_string_lossy().into_owned());
        };
        let rel = host.strip_prefix(root).map_err(|_| {
            ExecError::Invalid(format!(
                "{} is outside the folder the engine can see",
                host.display()
            ))
        })?;
        let mut out = inside.trim_end_matches('/').to_string();
        for c in rel.components() {
            match c {
                std::path::Component::Normal(p) => {
                    out.push('/');
                    out.push_str(&p.to_string_lossy());
                }
                _ => return Err(ExecError::Invalid("unexpected path component".into())),
            }
        }
        Ok(out)
    }
}

#[derive(Debug, Clone)]
pub struct Sandbox {
    docker: Docker,
    layout: EngineLayout,
    /// Serializes egress proxy (re)creation and job network setup.
    egress_lock: Arc<tokio::sync::Mutex<()>>,
}

impl Sandbox {
    /// The local Docker engine (development, CI, and devices without the Ncompute engine).
    pub async fn connect() -> Result<Self, ExecError> {
        Self::connect_to(&Endpoint::LocalDefault, EngineLayout::default()).await
    }

    pub async fn connect_to(endpoint: &Endpoint, layout: EngineLayout) -> Result<Self, ExecError> {
        // bollard builds its TLS client with rustls' process-wide default provider. Two are
        // compiled in (ring and aws-lc, ADR-0026), so rustls picks neither and panics: the
        // Ncompute engine then stayed "starting" for good. An error means one is set already.
        if matches!(endpoint, Endpoint::Tls { .. }) {
            let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
        }
        let docker = match endpoint {
            Endpoint::LocalDefault => Docker::connect_with_local_defaults()?,
            Endpoint::Tls {
                addr,
                client_key,
                client_cert,
                ca,
            } => Docker::connect_with_ssl(
                addr,
                client_key,
                client_cert,
                ca,
                120,
                bollard::API_DEFAULT_VERSION,
            )?,
        };
        docker
            .ping()
            .await
            .map_err(|e| ExecError::Unavailable(e.to_string()))?;
        Ok(Self {
            docker,
            layout,
            egress_lock: Arc::new(tokio::sync::Mutex::new(())),
        })
    }

    pub fn layout(&self) -> &EngineLayout {
        &self.layout
    }

    fn mount(&self, source: &Path, target: &str, read_only: bool) -> Result<Mount, ExecError> {
        Ok(Mount {
            target: Some(target.to_string()),
            source: Some(self.layout.engine_path(source)?),
            typ: Some(MountTypeEnum::BIND),
            read_only: Some(read_only),
            ..Default::default()
        })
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
            gpu_capable: runtimes_nvidia || desktop || self.layout.gpu_cdi,
        })
    }

    pub async fn has_image(&self, image: &str) -> bool {
        self.docker.inspect_image(image).await.is_ok()
    }

    /// The names of the local images under `prefix` (`ncompute/`).
    pub async fn images_named(&self, prefix: &str) -> Result<Vec<String>, ExecError> {
        let list = self
            .docker
            .list_images::<String>(Some(bollard::image::ListImagesOptions {
                filters: [("reference".to_owned(), vec![format!("{prefix}*")])].into(),
                ..Default::default()
            }))
            .await?;
        Ok(list
            .into_iter()
            .flat_map(|i| i.repo_tags)
            .filter(|name| name.starts_with(prefix))
            .collect())
    }

    /// A label of a local image (`None` if the image or the label is missing).
    pub async fn image_label(&self, image: &str, key: &str) -> Option<String> {
        self.docker
            .inspect_image(image)
            .await
            .ok()?
            .config?
            .labels?
            .get(key)
            .cloned()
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
        let net = match &spec.network {
            NetworkAccess::None => None,
            NetworkAccess::Proxied { allow } => Some(
                self.prepare_job_network(&spec.owner, &spec.name, &spec.job_id, allow)
                    .await?,
            ),
        };
        let r = self.launch_on(spec, net.as_deref()).await;
        if r.is_err()
            && let Some(n) = &net
        {
            self.remove_job_network(&spec.owner, n).await;
        }
        r
    }

    async fn launch_on(
        &self,
        spec: &SandboxSpec,
        net: Option<&str>,
    ) -> Result<RunningTask, ExecError> {
        let ws = &spec.workspace;
        let mut labels = HashMap::new();
        labels.insert(LABEL_MANAGED.to_string(), "true".to_string());
        labels.insert(LABEL_JOB.to_string(), spec.job_id.clone());
        labels.insert(LABEL_EPOCH.to_string(), spec.epoch.to_string());
        labels.insert(LABEL_OWNER.to_string(), spec.owner.clone());
        let mut env: Vec<String> = spec.env.iter().map(|(k, v)| format!("{k}={v}")).collect();
        env.push(format!("NC_JOB_ID={}", spec.job_id));
        env.push(format!("NC_EPOCH={}", spec.epoch));
        if net.is_some() {
            env.extend(egress::proxy_env());
        }
        if spec.scratch {
            env.push(format!("NC_BUILD_DIR={}", volumes::SCRATCH_DIR));
        }
        if let Some(fraction) = spec.gpu_memory_fraction
            && self
                .image_label(&spec.image, LABEL_TITLE)
                .await
                .is_some_and(|title| limits_gpu_memory(&title))
        {
            limit_gpu_memory(&mut env, fraction);
        }
        if self.layout.gpu_cdi
            && let Some(u) = &spec.gpu_uuid
        {
            // The CDI device exposes every GPU WSL knows; CUDA sees only the granted one.
            env.push(format!("CUDA_VISIBLE_DEVICES={u}"));
        }
        let mut tmpfs = HashMap::new();
        tmpfs.insert(
            "/tmp".to_string(),
            "rw,noexec,nosuid,size=268435456".to_string(),
        );

        let mut mounts = vec![
            self.mount(&ws.join("in"), "/nc/in", true)?,
            self.mount(&ws.join("out"), "/nc/out", false)?,
            self.mount(&ws.join("ckpt"), "/nc/ckpt", false)?,
            self.mount(&ws.join("control"), "/nc/control", true)?,
        ];
        mounts.extend(spec.volumes.iter().map(VolumeMount::mount));
        if spec.scratch {
            mounts.push(volumes::scratch_mount());
        }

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
            log_config: Some(HostConfigLogConfig {
                typ: Some("json-file".into()),
                config: Some(HashMap::from([
                    ("max-size".into(), "10m".into()),
                    ("max-file".into(), "2".into()),
                ])),
            }),
            network_mode: Some(net.unwrap_or("none").to_string()),
            mounts: Some(mounts),
            device_requests: spec.gpu_uuid.as_ref().map(|u| {
                vec![if self.layout.gpu_cdi {
                    DeviceRequest {
                        driver: Some("cdi".into()),
                        device_ids: Some(vec!["nvidia.com/gpu=all".into()]),
                        ..Default::default()
                    }
                } else {
                    DeviceRequest {
                        device_ids: Some(vec![u.clone()]),
                        capabilities: Some(vec![vec!["gpu".into()]]),
                        ..Default::default()
                    }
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
            network_disabled: Some(net.is_none()),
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
        let started = async {
            if spec.scratch {
                self.prepare_scratch(&created.id).await?;
            }
            Ok(self
                .docker
                .start_container::<String>(&created.id, None)
                .await?)
        }
        .await;
        if let Err(e) = started {
            let _ = self.remove(&created.id).await;
            return Err(e);
        }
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
            let mut partial: [protocol::LogLines; 2] = Default::default();
            while let Some(item) = logs.next().await {
                let (idx, bytes) = match item {
                    Ok(LogOutput::StdOut { message }) | Ok(LogOutput::Console { message }) => {
                        (0, message)
                    }
                    Ok(LogOutput::StdErr { message }) => (1, message),
                    Ok(LogOutput::StdIn { .. }) => continue,
                    Err(_) => break,
                };
                partial[idx].push(&bytes, idx == 1, |event| {
                    let _ = tx.try_send(event);
                });
            }
            for (idx, stream) in partial.iter_mut().enumerate() {
                if let Some(event) = stream.remaining(idx == 1) {
                    let _ = tx.try_send(event);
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

    /// Remove a container (forcefully) and its job network, if it had one.
    pub async fn remove(&self, id: &str) -> Result<(), ExecError> {
        let job_net = self
            .docker
            .inspect_container(id, None::<InspectContainerOptions>)
            .await
            .ok()
            .and_then(|c| {
                let name = c.name?.trim_start_matches('/').to_string();
                let owner = c.config?.labels?.get(LABEL_OWNER).cloned()?;
                let mode = c.host_config?.network_mode?;
                (mode == egress::job_network_name(&name)).then_some((owner, mode))
            });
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
        if let Some((owner, net)) = job_net {
            self.remove_job_network(&owner, &net).await;
        }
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

    /// The local image id (`sha256:...`) of a reference, if present.
    pub async fn image_id(&self, image: &str) -> Option<String> {
        self.docker.inspect_image(image).await.ok()?.id
    }

    /// About how many bytes `docker save` of an image gives.
    pub async fn image_size(&self, image: &str) -> Option<u64> {
        let size = self.docker.inspect_image(image).await.ok()?.size?;
        u64::try_from(size).ok()
    }

    /// `docker save` of one image, to be read by a blocking thread. Call it inside a Tokio
    /// runtime.
    pub fn export_image(&self, image: &str) -> impl std::io::Read + Send + use<> {
        let docker = self.docker.clone().with_timeout(IMAGE_ARCHIVE_TIMEOUT);
        let archive = docker
            .export_image(image)
            .map(|r| r.map_err(std::io::Error::other));
        tokio_util::io::SyncIoBridge::new(tokio_util::io::StreamReader::new(Box::pin(archive)))
    }

    /// `docker load` an image archive from a file (streamed, never fully in memory).
    pub async fn load_image(&self, src: &Path) -> Result<(), ExecError> {
        use bollard::image::ImportImageOptions;
        let f = tokio::fs::File::open(src).await?;
        let body = tokio_util::io::ReaderStream::with_capacity(f, 1 << 20)
            .filter_map(|r| async move { r.ok() });
        let docker = self.docker.clone().with_timeout(IMAGE_ARCHIVE_TIMEOUT);
        let mut s = docker.import_image_stream(ImportImageOptions { quiet: true }, body, None);
        while let Some(r) = s.next().await {
            let info = r?;
            if let Some(e) = info.error {
                return Err(ExecError::Invalid(format!("image load: {e}")));
            }
        }
        Ok(())
    }

    /// Remove an image (used when a loaded image fails verification).
    pub async fn remove_image(&self, image: &str) -> Result<(), ExecError> {
        self.docker
            .remove_image(
                image,
                Some(bollard::image::RemoveImageOptions {
                    force: true,
                    noprune: false,
                }),
                None,
            )
            .await?;
        Ok(())
    }

    /// Remove this app's images (those with `label`) that are not in `keep` (image ids): builds
    /// that an update replaced. Every other image stays, and so does one that a container uses.
    /// Returns the removed and how many are left to remove.
    pub async fn remove_old_images(
        &self,
        label: &str,
        keep: &[&str],
    ) -> Result<(Vec<String>, usize), ExecError> {
        let list = self
            .docker
            .list_images::<String>(Some(bollard::image::ListImagesOptions {
                filters: [("label".to_owned(), vec![label.to_owned()])].into(),
                ..Default::default()
            }))
            .await?;
        let (mut removed, mut left) = (Vec::new(), 0);
        for image in list {
            if keep.contains(&image.id.as_str()) {
                continue;
            }
            // By name if it has one: an id with several names is refused.
            let names = if image.repo_tags.is_empty() {
                vec![image.id.clone()]
            } else {
                image.repo_tags
            };
            for name in names {
                match self.docker.remove_image(&name, None, None).await {
                    Ok(_) => removed.push(name),
                    Err(e) => {
                        tracing::debug!(image = %name, error = %e, "old image is still in use");
                        left += 1;
                    }
                }
            }
        }
        Ok((removed, left))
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
