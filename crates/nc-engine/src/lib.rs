//! The Ncompute engine (ADR-0017).
//!
//! The desktop app ships `engine-rootfs.tar.gz` (built from `deploy/engine`). On Windows the
//! agent imports it as a WSL2 distro of its own (`ncompute-engine`: per Windows user, no
//! administrator rights) and runs the engine for as long as the agent runs:
//!
//! 1. Fresh TLS material for every start: a CA, a server certificate for 127.0.0.1 and a
//!    client certificate for the agent. The CA key exists only in memory and is dropped
//!    after signing, so nobody can mint another client certificate later.
//! 2. `wsl.exe -d ncompute-engine -u root -e /opt/ncompute/engine-run`; the server
//!    certificate and key, the API port and the agent's job folder go to it on stdin and
//!    stay on a tmpfs inside the VM.
//! 3. The engine mounts only the job folder (Windows drives are not mounted at all), exposes
//!    an NVIDIA GPU as the CDI device `nvidia.com/gpu=all`, and serves the engine API on
//!    127.0.0.1:<port> to TLS clients holding the agent's certificate.
//! 4. Closing stdin stops it, and the agent exiting closes stdin.

use chrono::{DateTime, Utc};
use nc_executor::{Endpoint, EngineLayout, Sandbox};
use serde::Serialize;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, Command};
use tokio::sync::{oneshot, watch};

/// The distro name the desktop app uses.
pub const DISTRO: &str = "ncompute-engine";
/// Where the job folder appears inside the engine.
pub const WORK_MOUNT: &str = "/nc-work";
const READY: &str = "NCOMPUTE-ENGINE READY";
const FAILED: &str = "NCOMPUTE-ENGINE FAILED";
const LOG_MAX_BYTES: u64 = 5 << 20;
/// What an in-place update leaves alone: the engine's data (images, containers, build cache
/// under `daemon.json`'s data-root) and mount points WSL and the engine manage at run time.
const KEEP_ON_UPDATE: &[&str] = &[
    "var/lib/ncompute",
    "nc-work",
    "proc",
    "sys",
    "dev",
    "run",
    "mnt",
];

#[derive(Debug, thiserror::Error)]
pub enum EngineError {
    #[error("{0}")]
    WslMissing(String),
    #[error("the Ncompute engine runs on Windows only (use the local Docker engine)")]
    Unsupported,
    #[error("{0}")]
    Failed(String),
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
    #[error("certificates: {0}")]
    Tls(#[from] rcgen::Error),
}

/// What the engine is doing, for the app.
#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum EngineStatus {
    Checking,
    /// WSL (Windows' built-in virtualization for Linux) is not installed or not enabled.
    WslMissing {
        detail: String,
    },
    /// Hardware virtualization is off in the computer's firmware (BIOS/UEFI): only the
    /// owner can turn it on there; turning WSL on again does not help.
    VirtualizationOff {
        detail: String,
    },
    /// Turning WSL on (the owner approved an administrator prompt).
    EnablingWsl,
    /// WSL was turned on; Windows needs a restart before the engine can run.
    RestartRequired,
    Installing {
        detail: String,
    },
    Starting,
    Running {
        version: String,
        gpu: bool,
        since: DateTime<Utc>,
    },
    Stopping,
    Stopped,
    Failed {
        detail: String,
    },
}

#[derive(Debug, Clone)]
pub struct EngineConfig {
    pub distro: String,
    /// The bundled root filesystem (`engine-rootfs.tar.gz`).
    pub rootfs: PathBuf,
    /// The bundled engine version (`VERSION` next to the root filesystem).
    pub version: String,
    /// The engine's own folder: VM disk (`vm/`), client certificates (`tls/`), log.
    pub dir: PathBuf,
    /// The agent's job folder: the only host folder the engine sees.
    pub work_dir: PathBuf,
}

