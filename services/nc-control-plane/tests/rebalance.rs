//! The rebalancer (Phases 10–11) against a real PostgreSQL, driven through the HTTP API:
//! sustained CPU throttling on the device running a checkpointable job starts an automatic
//! migration to a healthy device, through the same state machine as a manual migration.
//! Requires NC_TEST_DATABASE_URL (see tests/api.rs); skipped with a notice otherwise.

mod common;

use common::{Device, TestDb, layers, register_device};
use nc_api::control::*;
use nc_control_plane::{AppState, Config, RebalanceConfig, router, spawn_background};
use nc_core::health::{Confidence, HealthState, SubsystemDigest};
use nc_core::resources::CapacityView;
use serde_json::json;
use std::time::Duration;

struct Ctx {
    http: reqwest::Client,
    base: String,
    user: String,
    room: nc_core::RoomId,
}

async fn start(pool: sqlx::PgPool) -> Ctx {
    let config = Config {
        lease_ttl: chrono::Duration::seconds(60),
        tick: Duration::from_millis(100),
        long_poll: Duration::from_secs(1),
        rebalance: RebalanceConfig {
            enabled: true,
            interval: Duration::from_millis(300),
            throttle_sustain: Duration::from_secs(1),
            cooldown: Duration::from_secs(600),
            ..RebalanceConfig::default()
        },
        ..Config::default()
    };
    let state = AppState::new(pool, config);
    spawn_background(state.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, router(state)).await.unwrap() });
    let http = reqwest::Client::new();
    let s: SessionResponse = http
        .post(format!("{base}/v1/accounts"))
        .json(&json!({ "email": "owner@example.com", "password": "correct-horse-battery", "display_name": "o" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let room: RoomView = http
        .post(format!("{base}/v1/rooms"))
        .bearer_auth(&s.token)
        .json(&json!({ "name": "r" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    Ctx {
        http,
        base,
        user: s.token,
        room: room.id,
    }
}

async fn attach(c: &Ctx, name: &str) -> Device {
    let d = register_device(&c.http, &c.base, &c.user, name).await;
    let r = c
        .http
        .post(format!("{}/v1/rooms/{}/devices", c.base, c.room))
        .bearer_auth(&c.user)
        .json(&AttachDeviceRequest { device_id: d.id })
        .send()
        .await
        .unwrap();
    assert!(r.status().is_success());
    d
}

/// Heartbeat with an explicit CPU health digest.
async fn heartbeat(
    c: &Ctx,
    d: &Device,
    sharing: bool,
    cpu: HealthState,
    since_s: i64,
    perf: Option<f32>,
) {
    let policy = nc_core::policy::SharingPolicy {
        enabled: sharing,
        version: if sharing { 2 } else { 1 },
        ..Default::default()
    };
    let metric = if cpu == HealthState::Throttling {
        90.0
    } else {
        50.0
    };
    let hb = DeviceHeartbeat {
        at: chrono::Utc::now(),
        agent_version: "t".into(),
        health: cpu,
        health_confidence: Confidence::High,
        capacity: CapacityView {
            cpu_millicores: layers(8000),
            memory_bytes: layers(8 << 30),
            storage_bytes: layers(1 << 30),
            gpus: vec![],
        },
        policy,
        summary: TelemetrySummary {
            sandbox_available: true,
            subsystems: vec![SubsystemDigest {
                subsystem: "cpu".into(),
                state: cpu,
                since: chrono::Utc::now() - chrono::Duration::seconds(since_s),
                metric: Some(metric),
                critical_c: Some(105.0),
                seconds_to_critical: None,
            }],
            cpu_perf_factor: perf,
            ..Default::default()
        },
        candidates: vec![],
    };
    let r = c
        .http
        .post(format!("{}/v1/devices/{}/heartbeat", c.base, d.id))
        .bearer_auth(&d.token)
        .json(&hb)
        .send()
        .await
        .unwrap();
    assert!(r.status().is_success(), "heartbeat {}", r.status());
}

async fn submit(c: &Ctx, name: &str, adapter: &str) -> JobView {
    let body = json!({ "spec": {
        "name": name, "image": "ncompute/worker-python:3.12-cpu", "command": [], "env": {},
        "resources": { "cpu_millicores": 1000, "memory_bytes": 268435456u64, "storage_bytes": 0, "gpu": null },
        "checkpoint": { "adapter": adapter, "interval_seconds": null, "replicas": 1 }, "inputs": [], "mode": "AUTO",
        "placement": { "prefer_device": null, "avoid_devices": [], "pin_device": null },
        "estimate": { "class": "t", "reference_runtime_s": 600, "work_units": null, "long_running": false },
        "max_retries": 2, "network": false, "partitions": null, "inline_files": { "main.py": "print(1)" } } });
    c.http
        .post(format!("{}/v1/rooms/{}/jobs", c.base, c.room))
        .bearer_auth(&c.user)
        .json(&body)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap()
}

async fn exec(c: &Ctx, d: &Device, job: nc_core::JobId, op: &str, body: serde_json::Value) -> u16 {
    c.http
        .post(format!("{}/v1/executions/{job}/1/{op}", c.base))
        .bearer_auth(&d.token)
        .json(&body)
        .send()
        .await
        .unwrap()
        .status()
        .as_u16()
}

async fn get<T: serde::de::DeserializeOwned>(c: &Ctx, path: &str) -> T {
    c.http
        .get(format!("{}{path}", c.base))
        .bearer_auth(&c.user)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap()
}

#[tokio::test]
async fn sustained_throttling_moves_checkpointable_work_to_a_healthy_device() {
    let Some(db) = TestDb::new("rb").await else {
        return;
    };
    let c = start(db.pool.clone()).await;
    let a = attach(&c, "hot").await;
    let b = attach(&c, "cool").await;
    // Only A shares at first, so both jobs land there.
    heartbeat(&c, &a, true, HealthState::Healthy, 600, None).await;
    heartbeat(&c, &b, false, HealthState::Healthy, 600, None).await;
    let movable = submit(&c, "train", "pytorch").await;
    let fixed = submit(&c, "plain", "none").await;
    for j in [&movable, &fixed] {
        let mut v: JobView = get(&c, &format!("/v1/jobs/{}", j.id)).await;
        for _ in 0..50 {
            if v.lease_holder.is_some() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
            v = get(&c, &format!("/v1/jobs/{}", j.id)).await;
        }
        assert_eq!(v.lease_holder, Some(a.id), "{} placed on A", v.name);
        assert_eq!(exec(&c, &a, j.id, "start", json!({})).await, 200);
        let p = json!({ "progress": { "fraction": 0.1, "step": 40, "message": null, "at": chrono::Utc::now() }, "log_lines": [] });
        assert_eq!(exec(&c, &a, j.id, "renew", p).await, 200);
    }

    // A throttles (CPU at 50% of its speed) for longer than the sustain window. No healthy
    // destination yet: the rebalancer holds, and says why.
    let deadline = std::time::Instant::now() + Duration::from_secs(15);
    let mut held = false;
    while std::time::Instant::now() < deadline && !held {
        heartbeat(&c, &a, true, HealthState::Throttling, 120, Some(0.5)).await;
        heartbeat(&c, &b, false, HealthState::Healthy, 600, None).await;
        tokio::time::sleep(Duration::from_millis(300)).await;
        let log: Vec<RebalanceDecisionView> =
            get(&c, &format!("/v1/rooms/{}/rebalance", c.room)).await;
        held = log.iter().any(|d| {
            d.job_id == movable.id
                && d.outcome == "hold"
                && d.reason.contains("no compatible destination")
        });
    }
    assert!(held, "rebalancer logged a hold for lack of a destination");

    // B starts sharing: the job moves automatically to B through the migration state machine.
    let mut moved: Option<MigrationView> = None;
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    while std::time::Instant::now() < deadline && moved.is_none() {
        heartbeat(&c, &a, true, HealthState::Throttling, 120, Some(0.5)).await;
        heartbeat(&c, &b, true, HealthState::Healthy, 600, None).await;
        tokio::time::sleep(Duration::from_millis(300)).await;
        let ms: Vec<MigrationView> = get(&c, &format!("/v1/rooms/{}/migrations", c.room)).await;
        moved = ms.into_iter().find(|m| m.job_id == movable.id);
    }
    let m = moved.expect("automatic migration started");
    assert!(m.automatic);
    assert_eq!(m.source_device, a.id);
    assert_eq!(m.dest_device, b.id);
    assert_eq!(m.state, "CHECKPOINTING");
    assert!(
        m.reason
            .as_deref()
            .unwrap_or("")
            .starts_with("auto: cpu THROTTLING"),
        "{:?}",
        m.reason
    );
    let steps: Vec<&str> = m.events.iter().map(|e| e.to_state.as_str()).collect();
    assert_eq!(
        steps,
        [
            "REQUESTED",
            "AUTHORIZED",
            "DEST_VALIDATED",
            "DEST_RESERVED",
            "CHECKPOINTING"
        ]
    );
    // The cost model that justified it is kept with the migration.
    let decision = &m.metrics["rebalance"]["decision"];
    assert_eq!(decision["migrate"], json!(true), "{decision}");
    assert_eq!(
        m.metrics["rebalance"]["basis"]["slowdown_factor"],
        json!(0.5)
    );

    // The source was asked to checkpoint and pause.
    let cmds: AssignmentsResponse = c
        .http
        .get(format!("{}/v1/devices/{}/assignments?wait=0", c.base, a.id))
        .bearer_auth(&a.token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(cmds.commands.iter().any(|e| matches!(
        &e.command,
        DeviceCommand::Checkpoint { job_id, pause: true, migration_id: Some(id), .. }
            if *job_id == movable.id && *id == m.id
    )));

    // The job without a checkpoint adapter is never moved automatically (it would restart
    // from zero), and the decision log records the move with its reason.
    let ms: Vec<MigrationView> = get(&c, &format!("/v1/rooms/{}/migrations", c.room)).await;
    assert!(ms.iter().all(|m| m.job_id != fixed.id));
    let log: Vec<RebalanceDecisionView> = get(&c, &format!("/v1/rooms/{}/rebalance", c.room)).await;
    assert!(log.iter().all(|d| d.job_id != fixed.id));
    let started = log
        .iter()
        .find(|d| d.outcome == "migrate")
        .expect("migrate decision logged");
    assert_eq!(started.trigger, "sustained_throttling");
    assert_eq!(started.migration_id, Some(m.id));
    assert_eq!(started.dest_device, Some(b.id));
    db.drop().await;
}
