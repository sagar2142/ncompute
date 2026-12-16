//! `nc-agent`: the Ncompute node agent.

mod account;
mod api;
mod awake;
mod backup;
mod backup_host;
mod chat;
mod config;
mod control;
mod db;
mod discovery;
mod engine;
mod environments;
mod executor;
mod host;
mod images;
mod joincode;
mod peers;
mod state;
mod storage;
mod telemetry_loop;
mod trust;
mod tunnel;
mod updates;
mod worker_cli;
mod workspaces;

use anyhow::Context;
use clap::Parser;
use rand::RngCore;
use state::AppState;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

#[derive(Clone, Copy, Debug, PartialEq, Eq, clap::ValueEnum)]
enum EngineKind {
    /// The local Docker engine (Docker Desktop, Docker Engine): development and CI.
    Docker,
    /// The Ncompute engine the desktop app installs into WSL 2 (ADR-0017).
    Ncompute,
}

#[derive(Parser, Debug)]
#[command(name = "nc-agent", version, about = "Ncompute node agent")]
struct Cli {
    #[command(subcommand)]
    command: Option<worker_cli::Command>,
    /// Data directory (identity, database, CAS). Use distinct dirs to run several agents
    /// on one machine for testing.
    #[arg(long, env = "NC_AGENT_DATA_DIR")]
    data_dir: Option<PathBuf>,
    /// Local API port on 127.0.0.1 (0 = ephemeral).
    #[arg(long, env = "NC_AGENT_API_PORT")]
    api_port: Option<u16>,
    #[arg(long, env = "NC_AGENT_DEVICE_NAME")]
    device_name: Option<String>,
    /// QUIC peer fabric bind address (UDP). Default `0.0.0.0:47620`. Use a loopback
    /// address for single-machine tests.
    #[arg(long, env = "NC_AGENT_QUIC_BIND")]
    quic_bind: Option<String>,
    /// Enables the test-only telemetry override endpoint. Overridden samples are labelled
    /// SIMULATED everywhere they appear.
    #[arg(long)]
    enable_fault_injection: bool,
    /// Test only: reach peers exclusively through the relay (verifies the relay path on
    /// one machine). Never use in production.
    #[arg(long, hide = true)]
    force_relay: bool,
    /// LAN testing only: allow a plain-http control plane at a private IPv4 address (session
    /// tokens cross the local network unencrypted). Never on untrusted networks.
    #[arg(long, env = "NC_AGENT_ALLOW_HTTP_LAN")]
    allow_http_lan: bool,
    /// Container engine for workloads.
    #[arg(long, env = "NC_AGENT_ENGINE", value_enum, default_value_t = EngineKind::Docker)]
    engine: EngineKind,
    /// The Ncompute engine bundle: `engine-rootfs.tar.gz`, with `VERSION` next to it.
    #[arg(long, env = "NC_AGENT_ENGINE_BUNDLE")]
    engine_bundle: Option<PathBuf>,
    /// WSL distro name of the Ncompute engine (tests run several side by side).
    #[arg(long, env = "NC_AGENT_ENGINE_DISTRO", default_value = nc_engine::DISTRO, hide = true)]
    engine_distro: String,
    /// Standard job images pinned by id (`images.lock.json`). The installer places
    /// Bundled image archives alongside it seed the first group without a peer.
    #[arg(long, env = "NC_AGENT_IMAGE_LOCK")]
    image_lock: Option<PathBuf>,
    /// Run only the bundled CPU job environment on a headless worker.
    #[arg(long, requires = "image_lock", conflicts_with = "host_postgres_bin")]
    cpu_worker: bool,
    /// Directory containing the PostgreSQL binaries used for desktop LAN hosting.
    #[arg(long, env = "NC_HOST_POSTGRES_BIN")]
    host_postgres_bin: Option<PathBuf>,
    /// Emit JSON logs.
    #[arg(long)]
    json_logs: bool,
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();
    let data_dir = cli.data_dir.unwrap_or_else(config::default_data_dir);
    if let Some(command) = cli.command {
        return worker_cli::run(&data_dir, command).await;
    }
    init_tracing(cli.json_logs);

    anyhow::ensure!(
        !cli.cpu_worker || cli.engine == EngineKind::Docker,
        "--cpu-worker needs the local Docker engine"
    );
    std::fs::create_dir_all(&data_dir)
        .with_context(|| format!("creating {}", data_dir.display()))?;
    let mut cfg = config::AgentConfig::load(&data_dir)?;
    if let Some(p) = cli.api_port {
        cfg.api_port = p;
    }
    if let Some(n) = cli.device_name {
        cfg.device_name = n;
    }
    if let Some(b) = cli.quic_bind {
        cfg.quic_bind = b;
    }
    if cli.allow_http_lan {
        cfg.allow_http_lan = true;
    }
    if cfg.allow_http_lan {
        tracing::warn!(
            "plain-http control planes on private LAN addresses are allowed (testing only)"
        );
    }
    tracing::info!(data_dir = %data_dir.display(), version = env!("CARGO_PKG_VERSION"), "starting nc-agent");