impl EngineConfig {
    /// Read the version from `VERSION` next to the bundled root filesystem.
    pub fn from_bundle(
        rootfs: PathBuf,
        dir: PathBuf,
        work_dir: PathBuf,
    ) -> Result<Self, EngineError> {
        let version_file = rootfs.with_file_name("VERSION");
        let version = std::fs::read_to_string(&version_file)
            .map_err(|e| {
                EngineError::Failed(format!("engine bundle: {}: {e}", version_file.display()))
            })?
            .trim()
            .to_string();
        if !rootfs.is_file() {
            return Err(EngineError::Failed(format!(
                "engine bundle: {} is missing",
                rootfs.display()
            )));
        }
        Ok(Self {
            distro: DISTRO.into(),
            rootfs,
            version,
            dir,
            work_dir,
        })
    }
}

/// A started engine: a connected sandbox and what it offers.
pub struct Started {
    pub sandbox: Sandbox,
    pub version: String,
    pub gpu: bool,
}

struct Proc {
    child: Child,
    stdin: Option<ChildStdin>,
}

pub struct ManagedEngine {
    cfg: EngineConfig,
    status: watch::Sender<EngineStatus>,
    proc: tokio::sync::Mutex<Option<Proc>>,
}

impl ManagedEngine {
    pub fn new(cfg: EngineConfig) -> Arc<Self> {
        Arc::new(Self {
            cfg,
            status: watch::channel(EngineStatus::Checking).0,
            proc: tokio::sync::Mutex::new(None),
        })
    }

    pub fn config(&self) -> &EngineConfig {
        &self.cfg
    }

    pub fn status(&self) -> EngineStatus {
        self.status.borrow().clone()
    }

    pub fn subscribe(&self) -> watch::Receiver<EngineStatus> {
        self.status.subscribe()
    }

    fn set(&self, s: EngineStatus) {
        self.status.send_replace(s);
    }

    /// Resolves once the engine is no longer running (it crashed, or `stop` was called).
    pub async fn wait_not_running(&self) {
        let mut rx = self.status.subscribe();
        let _ = rx
            .wait_for(|s| !matches!(s, EngineStatus::Running { .. }))
            .await;
    }

    /// Install (first run) or upgrade the distro if needed, then start the engine and
    /// connect to it.
    pub async fn start(&self) -> Result<Started, EngineError> {
        if !cfg!(windows) {
            return Err(EngineError::Unsupported);
        }
        let mut guard = self.proc.lock().await;
        if guard.is_some() {
            return Err(EngineError::Failed("the engine is already running".into()));
        }
        self.set(EngineStatus::Checking);
        if let Err(detail) = wsl_ready().await {
            self.set(missing(&detail));
            return Err(EngineError::WslMissing(detail));
        }
        let r = self.start_inner(&mut guard).await;
        match &r {
            Ok(s) => self.set(EngineStatus::Running {
                version: s.version.clone(),
                gpu: s.gpu,
                since: Utc::now(),
            }),
            Err(EngineError::WslMissing(d)) => self.set(missing(d)),
            Err(e) => self.set(EngineStatus::Failed {
                detail: e.to_string(),
            }),
        }
        r
    }

