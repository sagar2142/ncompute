//! Local control plane for a desktop-hosted group. The PostgreSQL cluster and TLS
//! identity live in the agent's data directory, independently of the job engine.

use crate::{control, db::Db};
use anyhow::{Context, bail, ensure};
use rand::RngCore;
use std::io::Write;
use std::net::{IpAddr, Ipv4Addr, TcpListener, UdpSocket};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use tokio::process::{Child, Command};
use tokio::sync::Mutex;

const PORT: u16 = 47700;
pub const URL: &str = "https://127.0.0.1:47700";
pub const OWNER: &str = "host.owner";
const DATABASE_PASSWORD: &str = "host.database_password";

pub struct Host {
    dir: PathBuf,
    postgres_bin: Option<PathBuf>,
    configured: AtomicBool,
    /// Serialize the host setup and reconnect requests (including account and group creation).
    pub setup: Mutex<()>,
    running: Mutex<Option<Running>>,
}

struct Running {
    postgres: Child,
    server: Child,
    pin: String,
    #[cfg(windows)]
    _job: ProcessJob,
}

impl Host {
    pub async fn new(dir: PathBuf, postgres_bin: Option<PathBuf>, db: &Db) -> anyhow::Result<Self> {
        // Tauri resolves bundled resources to verbatim Windows paths. PostgreSQL rewrites
        // their separators when locating and launching its companion programs.
        Ok(Self {
            dir: dunce::simplified(&dir).to_path_buf(),
            postgres_bin: postgres_bin.map(|bin| dunce::simplified(&bin).to_path_buf()),
            configured: AtomicBool::new(db.get_setting(OWNER).await?.is_some()),
            setup: Mutex::new(()),
            running: Mutex::new(None),
        })
    }

    pub fn is_local(&self, url: Option<&str>) -> bool {
        url == Some(URL) && self.configured.load(Ordering::Relaxed)
    }

    pub fn mark_configured(&self) {
        self.configured.store(true, Ordering::Relaxed);
    }

    pub async fn start(&self, db: &Db) -> anyhow::Result<String> {
        let mut running = self.running.lock().await;
        if let Some(r) = running.as_mut()
            && r.postgres.try_wait()?.is_none()
            && r.server.try_wait()?.is_none()
        {
            return Ok(r.pin.clone());
        }
        self.stop_processes(running.take()).await;

        let bin = self.postgres_bin.as_deref().context(
            "This build does not include a group host. Use the desktop installer with hosting support.",
        )?;
        let server = std::env::current_exe()?.with_file_name(executable("nc-control-plane"));
        ensure!(
            server.is_file(),
            "The Ncompute group host program is missing."
        );
        ensure!(
            bin.join(executable("initdb")).is_file() && bin.join(executable("postgres")).is_file(),
            "The PostgreSQL files for the Ncompute group host are missing."
        );
        std::fs::create_dir_all(&self.dir)?;
        let pgdata = self.dir.join("postgres");
        let password = database_password(db).await?;
        if !pgdata.join("PG_VERSION").is_file() {
            init_database(bin, &self.dir, &pgdata, &password).await?;
        }

        let tls = self.dir.join("tls");
        let pin_path = tls.join("pin.txt");
        match std::fs::remove_file(&pin_path) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
        let db_port = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?
            .local_addr()?
            .port();
        #[cfg(windows)]
        let job = ProcessJob::new()?;
        let postgres = command(&bin.join(executable("postgres")))
            .arg("-D")
            .arg(&pgdata)
            .args(["-h", "127.0.0.1", "-p", &db_port.to_string()])
            .args(["-c", "shared_buffers=32MB", "-c", "max_connections=24"])
            .stderr(log(&self.dir, "postgres.log")?)
            .spawn()
            .context("starting the local PostgreSQL server")?;
        #[cfg(windows)]
        job.assign(&postgres)?;
        let server = command(&server)
            .arg("--bind")
            .arg(format!("0.0.0.0:{PORT}"))
            .arg("--tls-dir")
            .arg(tls)
            .env(
                "NC_DATABASE_URL",
                format!("postgres://ncompute:{password}@127.0.0.1:{db_port}/postgres"),
            )
            .env_remove("NC_MONGODB_URI")
            .stdout(log(&self.dir, "control-plane.log")?)
            .stderr(log(&self.dir, "control-plane.log")?)
            .spawn()
            .context("starting the Ncompute group host")?;
        #[cfg(windows)]
        job.assign(&server)?;
        let mut processes = Running {
            postgres,
            server,
            pin: String::new(),
            #[cfg(windows)]
            _job: job,
        };
        match wait_for_pin(&mut processes, &pin_path).await {
            Ok(pin) => {
                processes.pin.clone_from(&pin);
                *running = Some(processes);
                tracing::info!(port = PORT, "local group host started");
                Ok(pin)
            }
            Err(e) => {
                self.stop_processes(Some(processes)).await;
                Err(e)
            }
        }
    }

