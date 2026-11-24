//! `nc-relay`: STUN address discovery and ciphertext relay for the peer fabric (ADR-0014).
//!
//! Stateless towards accounts and rooms: it accepts relay tickets signed by the control
//! plane with the shared `NC_RELAY_SECRET`, and forwards QUIC datagrams only between the
//! two devices of a ticket's pair. It cannot decrypt them.

use anyhow::Context;
use clap::Parser;
use nc_relay::{RelayConfig, spawn};
use std::sync::atomic::Ordering;
use std::time::Duration;

#[derive(Parser, Debug)]
#[command(
    name = "nc-relay",
    version,
    about = "Ncompute relay (STUN + ciphertext forwarding)"
)]
struct Cli {
    /// UDP address for STUN and allocations. Session ports are opened on the same IP.
    #[arg(long, env = "NC_RELAY_BIND", default_value = "0.0.0.0:3478")]
    bind: String,
    /// Secret shared with the control plane (signs relay tickets). At least 16 bytes.
    #[arg(long, env = "NC_RELAY_SECRET", hide_env_values = true)]
    secret: String,
    /// Per-session rate cap in Mbit/s.
    #[arg(long, default_value_t = 50.0)]
    session_mbps: f64,
    #[arg(long, default_value_t = 1000)]
    max_sessions: usize,
    /// Close sessions idle this long (seconds).
    #[arg(long, default_value_t = 60)]
    idle_s: u64,
    /// UDP port range for sessions, e.g. `49152-49407` (open it in the firewall). Default: any.
    #[arg(long)]
    port_range: Option<String>,
    /// STUN/allocation replies per source IP per second (anti-reflection).
    #[arg(long, default_value_t = 20.0)]
    per_source_rps: f64,
    /// STUN/allocation replies per second, all sources together.
    #[arg(long, default_value_t = 2000.0)]
    main_reply_rps: f64,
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
    anyhow::ensure!(
        cli.secret.len() >= 16,
        "NC_RELAY_SECRET must be at least 16 bytes"
    );
    let mut cfg = RelayConfig::new(cli.bind.parse().context("--bind")?, cli.secret.into_bytes());
    cfg.session_mbps = cli.session_mbps;
    cfg.max_sessions = cli.max_sessions;
    cfg.session_idle = Duration::from_secs(cli.idle_s);
    anyhow::ensure!(
        cli.per_source_rps > 0.0 && cli.main_reply_rps > 0.0,
        "--per-source-rps and --main-reply-rps must be positive"
    );
    cfg.per_source_rps = cli.per_source_rps;
    cfg.per_source_burst = (cli.per_source_rps * 2.0).max(1.0);
    cfg.main_reply_rps = cli.main_reply_rps;
    if let Some(r) = &cli.port_range {
        let (lo, hi) = r.split_once('-').context("--port-range LOW-HIGH")?;
        let (lo, hi): (u16, u16) = (lo.trim().parse()?, hi.trim().parse()?);
        anyhow::ensure!(
            lo > 0 && lo <= hi,
            "--port-range: LOW must be ≤ HIGH and > 0"
        );
        cfg.port_range = Some((lo, hi));
    }
    let (addr, stats, _task) = spawn(cfg).await.context("binding relay socket")?;
    tracing::info!(%addr, "relay listening (STUN + relay)");
    let mut tick = tokio::time::interval(Duration::from_secs(60));
    loop {
        tokio::select! {
            _ = tokio::signal::ctrl_c() => break,
            _ = tick.tick() => {
                tracing::info!(
                    sessions = stats.sessions_active.load(Ordering::Relaxed),
                    forwarded_mb = stats.forwarded_bytes.load(Ordering::Relaxed) / 1_000_000,
                    dropped = stats.dropped_packets.load(Ordering::Relaxed),
                    stun = stats.stun_answered.load(Ordering::Relaxed),
                    rejected = stats.rejected_tickets.load(Ordering::Relaxed),
                    rate_limited = stats.rate_limited.load(Ordering::Relaxed),
                    "relay stats"
                );
            }
        }
    }
    Ok(())
}