    async fn start_inner(&self, guard: &mut Option<Proc>) -> Result<Started, EngineError> {
        self.ensure_installed().await?;
        self.set(EngineStatus::Starting);
        std::fs::create_dir_all(&self.cfg.work_dir)?;
        let tls_dir = self.cfg.dir.join("tls");
        std::fs::create_dir_all(&tls_dir)?;
        let tls = TlsMaterial::generate()?;
        let (ca, cert, key) = (
            tls_dir.join("ca.pem"),
            tls_dir.join("cert.pem"),
            tls_dir.join("key.pem"),
        );
        std::fs::write(&ca, &tls.ca_cert)?;
        std::fs::write(&cert, &tls.client_cert)?;
        std::fs::write(&key, &tls.client_key)?;
        let port = free_port()?;

        let mut child = wsl()
            .args([
                "-d",
                &self.cfg.distro,
                "-u",
                "root",
                "-e",
                "/opt/ncompute/engine-run",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        let mut stdin = child.stdin.take();
        let stdout = child.stdout.take();
        let stderr = child.stderr.take();
        let log = self.cfg.dir.join("engine.log");
        rotate_log(&log);
        let (ready_tx, ready_rx) = oneshot::channel::<Result<(bool, String), String>>();
        if let Some(out) = stdout {
            let log = log.clone();
            let status = self.status.clone();
            tokio::spawn(async move {
                let mut ready_tx = Some(ready_tx);
                let mut lines = BufReader::new(out).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    append_log(&log, &line).await;
                    if let Some(rest) = line.strip_prefix(READY) {
                        if let Some(tx) = ready_tx.take() {
                            let _ = tx.send(Ok(parse_ready(rest)));
                        }
                    } else if let Some(rest) = line.strip_prefix(FAILED)
                        && let Some(tx) = ready_tx.take()
                    {
                        let _ = tx.send(Err(rest.trim().to_string()));
                    }
                }
                if let Some(tx) = ready_tx.take() {
                    let _ = tx.send(Err("the engine exited while starting".into()));
                }
                // The process is gone. Unless it was asked to stop, that is a failure.
                status.send_if_modified(|s| {
                    if matches!(s, EngineStatus::Running { .. }) {
                        *s = EngineStatus::Failed {
                            detail: "the engine stopped unexpectedly".into(),
                        };
                        true
                    } else {
                        false
                    }
                });
            });
        }
        if let Some(err) = stderr {
            let log = log.clone();
            tokio::spawn(async move {
                let mut lines = BufReader::new(err).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    append_log(&log, &line).await;
                }
            });
        }
        let params = bundle(&tls, port, &self.cfg.work_dir);
        if let Some(w) = stdin.as_mut() {
            w.write_all(params.as_bytes()).await?;
            w.flush().await?;
        }
        let ready = tokio::time::timeout(Duration::from_secs(180), ready_rx).await;
        let (gpu, version) = match ready {
            Ok(Ok(Ok(v))) => v,
            Ok(Ok(Err(e))) => {
                let _ = child.kill().await;
                return Err(EngineError::Failed(format!(
                    "the engine did not start: {e} (see {})",
                    log.display()
                )));
            }
            _ => {
                let _ = child.kill().await;
                return Err(EngineError::Failed(format!(
                    "the engine did not start in time (see {})",
                    log.display()
                )));
            }
        };
        // A computer told to ignore its GPU never offers it to jobs, whatever the engine found.
        let gpu = gpu && !nc_core::hardware::gpus_ignored();
        *guard = Some(Proc { child, stdin });

        let endpoint = Endpoint::Tls {
            addr: format!("127.0.0.1:{port}"),
            client_key: key,
            client_cert: cert,
            ca,
        };
        let layout = EngineLayout {
            path_map: Some((self.cfg.work_dir.clone(), WORK_MOUNT.to_string())),
            gpu_cdi: gpu,
        };
        // The unix socket appears a moment before the TCP listener and WSL's port forward.
        let mut last = String::new();
        for _ in 0..60 {
            match Sandbox::connect_to(&endpoint, layout.clone()).await {
                Ok(sandbox) => {
                    tracing::info!(%version, gpu, port, "Ncompute engine running");
                    return Ok(Started {
                        sandbox,
                        version,
                        gpu,
                    });
                }
                Err(e) => last = e.to_string(),
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
        drop(guard.take());
        Err(EngineError::Failed(format!(
            "the engine started but its API is not reachable: {last}"
        )))
    }

    async fn ensure_installed(&self) -> Result<(), EngineError> {
        let mut present = distros().await.iter().any(|d| d == &self.cfg.distro);
        if present {
            let v = self.installed_version().await;
            if v.as_deref() != Some(self.cfg.version.as_str()) {
                tracing::info!(installed = ?v, bundled = %self.cfg.version, "updating the Ncompute engine");
                self.set(EngineStatus::Installing {
                    detail: "Updating the engine (job environments stay)".into(),
                });
                // In place first, so job environments survive the update. Anything unexpected
                // falls back to a clean install, which only costs fetching them again.
                match self.update_in_place().await {
                    Ok(()) => {
                        tracing::info!(version = %self.cfg.version, "Ncompute engine updated in place");
                        return Ok(());
                    }
                    Err(e) => {
                        tracing::warn!(error = %e, "in-place engine update failed; installing it again");
                        self.set(EngineStatus::Installing {
                            detail: "Updating the engine".into(),
                        });
                        self.unregister().await?;
                        present = false;
                    }
                }
            }
        }
        if !present {
            self.set(EngineStatus::Installing {
                detail: "Setting up the engine (first run, about a minute)".into(),
            });
            let vm = self.cfg.dir.join("vm");
            let _ = std::fs::remove_dir_all(&vm);
            std::fs::create_dir_all(&vm)?;
            let out = run(
                [
                    OsStr::new("--import"),
                    OsStr::new(&self.cfg.distro),
                    vm.as_os_str(),
                    self.cfg.rootfs.as_os_str(),
                    OsStr::new("--version"),
                    OsStr::new("2"),
                ],
                Duration::from_secs(900),
            )
            .await?;
            if !out.ok {
                let text = out.text();
                if mentions_virtualization(&text) {
                    return Err(EngineError::WslMissing(text));
                }
                return Err(EngineError::Failed(format!(
                    "installing the engine: {text}"
                )));
            }
            let v = self.installed_version().await;
            if v.as_deref() != Some(self.cfg.version.as_str()) {
                return Err(EngineError::Failed(format!(
                    "the installed engine reports version {v:?}, expected {}",
                    self.cfg.version
                )));
            }
            tracing::info!(version = %self.cfg.version, "Ncompute engine installed");
        }
        Ok(())
    }

    /// Unpack the bundled root filesystem over the installed one, leaving the engine's data
    /// and run-time mount points alone, then check that the new version answers.
    async fn update_in_place(&self) -> Result<(), EngineError> {
        let _ = run(
            ["--terminate", self.cfg.distro.as_str()],
            Duration::from_secs(60),
        )
        .await;
        let rootfs = std::fs::File::open(&self.cfg.rootfs)?;
        let out = run_with_stdin(
            update_args(&self.cfg.distro),
            rootfs.into(),
            Duration::from_secs(900),
        )
        .await?;
        // The next start reads the new wsl.conf and runs the new binaries.
        let _ = run(
            ["--terminate", self.cfg.distro.as_str()],
            Duration::from_secs(60),
        )
        .await;
        if !out.ok {
            return Err(EngineError::Failed(format!(
                "unpacking the engine update: {}",
                out.text()
            )));
        }
        let v = self.installed_version().await;
        if v.as_deref() != Some(self.cfg.version.as_str()) {
            return Err(EngineError::Failed(format!(
                "after the update the engine reports version {v:?}, expected {}",
                self.cfg.version
            )));
        }
        Ok(())
    }

    async fn installed_version(&self) -> Option<String> {
        let out = run(
            [
                "-d",
                self.cfg.distro.as_str(),
                "-u",
                "root",
                "-e",
                "cat",
                "/opt/ncompute/VERSION",
            ],
            Duration::from_secs(120),
        )
        .await
        .ok()?;
        out.ok.then(|| out.stdout.trim().to_string())
    }

    async fn unregister(&self) -> Result<(), EngineError> {
        let out = run(
            ["--unregister", self.cfg.distro.as_str()],
            Duration::from_secs(300),
        )
        .await?;
        if !out.ok {
            return Err(EngineError::Failed(format!(
                "removing the old engine: {}",
                out.text()
            )));
        }
        let _ = std::fs::remove_dir_all(self.cfg.dir.join("vm"));
        Ok(())
    }

    /// Stop the engine (containers stop with it). Idempotent.
    pub async fn stop(&self) {
        let mut g = self.proc.lock().await;
        let Some(mut p) = g.take() else {
            return;
        };
        self.set(EngineStatus::Stopping);
        drop(p.stdin.take()); // EOF: engine-run stops dockerd and unmounts
        if tokio::time::timeout(Duration::from_secs(30), p.child.wait())
            .await
            .is_err()
        {
            tracing::warn!("the engine did not stop in time; terminating its VM instance");
            let _ = p.child.kill().await;
            let _ = run(
                ["--terminate", self.cfg.distro.as_str()],
                Duration::from_secs(60),
            )
            .await;
        }
        self.set(EngineStatus::Stopped);
    }

    /// Stop and delete the engine with everything in it (images, containers). The next
    /// start installs it again.
    pub async fn remove(&self) -> Result<(), EngineError> {
        self.stop().await;
        if distros().await.iter().any(|d| d == &self.cfg.distro) {
            self.unregister().await?;
        }
        let _ = std::fs::remove_dir_all(self.cfg.dir.join("tls"));
        Ok(())
    }

    /// Turn WSL on behind a Windows administrator prompt: `wsl --install
    /// --no-distribution`, or, on Windows builds whose `wsl.exe` does not know that, the two
    /// Windows features plus `wsl --update`. Reports what Windows answered.
    pub async fn enable_wsl(&self) -> Result<EngineStatus, EngineError> {
        if !cfg!(windows) {
            return Err(EngineError::Unsupported);
        }
        self.set(EngineStatus::EnablingWsl);
        let first = elevated(
            "& (Join-Path $env:SystemRoot 'System32\\wsl.exe') --install --no-distribution; exit $LASTEXITCODE",
        )
        .await;
        let code = match first {
            Some(c) if c != 0 && c != ERROR_CANCELLED && c != REBOOT_REQUIRED => {
                tracing::info!(
                    code = c,
                    "wsl --install failed; turning the Windows features on instead"
                );
                elevated(
                    "$f = 'Microsoft-Windows-Subsystem-Linux','VirtualMachinePlatform'; \
                     foreach ($n in $f) { $r = Enable-WindowsOptionalFeature -Online -FeatureName $n -All -NoRestart -ErrorAction Stop }; \
                     & (Join-Path $env:SystemRoot 'System32\\wsl.exe') --update; exit 0",
                )
                .await
            }
            other => other,
        };
        let next = match code {
            None => EngineStatus::WslMissing {
                detail: "Windows did not run the installer. Try again, or turn on WSL by hand (see the help page).".into(),
            },
            Some(ERROR_CANCELLED) => EngineStatus::WslMissing {
                detail: "The Windows prompt was cancelled. Click Turn on again and choose Yes (an administrator account is needed).".into(),
            },
            Some(0) | Some(REBOOT_REQUIRED) => {
                if wsl_ready().await.is_ok() {
                    EngineStatus::Checking
                } else {
                    EngineStatus::RestartRequired
                }
            }
            Some(c) => EngineStatus::WslMissing {
                detail: format!(
                    "Windows could not turn on WSL (code {c}). Make sure Windows is up to date and connected to the internet, then try again."
                ),
            },
        };
        self.set(next.clone());
        Ok(next)
    }
}

const ERROR_CANCELLED: i32 = 1223;
const REBOOT_REQUIRED: i32 = 3010;

/// Run a PowerShell command elevated (one Windows administrator prompt) and return its
/// exit code; `ERROR_CANCELLED` when the owner declines the prompt, `None` when PowerShell
/// itself could not run.
async fn elevated(command: &str) -> Option<i32> {
    let ps = system32()
        .join("WindowsPowerShell")
        .join("v1.0")
        .join("powershell.exe");
    let inner = command.replace('\'', "''");
    let script = format!(
        "try {{ $p = Start-Process -FilePath '{exe}' -ArgumentList '-NoProfile','-ExecutionPolicy','Bypass','-Command','{inner}' -Verb RunAs -Wait -PassThru -WindowStyle Hidden -ErrorAction Stop; exit $p.ExitCode }} catch {{ exit {ERROR_CANCELLED} }}",
        exe = ps.display(),
    );
    let mut c = Command::new(&ps);
    c.args(["-NoProfile", "-NonInteractive", "-Command", &script])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    no_window(&mut c);
    c.status().await.ok().and_then(|s| s.code())
}

/// The state to show for a missing or unusable WSL.
fn missing(detail: &str) -> EngineStatus {
    if mentions_virtualization(detail) {
        EngineStatus::VirtualizationOff {
            detail: "Virtualization is turned off in this computer's firmware (BIOS/UEFI). Restart into the firmware settings, turn on \"Intel Virtualization Technology\" (VT-x) or \"SVM Mode\" (AMD), save, and open Ncompute again.".into(),
        }
    } else {
        EngineStatus::WslMissing {
            detail: first_line(detail),
        }
    }
}

/// wsl.exe can print its whole usage text on an unknown option: keep the first sentence.
fn first_line(text: &str) -> String {
    let t = text.trim();
    let line = t.lines().next().unwrap_or(t).trim();
    if line.chars().count() > 240 {
        line.chars().take(240).collect::<String>() + "…"
    } else {
        line.to_string()
    }
}

fn system32() -> PathBuf {
    std::env::var_os("SystemRoot")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\Windows"))
        .join("System32")
}

fn no_window(c: &mut Command) {
    #[cfg(windows)]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        c.creation_flags(CREATE_NO_WINDOW);
    }
    #[cfg(not(windows))]
    let _ = c;
}

/// `wsl.exe` by absolute path (no PATH lookup), UTF-8 output, no console window.
fn wsl() -> Command {
    let mut c = Command::new(system32().join("wsl.exe"));
    c.env("WSL_UTF8", "1");
    no_window(&mut c);
    c
}

struct Output {
    ok: bool,
    stdout: String,
    stderr: String,
}

impl Output {
    fn text(&self) -> String {
        let t = format!("{} {}", self.stdout.trim(), self.stderr.trim());
        t.trim().to_string()
    }
}

async fn run<I, S>(args: I, limit: Duration) -> Result<Output, EngineError>
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    let child = wsl()
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()?;
    let out = tokio::time::timeout(limit, child.wait_with_output())
        .await
        .map_err(|_| EngineError::Failed("wsl.exe did not answer in time".into()))??;
    Ok(Output {
        ok: out.status.success(),
        stdout: decode_wsl_output(&out.stdout),
        stderr: decode_wsl_output(&out.stderr),
    })
}

