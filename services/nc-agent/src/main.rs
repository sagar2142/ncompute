//! `nc-agent`: the Ncompute node agent.

mod api;
mod config;
mod control;
mod db;
mod executor;
mod peers;
mod state;
mod telemetry_loop;

use anyhow::Context;
use clap::Parser;
use rand::RngCore;
use state::AppState;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

#[derive(Parser, Debug)]
#[command(name = "nc-agent", version, about = "Ncompute node agent")]
struct Cli {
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
    /// Emit JSON logs.
    #[arg(long)]
    json_logs: bool,
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();
    init_tracing(cli.json_logs);

    let data_dir = cli.data_dir.unwrap_or_else(config::default_data_dir);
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
    tracing::info!(data_dir = %data_dir.display(), version = env!("CARGO_PKG_VERSION"), "starting nc-agent");

    let identity = Arc::new(
        nc_identity::DeviceIdentity::load_or_create(&data_dir.join("identity"), &cfg.device_name)
            .context("device identity")?,
    );
    tracing::info!(fingerprint = %identity.fingerprint(), "device identity loaded");

    let db = db::Db::open(&data_dir).await?;
    let executor = executor::Executor::init(&data_dir, identity.fingerprint().to_hex()).await;
    if let Some(e) = &executor.engine {
        tracing::info!(version = ?e.version, os = ?e.os_type, gpu_capable = e.gpu_capable, "sandbox engine ready");
    }
    let policy = db.load_policy().await?.unwrap_or_default();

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
        ledger: parking_lot::Mutex::new(nc_resources::ResourceLedger::new()),
        utilization: parking_lot::RwLock::new(Default::default()),
        notifications: parking_lot::RwLock::new(Default::default()),
        control: parking_lot::RwLock::new(Default::default()),
        fault_injection_enabled: cli.enable_fault_injection,
        telemetry_override: parking_lot::Mutex::new(None),
        shutdown: AtomicBool::new(false),
        executor,
        cas: Arc::new(nc_cas::Cas::open(data_dir.join("cas")).context("opening CAS")?),
        runtime: tokio::runtime::Handle::current(),
        force_relay: cli.force_relay,
        reach: parking_lot::Mutex::new(Default::default()),
        heartbeat_now: tokio::sync::Notify::new(),
    });
    if cli.enable_fault_injection {
        tracing::warn!("fault injection ENABLED — for controlled tests only");
    }
    control::restore(&state).await?;

    write_endpoint_file(&data_dir, port, &api_token)?;
    let telemetry = telemetry_loop::spawn(state.clone(), collector);

    let cancel = tokio_util::sync::CancellationToken::new();
    let hb = tokio::spawn(control::heartbeat_loop(state.clone(), cancel.clone()));
    let peer_task = tokio::spawn(peers::maintain(state.clone(), cancel.clone()));
    let exec_task = tokio::spawn(executor::assignment_loop(state.clone(), cancel.clone()));
    let usage_task = tokio::spawn(executor::usage_loop(state.clone(), cancel.clone()));

    tracing::info!(port, "local API listening on 127.0.0.1");
    let app = api::router(state.clone(), port);
    axum::serve(listener, app)
        .with_graceful_shutdown(shutdown_signal())
        .await
        .context("local API server")?;

    tracing::info!("shutting down");
    cancel.cancel();
    state.shutdown.store(true, Ordering::Relaxed);
    let _ = hb.await;
    let _ = peer_task.await;
    let _ = exec_task.await;
    let _ = usage_task.await;
    let stopped = state.executor.stop_all_local("agent shutting down");
    if stopped > 0 {
        tracing::warn!(stopped, "stopped running workloads on shutdown");
        tokio::time::sleep(std::time::Duration::from_secs(6)).await;
    }
    let fabric = state.fabric.read().clone();
    if let Some(f) = fabric {
        f.shutdown().await;
    }
    let _ = tokio::task::spawn_blocking(move || telemetry.join()).await;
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
    let tmp = dir.join("agent.json.tmp");
    std::fs::write(&tmp, serde_json::to_vec_pretty(&f)?)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600))?;
    }
    std::fs::rename(&tmp, &path)?;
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
