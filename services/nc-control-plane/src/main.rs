//! `nc-control-plane` binary.

mod tls;

use anyhow::Context;
use clap::Parser;
use nc_control_plane::{AppState, Config, MIGRATOR, group_backup, router, spawn_background};
use sqlx::postgres::PgPoolOptions;

#[derive(Parser, Debug)]
#[command(name = "nc-control-plane", version, about = "Ncompute control plane")]
struct Cli {
    #[arg(long, env = "NC_DATABASE_URL")]
    database_url: String,
    #[arg(long, env = "NC_BIND", default_value = "127.0.0.1:47700")]
    bind: String,
    /// Serve HTTPS with this control plane's own key, kept in this directory (created on
    /// first start; DPAPI-protected on Windows). Devices pin the key's fingerprint from the
    /// join code (ADR-0018). Without it: plain HTTP, for local development or behind a
    /// reverse proxy that terminates TLS with a CA certificate.
    #[arg(long, env = "NC_TLS_DIR")]
    tls_dir: Option<std::path::PathBuf>,
    /// Offer the signed app release in this directory (`latest.json` + installer, written by
    /// `scripts/release.ps1`) to the group's devices (ADR-0020).
    #[arg(long, env = "NC_UPDATES_DIR")]
    updates_dir: Option<std::path::PathBuf>,
    #[arg(long)]
    json_logs: bool,
    /// Execution lease duration in seconds (default 30).
    #[arg(long, env = "NC_LEASE_TTL_S")]
    lease_ttl_s: Option<i64>,
    /// Grace after lease expiry before re-placement, in seconds (default 10).
    #[arg(long, env = "NC_LEASE_GRACE_S")]
    lease_grace_s: Option<i64>,
    /// Disable automatic migration (the rebalancer).
    #[arg(long)]
    no_rebalance: bool,
    /// Rebalancer evaluation period in seconds (default 15).
    #[arg(long)]
    rebalance_interval_s: Option<u64>,
    /// Seconds of sustained THROTTLING before work is moved (default 60).
    #[arg(long)]
    throttle_sustain_s: Option<u64>,
    /// Per-job cooldown between performance-driven migrations, seconds (default 600).
    #[arg(long)]
    migration_cooldown_s: Option<u64>,
    /// Minimum performance-driven automatic migrations allowed per hour (default 1;
    /// otherwise 20% of running jobs).
    #[arg(long)]
    migration_budget_min_per_hour: Option<u32>,
    /// Never pause lower-priority jobs to make room for waiting ones (fair sharing).
    #[arg(long)]
    no_preemption: bool,
    /// Seconds a job waits before it may pause lower-priority jobs (default 20).
    #[arg(long)]
    preempt_after_s: Option<i64>,
    /// Seconds a job runs before it may be paused for a higher-priority one (default 60).
    #[arg(long)]
    preempt_min_run_s: Option<i64>,
    /// Public `host:port` of the relay (UDP) offered to devices; requires --relay-secret.
    #[arg(long, env = "NC_RELAY_ADDR")]
    relay_addr: Option<String>,
    /// Secret shared with the relay for signing tickets (at least 16 bytes).
    #[arg(long, env = "NC_RELAY_SECRET", hide_env_values = true)]
    relay_secret: Option<String>,
    /// Newest checkpoints whose replicas devices keep, per job (default 3).
    #[arg(long)]
    checkpoint_retain: Option<u32>,
    /// Seconds after a job finishes before its checkpoint replicas are released (default 3600).
    #[arg(long)]
    checkpoint_linger_s: Option<u64>,
    /// Print a portable snapshot of this local group's membership data.
    #[arg(long, hide = true, conflicts_with = "restore_group")]
    backup_group: bool,
    /// Read group membership data from stdin and import it into a fresh database.
    #[arg(long, hide = true)]
    restore_group: bool,
    /// With --restore-group: the hosting generation of the restored group (a backup host
    /// taking over uses its copy's generation plus one; ADR-0027).
    #[arg(long, hide = true, requires = "restore_group")]
    host_generation: Option<i64>,
    /// Email of the account of the desktop computer running this control plane. It may choose
    /// a backup host that keeps a copy of the group and of the TLS key (ADR-0027). Needs
    /// --tls-dir. Leave out on shared deployments.
    #[arg(long, env = "NC_HOST_OWNER", requires = "tls_dir")]
    host_owner: Option<String>,
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"));
    let b = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_target(false);
    if cli.backup_group || cli.restore_group {
        // stdout is reserved for the machine-readable archive.
        b.with_writer(std::io::stderr).init();
    } else if cli.json_logs {
        b.json().init();
    } else {
        b.init();
    }

    let pool = PgPoolOptions::new()
        .max_connections(20)
        .connect(&cli.database_url)
        .await
        .context("connecting to PostgreSQL")?;
    MIGRATOR.run(&pool).await.context("running migrations")?;
    if cli.backup_group {
        return group_backup::export(&pool).await;
    }
    if cli.restore_group {
        return group_backup::restore(&pool, cli.host_generation).await;
    }