/// `wsl.exe` arguments that unpack a gzipped root filesystem from stdin over `/` in `distro`,
/// as root, without a shell. Exclusions are anchored at the archive root so that, say, `run`
/// does not also skip `usr/.../run`.
fn update_args(distro: &str) -> Vec<String> {
    let mut a: Vec<String> = [
        "-d",
        distro,
        "-u",
        "root",
        "-e",
        "tar",
        "-xzf",
        "-",
        "-C",
        "/",
        "--numeric-owner",
        "--anchored",
    ]
    .into_iter()
    .map(String::from)
    .collect();
    for keep in KEEP_ON_UPDATE {
        a.push(format!("--exclude={keep}"));
        a.push(format!("--exclude=./{keep}"));
    }
    a
}

async fn run_with_stdin<I, S>(args: I, stdin: Stdio, limit: Duration) -> Result<Output, EngineError>
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    let child = wsl()
        .args(args)
        .stdin(stdin)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()?;
    let out = tokio::time::timeout(limit, child.wait_with_output())
        .await
        .map_err(|_| EngineError::Failed("wsl.exe did not answer in time".into()))??;
    Ok(Output {
        ok: out.status.success(),
        stdout: decode_wsl_output(&out.stdout),
        stderr: decode_wsl_output(&out.stderr),
    })
}

