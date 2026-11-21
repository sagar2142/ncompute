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
