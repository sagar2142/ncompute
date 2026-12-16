//! Local control plane for a desktop-hosted group. The PostgreSQL cluster and TLS
//! identity live in the agent's data directory, independently of the job engine.

use crate::{backup::GroupArchive, control, db::Db};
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

pub const PORT: u16 = 47700;
pub const URL: &str = "https://127.0.0.1:47700";
pub const OWNER: &str = "host.owner";
const DATABASE_PASSWORD: &str = "host.database_password";
const RESTORE_SETTINGS: &str = "restore-settings";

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
    database_port: u16,
    #[cfg(windows)]
    _job: ProcessJob,
}

impl Host {
    pub async fn new(dir: PathBuf, postgres_bin: Option<PathBuf>, db: &Db) -> anyhow::Result<Self> {
        if dir.join(RESTORE_SETTINGS).is_file() {
            keep_restore_settings(db, &dir).await?;
        }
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

    /// This installation includes the group host runtime (the desktop installer does).
    pub fn can_host(&self) -> bool {
        self.postgres_bin.is_some()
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
        // The host's own account may choose a backup host (ADR-0027).
        let owner = match db.get_setting(OWNER).await? {
            Some(raw) => Some(serde_json::from_str::<(String, String)>(&raw)?.0),
            None => None,
        };
        let mut server = command(&server);
        server
            .arg("--bind")
            .arg(format!("0.0.0.0:{PORT}"))
            .arg("--tls-dir")
            .arg(tls);
        if let Some(owner) = owner {
            server.env("NC_HOST_OWNER", owner);
        }
        let server = server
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
            database_port: db_port,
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

    /// The control plane's key fingerprint (hex) while this computer's group host runs.
    pub async fn running_pin(&self) -> Option<String> {
        let mut running = self.running.lock().await;
        let r = running.as_mut()?;
        let alive =
            matches!(r.postgres.try_wait(), Ok(None)) && matches!(r.server.try_wait(), Ok(None));
        alive.then(|| r.pin.clone())
    }

    pub async fn stop(&self) {
        let mut running = self.running.lock().await;
        self.stop_processes(running.take()).await;
    }

    pub async fn export_group(&self, db: &Db) -> anyhow::Result<GroupArchive> {
        self.start(db).await?;
        let running = self.running.lock().await;
        let port = running
            .as_ref()
            .context("The group host is offline.")?
            .database_port;
        let password = database_password(db).await?;
        let server = std::env::current_exe()?.with_file_name(executable("nc-control-plane"));
        let output = tokio::time::timeout(
            Duration::from_secs(35),
            command(&server)
                .arg("--backup-group")
                .env("NC_DATABASE_URL", database_url(&password, port))
                .stderr(log(&self.dir, "backup.log")?)
                .stdout(Stdio::piped())
                .output(),
        )
        .await??;
        ensure!(
            output.status.success(),
            "Could not export group membership. See host/backup.log."
        );
        let tls = self.dir.join("tls");
        let raw = db
            .get_setting(OWNER)
            .await?
            .context("The host owner is unavailable.")?;
        let (email, protected): (String, String) = serde_json::from_str(&raw)?;
        Ok(GroupArchive {
            email,
            password: control::unseal(&protected)?.0,
            tls_key: nc_identity::DeviceIdentity::backup_key(&tls)?
                .context("The host key is unavailable.")?,
            tls_cert: std::fs::read(tls.join(nc_identity::CERT_FILE))?,
            database: serde_json::from_slice(&output.stdout)?,
        })
    }

    pub async fn import_group(&self, db: &Db, archive: GroupArchive) -> anyhow::Result<()> {
        let running = self.running.lock().await;
        ensure!(
            running.is_none() && !self.dir.try_exists()?,
            "Restore needs a new installation with no existing group."
        );
        let owner = serde_json::to_string(&(archive.email, control::seal(&archive.password)?))?;
        self.install(
            db,
            Installed {
                tls_key: &archive.tls_key,
                tls_cert: &archive.tls_cert,
                database: &archive.database,
                owner,
                generation: None,
            },
        )
        .await
    }

    /// Take over hosting from the backup host's copy (ADR-0027): the same key, the group's
    /// membership, the next generation, and this computer's own account as the host's owner.
    /// Earlier hosting data on this computer is kept aside, never deleted.
    pub async fn take_over(
        &self,
        db: &Db,
        copy: &nc_api::control::HostBackupArchive,
        owner: String,
    ) -> anyhow::Result<()> {
        let running = self.running.lock().await;
        ensure!(running.is_none(), "This computer already hosts a group.");
        self.set_aside()?;
        self.install(
            db,
            Installed {
                tls_key: &copy.tls_key,
                tls_cert: &copy.tls_cert,
                database: &copy.database,
                owner,
                generation: Some(copy.generation + 1),
            },
        )
        .await
    }

    /// Another computer now hosts this group with a newer generation (ADR-0027): stop, and keep
    /// this computer's hosting data aside so it never starts a second host with the same key.
    pub async fn retire(&self, db: &Db) -> anyhow::Result<()> {
        let mut running = self.running.lock().await;
        self.stop_processes(running.take()).await;
        self.set_aside()?;
        db.delete_setting(OWNER).await?;
        self.configured.store(false, Ordering::Relaxed);
        Ok(())
    }

    fn set_aside(&self) -> anyhow::Result<()> {
        if !self.dir.try_exists()? {
            return Ok(());
        }
        let name = format!(
            "{}.replaced-{}",
            self.dir
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("host"),
            chrono::Utc::now().format("%Y%m%d-%H%M%S")
        );
        let to = self.dir.with_file_name(name);
        std::fs::rename(&self.dir, &to).context("keeping the earlier group host data aside")?;
        tracing::info!(to = %to.display(), "earlier group host data kept aside");
        Ok(())
    }

    async fn install(&self, db: &Db, g: Installed<'_>) -> anyhow::Result<()> {
        let bin = self
            .postgres_bin
            .as_deref()
            .context("This installation has no group host runtime.")?;
        let stage = tempfile::tempdir_in(self.dir.parent().context("Missing agent data folder")?)?;
        let tls = stage.path().join("tls");
        nc_identity::DeviceIdentity::restore_key(&tls, g.tls_key, g.tls_cert)?;
        let password = new_password();
        let pgdata = stage.path().join("postgres");
        init_database(bin, stage.path(), &pgdata, &password).await?;
        let mut input = tempfile::tempfile_in(stage.path())?;
        serde_json::to_writer(&mut input, g.database)?;
        std::io::Seek::rewind(&mut input)?;
        let port = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?
            .local_addr()?
            .port();
        #[cfg(windows)]
        let job = ProcessJob::new()?;
        let mut pg = command(&bin.join(executable("postgres")))
            .arg("-D")
            .arg(&pgdata)
            .args(["-h", "127.0.0.1", "-p", &port.to_string()])
            .stderr(log(stage.path(), "postgres.log")?)
            .spawn()?;
        #[cfg(windows)]
        job.assign(&pg)?;
        tokio::time::timeout(Duration::from_secs(10), async {
            while tokio::net::TcpStream::connect(("127.0.0.1", port))
                .await
                .is_err()
            {
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        })
        .await
        .context("The restore database did not start.")?;
        let server = std::env::current_exe()?.with_file_name(executable("nc-control-plane"));
        let mut restore = command(&server);
        restore.arg("--restore-group");
        if let Some(generation) = g.generation {
            restore.arg("--host-generation").arg(generation.to_string());
        }
        let status = tokio::time::timeout(
            Duration::from_secs(35),
            restore
                .env("NC_DATABASE_URL", database_url(&password, port))
                .stdin(Stdio::from(input))
                .stderr(log(stage.path(), "restore.log")?)
                .status(),
        )
        .await??;
        // The command still holds its input and log, which are in the staging folder: Windows
        // refuses to rename a folder with open files ("Access is denied"), below.
        drop(restore);
        ensure!(status.success(), "Could not restore this group's records.");
        let stop = command(&bin.join(executable("pg_ctl")))
            .arg("stop")
            .arg("-D")
            .arg(&pgdata)
            .args(["-m", "fast", "-w", "-t", "6"])
            .status()
            .await?;
        ensure!(
            stop.success(),
            "Could not safely stop the restore database."
        );
        pg.wait().await?;
        let settings = serde_json::to_vec(&(g.owner, control::seal(&password)?))?;
        std::fs::write(stage.path().join(RESTORE_SETTINGS), settings)?;
        std::fs::rename(stage.path(), &self.dir).context("installing the restored group")?;
        keep_restore_settings(db, &self.dir).await?;
        self.mark_configured();
        Ok(())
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

/// What [`Host::install`] puts in place.
struct Installed<'a> {
    tls_key: &'a str,
    tls_cert: &'a [u8],
    database: &'a serde_json::Value,
    /// JSON `(email, sealed password)` of the host's owner account.
    owner: String,
    generation: Option<i64>,
}

async fn keep_restore_settings(db: &Db, dir: &Path) -> anyhow::Result<()> {
    let path = dir.join(RESTORE_SETTINGS);
    let (owner, password): (String, String) = serde_json::from_slice(&std::fs::read(&path)?)?;
    db.restore_host(&owner, &password).await?;
    std::fs::remove_file(path)?;
    Ok(())
}

fn database_url(password: &str, port: u16) -> String {
    format!("postgres://ncompute:{password}@127.0.0.1:{port}/postgres")
}

fn new_password() -> String {
    let mut bytes = [0u8; 24];
    rand::thread_rng().fill_bytes(&mut bytes);
    hex::encode(bytes)
}

async fn database_password(db: &Db) -> anyhow::Result<String> {
    if let Some(saved) = db.get_setting(DATABASE_PASSWORD).await? {
        return Ok(control::unseal(&saved)?.0);
    }
    let password = new_password();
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