/// WSL 2 from the Microsoft Store answers `--version`; the legacy inbox component and a
/// missing WSL do not.
async fn wsl_ready() -> Result<(), String> {
    match run(["--version"], Duration::from_secs(60)).await {
        Ok(o) if o.ok => Ok(()),
        Ok(o) => Err(format!(
            "Windows Subsystem for Linux (WSL 2) is not installed. {}",
            o.text()
        )
        .trim()
        .to_string()),
        Err(e) => Err(format!("Windows Subsystem for Linux is not available: {e}")),
    }
}

async fn distros() -> Vec<String> {
    match run(["--list", "--quiet"], Duration::from_secs(60)).await {
        Ok(o) if o.ok => o
            .stdout
            .lines()
            .map(|l| l.trim().to_string())
            .filter(|l| !l.is_empty())
            .collect(),
        _ => Vec::new(), // no distributions yet
    }
}

fn mentions_virtualization(text: &str) -> bool {
    let t = text.to_ascii_lowercase();
    t.contains("virtual machine platform")
        || t.contains("virtualization")
        || t.contains("hcs_e_hyperv_not_installed")
}

/// wsl.exe writes UTF-16LE unless `WSL_UTF8=1` is honoured (older builds ignore it).
fn decode_wsl_output(b: &[u8]) -> String {
    let odd_nuls = b.iter().skip(1).step_by(2).filter(|x| **x == 0).count();
    if b.len() >= 4 && odd_nuls * 2 >= b.len() / 2 {
        let units: Vec<u16> = b
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        String::from_utf16_lossy(&units).replace('\u{feff}', "")
    } else {
        String::from_utf8_lossy(b).into_owned()
    }
}