    let identity = Arc::new(
        nc_identity::DeviceIdentity::load_or_create_device(
            &data_dir.join("identity"),
            &cfg.device_name,
        )
        .context("device identity")?,
    );
    tracing::info!(fingerprint = %identity.fingerprint(), key = %identity.key_storage(), "device identity loaded");

    let db = db::Db::open(&data_dir).await?;
    let host = host::Host::new(data_dir.join("host"), cli.host_postgres_bin, &db).await?;
    let owner = identity.fingerprint().to_hex();
    let (executor, managed) = match cli.engine {
        EngineKind::Docker => (executor::Executor::init(&data_dir, owner).await, None),
        EngineKind::Ncompute => {
            let bundle = cli
                .engine_bundle
                .clone()
                .context("--engine ncompute needs --engine-bundle")?;
            let mut ecfg = nc_engine::EngineConfig::from_bundle(
                bundle,
                data_dir.join("engine"),
                data_dir.join("work"),
            )?;
            ecfg.distro = cli.engine_distro.clone();
            tracing::info!(distro = %ecfg.distro, version = %ecfg.version, "using the Ncompute engine");
            (
                executor::Executor::new(&data_dir, owner, "the Ncompute engine is starting"),
                Some(nc_engine::ManagedEngine::new(ecfg)),
            )
        }
    };
    let image_lock = match &cli.image_lock {
        Some(p) => Some(
            images::ImageLock::load(p).with_context(|| format!("image lock {}", p.display()))?,
        ),
        None => None,
    };
    let mut policy = db.load_policy().await?.unwrap_or_default();
    if cli.cpu_worker {
        anyhow::ensure!(
            image_lock.as_ref().is_some_and(|lock| lock
                .images
                .iter()
                .any(|image| { image.reference == worker_cli::CPU_IMAGE && !image.gpu })),
            "the worker kit needs a pinned Python CPU environment"
        );
        worker_cli::limit_policy(&mut policy);
    }
    let known_peers = db.load_known_peers().await.context("known peers")?;
    let upload = Arc::new(nc_transfer::UploadLimiter::unlimited());
    upload.set_mbps(policy.network.max_upload_mbps);

    let mut collector = nc_telemetry::Collector::new(&data_dir);
    let inventory = collector.inventory();
    tracing::info!(
        cpu = %inventory.cpu.brand,
        logical = inventory.cpu.logical_cores,
        memory_gib = inventory.memory.total_bytes / (1 << 30),
        gpus = inventory.gpus.len(),
        "hardware discovered"
    );

    let listener = tokio::net::TcpListener::bind(("127.0.0.1", cfg.api_port))
        .await
        .with_context(|| format!("binding 127.0.0.1:{}", cfg.api_port))?;
    let port = listener.local_addr()?.port();

    let mut token_bytes = [0u8; 32];
    rand::thread_rng().fill_bytes(&mut token_bytes);
    let api_token = hex::encode(token_bytes);

    let state = Arc::new(AppState {
        config: cfg,
        started_at: chrono::Utc::now(),
        api_token: api_token.clone(),
        identity,
        db,
        fabric: parking_lot::RwLock::new(None),
        peer_names: parking_lot::RwLock::new(Default::default()),
        inventory: parking_lot::RwLock::new(inventory),
        live: parking_lot::RwLock::new(None),
        history: parking_lot::RwLock::new(Default::default()),
        policy: parking_lot::RwLock::new(policy),
        cpu_worker: cli.cpu_worker,
        policy_update: tokio::sync::Mutex::new(()),
        ledger: parking_lot::Mutex::new(nc_resources::ResourceLedger::new()),
        utilization: parking_lot::RwLock::new(Default::default()),
        notifications: parking_lot::RwLock::new(Default::default()),
        control: parking_lot::RwLock::new(Default::default()),
        account_connection: tokio::sync::Mutex::new(()),
        host,
        fault_injection_enabled: cli.enable_fault_injection,
        telemetry_override: parking_lot::Mutex::new(None),
        shutdown: AtomicBool::new(false),
        executor,
        cas: Arc::new(nc_cas::Cas::open(data_dir.join("cas")).context("opening CAS")?),
        dataset_chunks: Default::default(),
        upload,
        store: parking_lot::Mutex::new(Default::default()),
        environments: environments::Environments::new(&data_dir),
        trust: parking_lot::Mutex::new(trust::Trust::new(known_peers)),
        runtime: tokio::runtime::Handle::current(),
        force_relay: cli.force_relay,
        reach: parking_lot::Mutex::new(Default::default()),
        heartbeat_now: tokio::sync::Notify::new(),
        discovery: discovery::Discovery::new(),
        discovery_changed: tokio::sync::Notify::new(),
        backup_host: backup_host::BackupHost::new(&data_dir),
        engine: managed.clone(),
        engine_paused: AtomicBool::new(false),
        engine_wake: tokio::sync::Notify::new(),
        images: images::Images::new(image_lock, cli.image_lock.as_deref(), data_dir.join("tmp")),
        shutdown_requested: tokio::sync::Notify::new(),
        tunnels: Default::default(),
    });
    if cli.enable_fault_injection {
        tracing::warn!("fault injection ENABLED — for controlled tests only");
    }
    control::restore(&state).await?;
    let resume = state.clone();
    let resume_task = tokio::spawn(async move {
        // A host whose group moved to its backup host while this computer was away joins
        // the new host instead of starting a second one with the same key (ADR-0027).
        if resume.host.is_local(resume.control.read().url.as_deref())
            && !backup_host::stood_down_at_start(&resume).await
            && let Err(e) = resume.host.start(&resume.db).await
        {
            tracing::warn!(error = %format!("{e:#}"), "could not restart the local group host");
        }
        control::refresh_profile(resume.clone()).await;
        control::resume_session(resume).await;
    });

