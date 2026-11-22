//! `nc-control-plane` binary.

use anyhow::Context;
use clap::Parser;
use nc_control_plane::{AppState, Config, MIGRATOR, router, spawn_background};
use sqlx::postgres::PgPoolOptions;

#[derive(Parser, Debug)]
#[command(name = "nc-control-plane", version, about = "Ncompute control plane")]
struct Cli {
    #[arg(long, env = "NC_DATABASE_URL")]
    database_url: String,
    #[arg(long, env = "NC_BIND", default_value = "127.0.0.1:47700")]
    bind: String,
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
    /// Public `host:port` of the relay (UDP) offered to devices; requires --relay-secret.
    #[arg(long, env = "NC_RELAY_ADDR")]
    relay_addr: Option<String>,
    /// Secret shared with the relay for signing tickets (at least 16 bytes).
    #[arg(long, env = "NC_RELAY_SECRET", hide_env_values = true)]
    relay_secret: Option<String>,
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"));
    let b = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_target(false);
    if cli.json_logs {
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
    let state = AppState::new(pool, config);
    let _bg = spawn_background(state.clone());
    let listener = tokio::net::TcpListener::bind(&cli.bind)
        .await
        .with_context(|| format!("binding {}", cli.bind))?;
    tracing::info!(addr = %listener.local_addr()?, "control plane listening");
    axum::serve(listener, router(state))
        .with_graceful_shutdown(async {
            let _ = tokio::signal::ctrl_c().await;
        })
        .await?;
    Ok(())
}