/// `gpu=1 version=0.1.0-...` → (gpu, version).
fn parse_ready(rest: &str) -> (bool, String) {
    let mut gpu = false;
    let mut version = String::new();
    for kv in rest.split_whitespace() {
        if let Some(v) = kv.strip_prefix("gpu=") {
            gpu = v == "1";
        } else if let Some(v) = kv.strip_prefix("version=") {
            version = v.to_string();
        }
    }
    (gpu, version)
}

fn free_port() -> std::io::Result<u16> {
    let l = std::net::TcpListener::bind(("127.0.0.1", 0))?;
    Ok(l.local_addr()?.port())
}

fn rotate_log(path: &Path) {
    if std::fs::metadata(path).is_ok_and(|m| m.len() > LOG_MAX_BYTES) {
        let _ = std::fs::rename(path, path.with_extension("log.1"));
    }
}

async fn append_log(path: &Path, line: &str) {
    if let Ok(mut f) = tokio::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .await
    {
        let stamp = Utc::now().format("%Y-%m-%dT%H:%M:%S%.3fZ");
        let _ = f.write_all(format!("{stamp} {line}\n").as_bytes()).await;
    }
}

/// Per-start TLS: the engine's server identity and the agent's client identity, both
/// signed by a CA whose key is dropped right after.
struct TlsMaterial {
    ca_cert: String,
    server_cert: String,
    server_key: String,
    client_cert: String,
    client_key: String,
}

