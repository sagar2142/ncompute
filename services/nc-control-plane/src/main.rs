//! `nc-control-plane` binary.

use anyhow::Context;
use clap::Parser;
use nc_control_plane::{AppState, Config, MIGRATOR, router};
use sqlx::postgres::PgPoolOptions;
use std::sync::Arc;

#[derive(Parser, Debug)]
#[command(name = "nc-control-plane", version, about = "Ncompute control plane")]
struct Cli {
    #[arg(long, env = "NC_DATABASE_URL")]
    database_url: String,
    #[arg(long, env = "NC_BIND", default_value = "127.0.0.1:47700")]
    bind: String,
    #[arg(long)]
    json_logs: bool,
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

    let state = Arc::new(AppState {
        pool,
        config: Config::default(),
    });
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