    pub async fn stop(&self) {
        let mut running = self.running.lock().await;
        self.stop_processes(running.take()).await;
    }

    async fn stop_processes(&self, processes: Option<Running>) {
        let Some(mut r) = processes else { return };
        let _ = r.server.kill().await;
        if let Some(bin) = &self.postgres_bin
            && matches!(r.postgres.try_wait(), Ok(None))
        {
            let output = command(&bin.join(executable("pg_ctl")))
                .arg("stop")
                .arg("-D")
                .arg(self.dir.join("postgres"))
                .args(["-m", "fast", "-w", "-t", "6"])
                .stderr(Stdio::piped())
                .output()
                .await;
            match output {
                Ok(output) if output.status.success() => {
                    let _ = r.postgres.wait().await;
                }
                result => {
                    let detail = match result {
                        Ok(output) => String::from_utf8_lossy(&output.stderr).trim().to_owned(),
                        Err(e) => e.to_string(),
                    };
                    tracing::warn!(%detail, "local PostgreSQL server did not shut down gracefully");
                    let _ = r.postgres.kill().await;
                }
            }
        }
    }
}

async fn database_password(db: &Db) -> anyhow::Result<String> {
    if let Some(saved) = db.get_setting(DATABASE_PASSWORD).await? {
        return Ok(control::unseal(&saved)?.0);
    }
    let mut bytes = [0u8; 24];
    rand::thread_rng().fill_bytes(&mut bytes);
    let password = hex::encode(bytes);
    db.set_setting(DATABASE_PASSWORD, &control::seal(&password)?)
        .await?;
    Ok(password)
}

async fn init_database(
    bin: &Path,
    dir: &Path,
    pgdata: &Path,
    password: &str,
) -> anyhow::Result<()> {
    let stage = tempfile::tempdir_in(dir)?;
    let mut secret = tempfile::NamedTempFile::new_in(stage.path())?;
    writeln!(secret, "{password}")?;
    secret.flush()?;
    let data = stage.path().join("data");
    let output = tokio::time::timeout(
        Duration::from_secs(45),
        command(&bin.join(executable("initdb")))
            .arg("-D")
            .arg(&data)
            .args([
                "--username=ncompute",
                "--auth=scram-sha-256",
                "--locale=C",
                "--encoding=UTF8",
            ])
            .arg("--pwfile")
            .arg(secret.path())
            .stderr(Stdio::piped())
            .output(),
    )
    .await
    .context("initializing the local database timed out")?
    .context("starting PostgreSQL initialization")?;
    if !output.status.success() {
        tracing::warn!(
            status = %output.status,
            stderr = %String::from_utf8_lossy(&output.stderr).trim(),
            "PostgreSQL initialization failed"
        );
        bail!(
            "Could not initialize the local database. See logs/agent.log in the agent data folder."
        );
    }
    std::fs::rename(data, pgdata).context("saving the local PostgreSQL cluster")
}