impl TlsMaterial {
    fn generate() -> Result<Self, rcgen::Error> {
        use rcgen::{
            BasicConstraints, CertificateParams, DnType, ExtendedKeyUsagePurpose, IsCa, KeyPair,
            KeyUsagePurpose, SanType,
        };
        let ca_key = KeyPair::generate()?;
        let mut ca = CertificateParams::default();
        ca.is_ca = IsCa::Ca(BasicConstraints::Constrained(0));
        ca.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
        ca.distinguished_name
            .push(DnType::CommonName, "Ncompute engine CA (this start only)");
        let ca_cert = ca.self_signed(&ca_key)?;

        let server_key = KeyPair::generate()?;
        let mut server = CertificateParams::new(vec!["localhost".to_string()])?;
        server
            .subject_alt_names
            .push(SanType::IpAddress(std::net::Ipv4Addr::LOCALHOST.into()));
        server.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
        server
            .distinguished_name
            .push(DnType::CommonName, "ncompute-engine");
        let server_cert = server.signed_by(&server_key, &ca_cert, &ca_key)?;

        let client_key = KeyPair::generate()?;
        let mut client = CertificateParams::default();
        client.extended_key_usages = vec![ExtendedKeyUsagePurpose::ClientAuth];
        client
            .distinguished_name
            .push(DnType::CommonName, "ncompute-agent");
        let client_cert = client.signed_by(&client_key, &ca_cert, &ca_key)?;

        Ok(Self {
            ca_cert: ca_cert.pem(),
            server_cert: server_cert.pem(),
            server_key: server_key.serialize_pem(),
            client_cert: client_cert.pem(),
            client_key: client_key.serialize_pem(),
        })
    }
}

/// The start parameters for `engine-run`, in its section format.
fn bundle(t: &TlsMaterial, port: u16, work: &Path) -> String {
    fn nl(s: &str) -> String {
        let mut s = s.replace("\r\n", "\n");
        if !s.ends_with('\n') {
            s.push('\n');
        }
        s
    }
    format!(
        "-----NCOMPUTE ca.pem-----\n{}-----NCOMPUTE cert.pem-----\n{}-----NCOMPUTE key.pem-----\n{}\
         -----NCOMPUTE port-----\n{port}\n-----NCOMPUTE work-----\n{}\n-----NCOMPUTE end-----\n",
        nl(&t.ca_cert),
        nl(&t.server_cert),
        nl(&t.server_key),
        work.display()
    )
}

#[cfg(test)]
mod tests;