    let mut config = Config::default();
    if let Some(s) = cli.lease_ttl_s {
        config.lease_ttl = chrono::Duration::seconds(s);
    }
    if let Some(s) = cli.lease_grace_s {
        config.lease_grace = chrono::Duration::seconds(s);
    }
    config.rebalance.enabled = !cli.no_rebalance;
    let secs = std::time::Duration::from_secs;
    if let Some(v) = cli.rebalance_interval_s {
        config.rebalance.interval = secs(v.max(1));
    }
    if let Some(v) = cli.throttle_sustain_s {
        config.rebalance.throttle_sustain = secs(v);
    }
    if let Some(v) = cli.migration_cooldown_s {
        config.rebalance.cooldown = secs(v);
    }
    if let Some(v) = cli.migration_budget_min_per_hour {
        config.rebalance.budget_min_per_hour = v;
    }
    config.fair_share.preemption = !cli.no_preemption;
    if let Some(v) = cli.preempt_after_s {
        config.fair_share.preempt_after = chrono::Duration::seconds(v.max(0));
    }
    if let Some(v) = cli.preempt_min_run_s {
        config.fair_share.min_run = chrono::Duration::seconds(v.max(0));
    }
    if let Some(n) = cli.checkpoint_retain {
        config.retention.per_job = n.max(1);
    }
    if let Some(v) = cli.checkpoint_linger_s {
        config.retention.linger = secs(v);
    }
    if let Some(addr) = cli.relay_addr {
        let secret = cli
            .relay_secret
            .context("--relay-addr needs --relay-secret (NC_RELAY_SECRET)")?;
        anyhow::ensure!(
            secret.len() >= 16,
            "NC_RELAY_SECRET must be at least 16 bytes"
        );
        tracing::info!(%addr, "offering relay to devices");
        config.relay = Some(nc_control_plane::RelayIssuer {
            addr,
            secret: secret.into_bytes(),
            ticket_ttl: chrono::Duration::hours(1),
        });
    }
    if let Some(d) = &cli.updates_dir {
        tracing::info!(dir = %d.display(), "offering app updates to the group's devices");
    }
    config.updates_dir = cli.updates_dir.clone();
    if let Some(owner) = &cli.host_owner {
        tracing::info!("this desktop host may name a backup host");
        config.host_owner = Some(owner.clone());
        config.host_tls_dir = cli.tls_dir.clone();
    }
    let state = AppState::new(pool, config);
    // Copy of account activity to the developer's MongoDB (ADR-0021). The connection string
    // is read from the environment only and never logged (it carries a password).
    if let Ok(uri) = std::env::var("NC_MONGODB_URI") {
        let host = std::env::var("COMPUTERNAME")
            .or_else(|_| std::env::var("HOSTNAME"))
            .unwrap_or_else(|_| "group-host".into());
        match nc_control_plane::mirror::Mirror::start(&uri, host).await {
            Ok(m) => {
                tracing::info!(
                    server = %nc_control_plane::mirror::redacted_host(&uri),
                    database = nc_control_plane::mirror::DATABASE,
                    "copying account activity to MongoDB"
                );
                match m.backfill(&state.pool).await {
                    Ok(n) => tracing::info!(
                        accounts = n,
                        "existing accounts queued for the MongoDB copy"
                    ),
                    Err(e) => tracing::warn!(error = %e, "existing accounts not copied"),
                }
                let _ = state.mirror.set(m);
            }
            Err(e) => tracing::error!(
                server = %nc_control_plane::mirror::redacted_host(&uri),
                error = %e,
                "MongoDB copy not started (check NC_MONGODB_URI)"
            ),
        }
    }
    let _bg = spawn_background(state.clone());
    let listener = tokio::net::TcpListener::bind(&cli.bind)
        .await
        .with_context(|| format!("binding {}", cli.bind))?;
    let addr = listener.local_addr()?;
    let app = router(state);
    let stop = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    if let Some(dir) = cli.tls_dir {
        let id = nc_identity::DeviceIdentity::load_or_create(&dir, "ncompute-control-plane")
            .context("control plane TLS key")?;
        let pin = id.fingerprint().to_hex();
        std::fs::write(dir.join("pin.txt"), &pin)?;
        let cfg = nc_transport::tls::https_server_config(&id)
            .map_err(|e| anyhow::anyhow!("TLS configuration: {e}"))?;
        tracing::info!(%addr, pin = %pin, "control plane listening (HTTPS, pinned key)");
        // Connection info: sign-in limits count failures per client address (ADR-0019).
        // `tap_io` gives any listener axum's `SocketAddr` connection info.
        use axum::serve::ListenerExt as _;
        axum::serve(
            tls::TlsListener::new(listener, cfg)?.tap_io(|_| {}),
            app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
        )
        .with_graceful_shutdown(stop)
        .await?;
    } else {
        tracing::info!(%addr, "control plane listening (plain HTTP)");
        axum::serve(
            listener,
            app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
        )
        .with_graceful_shutdown(stop)
        .await?;
    }
    Ok(())
}