    write_endpoint_file(&data_dir, port, &api_token)?;
    let telemetry = telemetry_loop::spawn(state.clone(), collector);

    let cancel = tokio_util::sync::CancellationToken::new();
    let hb = tokio::spawn(control::heartbeat_loop(state.clone(), cancel.clone()));
    let peer_task = tokio::spawn(peers::maintain(state.clone(), cancel.clone()));
    let exec_task = tokio::spawn(executor::assignment_loop(state.clone(), cancel.clone()));
    let usage_task = tokio::spawn(executor::usage_loop(state.clone(), cancel.clone()));
    let store_task = tokio::spawn(storage::gc_loop(state.clone(), cancel.clone()));
    let image_task = tokio::spawn(images::sync_loop(state.clone(), cancel.clone()));
    let discovery_task = tokio::spawn(discovery::announce_loop(state.clone(), cancel.clone()));
    let backup_task = tokio::spawn(backup_host::sync_loop(state.clone(), cancel.clone()));
    let follow_task = tokio::spawn(backup_host::follow_loop(state.clone(), cancel.clone()));
    let awake_task = tokio::spawn(awake::keep_loop(state.clone(), cancel.clone()));
    // The engine outlives the other loops on shutdown: workloads stop (with a checkpoint
    // where possible) before their engine does.
    let engine_cancel = tokio_util::sync::CancellationToken::new();
    let engine_task = managed
        .clone()
        .map(|e| tokio::spawn(engine::supervise(state.clone(), e, engine_cancel.clone())));

    tracing::info!(port, "local API listening on 127.0.0.1");
    let app = api::router(state.clone(), port);
    let requested = state.clone();
    axum::serve(listener, app)
        .with_graceful_shutdown(async move {
            tokio::select! {
                _ = shutdown_signal() => {}
                _ = requested.shutdown_requested.notified() => {}
            }
        })
        .await
        .context("local API server")?;

    tracing::info!("shutting down");
    cancel.cancel();
    state.shutdown.store(true, Ordering::Relaxed);
    let _ = hb.await;
    let _ = peer_task.await;
    let _ = exec_task.await;
    let _ = usage_task.await;
    let _ = store_task.await;
    let _ = image_task.await;
    let _ = discovery_task.await;
    let _ = backup_task.await;
    let _ = follow_task.await;
    let _ = awake_task.await;
    let stopped = state.executor.stop_all_local("agent shutting down");
    if stopped > 0 {
        tracing::warn!(stopped, "stopped running workloads on shutdown");
        tokio::time::sleep(std::time::Duration::from_secs(6)).await;
    }
    engine_cancel.cancel();
    if let Some(t) = engine_task {
        let _ = t.await;
    }
    let fabric = state.fabric.read().clone();
    if let Some(f) = fabric {
        f.shutdown().await;
    }
    let _ = tokio::task::spawn_blocking(move || telemetry.join()).await;
    resume_task.abort();
    let _ = resume_task.await;
    state.host.stop().await;
    let _ = std::fs::remove_file(data_dir.join("agent.json"));
    Ok(())
}

fn write_endpoint_file(dir: &std::path::Path, port: u16, token: &str) -> anyhow::Result<()> {
    let f = nc_api::local::AgentEndpointFile {
        port,
        token: token.to_string(),
        pid: std::process::id(),
        started_at: chrono::Utc::now(),
        version: env!("CARGO_PKG_VERSION").into(),
    };
    let path = dir.join("agent.json");
    let tmp = tempfile::NamedTempFile::new_in(dir)?;
    serde_json::to_writer_pretty(tmp.as_file(), &f)?;
    tmp.persist(&path)?;
    Ok(())
}

async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let term = async {
        if let Ok(mut s) = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        {
            s.recv().await;
        }
    };
    #[cfg(not(unix))]
    let term = std::future::pending::<()>();
    tokio::select! { _ = ctrl_c => {}, _ = term => {} }
}

fn init_tracing(json: bool) {
    use tracing_subscriber::EnvFilter;
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    let builder = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_target(false);
    if json {
        builder.json().init();
    } else {
        builder.init();
    }
}