async fn wait_for_pin(r: &mut Running, path: &Path) -> anyhow::Result<String> {
    let ready = async {
        loop {
            if let Some(status) = r.postgres.try_wait()? {
                bail!(
                    "The local database stopped ({status}). See host/postgres.log in the agent data folder."
                );
            }
            if let Some(status) = r.server.try_wait()? {
                bail!(
                    "The group host stopped ({status}). Check whether TCP port {PORT} is in use and see host/control-plane.log in the agent data folder."
                );
            }
            if let Ok(pin) = std::fs::read_to_string(path)
                && pin.len() == 64
                && pin.bytes().all(|b| b.is_ascii_hexdigit())
            {
                return Ok(pin);
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    };
    tokio::time::timeout(Duration::from_secs(20), ready)
        .await
        .context(
            "The group host did not start. See host/control-plane.log in the agent data folder.",
        )?
}

fn executable(name: &str) -> String {
    format!("{name}{}", std::env::consts::EXE_SUFFIX)
}

fn command(path: &Path) -> Command {
    let mut c = Command::new(path);
    c.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    #[cfg(windows)]
    c.creation_flags(0x08000000); // CREATE_NO_WINDOW
    c
}

fn log(dir: &Path, file: &str) -> std::io::Result<Stdio> {
    Ok(std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join(file))?
        .into())
}

/// Win32 closes the job handle and stops all host processes if the agent is force-closed.
#[cfg(windows)]
struct ProcessJob(std::os::windows::io::OwnedHandle);

#[cfg(windows)]
impl ProcessJob {
    fn new() -> std::io::Result<Self> {
        use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
        use windows_sys::Win32::System::JobObjects::*;

        // SAFETY: null arguments create a new unnamed, non-inheritable job handle.
        let handle = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
        if handle.is_null() {
            return Err(std::io::Error::last_os_error());
        }
        // SAFETY: CreateJobObjectW returned a fresh handle that we own.
        let handle = unsafe { OwnedHandle::from_raw_handle(handle) };
        // SAFETY: this Win32 structure can be initialized with all fields zero.
        let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { std::mem::zeroed() };
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        // SAFETY: the handle is live and the buffer matches the indicated information class.
        let result = unsafe {
            SetInformationJobObject(
                handle.as_raw_handle(),
                JobObjectExtendedLimitInformation,
                (&raw const limits).cast(),
                std::mem::size_of_val(&limits) as u32,
            )
        };
        if result == 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(Self(handle))
    }

    fn assign(&self, child: &Child) -> std::io::Result<()> {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::System::JobObjects::AssignProcessToJobObject;

        let process = child
            .raw_handle()
            .ok_or_else(|| std::io::Error::other("the group host process already exited"))?;
        // SAFETY: both handles remain live through this call.
        if unsafe { AssignProcessToJobObject(self.0.as_raw_handle(), process) } == 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(())
    }
}

/// Use the primary IPv4 route for invites, falling back to an active interface for a
/// LAN with no default gateway. Connecting this UDP socket sends no packets.
pub fn lan_address() -> Option<Ipv4Addr> {
    fn usable(ip: Ipv4Addr) -> bool {
        !ip.is_loopback() && !ip.is_unspecified() && !ip.is_link_local()
    }

    let route = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))
        .and_then(|socket| {
            socket.connect(("192.0.2.1", 9))?;
            socket.local_addr()
        })
        .ok();
    if let Some(addr) = route
        && let IpAddr::V4(ip) = addr.ip()
        && usable(ip)
    {
        return Some(ip);
    }
    let nets = sysinfo::Networks::new_with_refreshed_list();
    nets.values()
        .flat_map(|network| network.ip_networks())
        .filter_map(|network| match network.addr {
            IpAddr::V4(ip) if usable(ip) => Some(ip),
            _ => None,
        })
        .min_by_key(|ip| !ip.is_private())
}
