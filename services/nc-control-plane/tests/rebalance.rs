//! The rebalancer (Phases 10–11) against a real PostgreSQL, driven through the HTTP API:
//! sustained CPU throttling on the device running a checkpointable job starts an automatic
//! migration to a healthy device, through the same state machine as a manual migration.
//! Requires NC_TEST_DATABASE_URL (see tests/api.rs); skipped with a notice otherwise.

mod common;

use common::{Device, TestDb, layers, register_device, standard_images};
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
            cached_images: standard_images(),
            subsystems: vec![SubsystemDigest {
                subsystem: "cpu".into(),
                state: cpu,
                since: chrono::Utc::now() - chrono::Duration::seconds(since_s),
                metric: Some(metric),
                critical_c: Some(105.0),
                seconds_to_critical: None,
                reason: None,
            }],
            cpu_perf_factor: perf,
            ..Default::default()
        },
        candidates: vec![],
        dropped_checkpoints: vec![],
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
    assert_eq!(m.state, "DEST_PREPARING");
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
            "DEST_PREPARING"
        ]
    );
    // The cost model that justified it is kept with the migration.
    let decision = &m.metrics["rebalance"]["decision"];
    assert_eq!(decision["migrate"], json!(true), "{decision}");
    assert_eq!(
        m.metrics["rebalance"]["basis"]["slowdown_factor"],
        json!(0.5)
    );

    // Pre-warming: the destination is asked to start first; the source keeps running.
    let commands = |d: &Device| {
        let (http, url, token) = (
            c.http.clone(),
            format!("{}/v1/devices/{}/assignments?wait=0", c.base, d.id),
            d.token.clone(),
        );
        async move {
            http.get(url)
                .bearer_auth(token)
                .send()
                .await
                .unwrap()
                .json::<AssignmentsResponse>()
                .await
                .unwrap()
                .commands
        }
    };
    let prewarm = commands(&b)
        .await
        .into_iter()
        .find(|e| {
            matches!(&e.command, DeviceCommand::Prewarm { job_id, migration_id, .. }
            if *job_id == movable.id && *migration_id == m.id)
        })
        .expect("destination asked to pre-warm");
    assert!(
        !commands(&a)
            .await
            .iter()
            .any(|e| matches!(e.command, DeviceCommand::Checkpoint { .. })),
        "source must not pause before the destination is warm"
    );
    let j: JobView = get(&c, &format!("/v1/jobs/{}", movable.id)).await;
    assert_eq!(
        j.state,
        JobState::Running,
        "still running while the destination warms up"
    );
    // The destination reports warm → the source is asked to checkpoint and pause.
    let r = c
        .http
        .post(format!(
            "{}/v1/devices/{}/commands/{}/ack",
            c.base, b.id, prewarm.id
        ))
        .bearer_auth(&b.token)
        .json(&json!({ "ok": true, "error": null, "data": { "warm_ms": 4200 } }))
        .send()
        .await
        .unwrap();
    assert!(r.status().is_success());
    assert!(commands(&a).await.iter().any(|e| matches!(
        &e.command,
        DeviceCommand::Checkpoint { job_id, pause: true, migration_id: Some(id), .. }
            if *job_id == movable.id && *id == m.id
    )));
    let j: JobView = get(&c, &format!("/v1/jobs/{}", movable.id)).await;
    assert_eq!(j.state, JobState::Migrating);
    let mv: Vec<MigrationView> = get(&c, &format!("/v1/rooms/{}/migrations", c.room)).await;
    let mv = mv.into_iter().find(|x| x.id == m.id).unwrap();
    assert_eq!(mv.state, "CHECKPOINTING");
    assert_eq!(mv.metrics["prewarm"]["warm_ms"], json!(4200));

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

/// Measured speeds: a running job's progress becomes a speed sample for its device; a device
/// that measured this workload class much faster pulls the job over (imbalance), and
/// placement prefers it for new work.
#[tokio::test]
async fn measured_speeds_drive_imbalance_moves_and_placement() {
    let Some(db) = TestDb::new("rbs").await else {
        return;
    };
    let c = start(db.pool.clone()).await;
    let a = attach(&c, "slow").await;
    let b = attach(&c, "fast").await;
    heartbeat(&c, &a, true, HealthState::Healthy, 600, None).await;
    heartbeat(&c, &b, false, HealthState::Healthy, 600, None).await;
    // B ran this workload class before at 2× the reference speed.
    sqlx::query(
        "INSERT INTO device_speeds(device_id, class, speed, samples) VALUES($1, 't', 2.0, 5)",
    )
    .bind(b.id.0)
    .execute(&db.pool)
    .await
    .unwrap();
    let job = submit(&c, "train", "pytorch").await;
    let mut v: JobView = get(&c, &format!("/v1/jobs/{}", job.id)).await;
    for _ in 0..50 {
        if v.lease_holder.is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
        v = get(&c, &format!("/v1/jobs/{}", job.id)).await;
    }
    assert_eq!(v.lease_holder, Some(a.id), "only A shares at first");
    assert_eq!(exec(&c, &a, job.id, "start", json!({})).await, 200);

    // On A the job advances at half the reference speed (reference 600 s → 1/1200 per s).
    let t0 = std::time::Instant::now();
    let mut started = None;
    while t0.elapsed() < Duration::from_secs(40) && started.is_none() {
        let f = 0.1 + t0.elapsed().as_secs_f64() / 1200.0;
        let p = json!({ "progress": { "fraction": f, "step": null, "message": null, "at": chrono::Utc::now() }, "log_lines": [] });
        assert_eq!(exec(&c, &a, job.id, "renew", p).await, 200);
        heartbeat(&c, &a, true, HealthState::Healthy, 600, None).await;
        // B starts sharing once A has a measurable speed.
        heartbeat(
            &c,
            &b,
            t0.elapsed() > Duration::from_secs(11),
            HealthState::Healthy,
            600,
            None,
        )
        .await;
        tokio::time::sleep(Duration::from_millis(400)).await;
        let ms: Vec<MigrationView> = get(&c, &format!("/v1/rooms/{}/migrations", c.room)).await;
        started = ms.into_iter().find(|m| m.job_id == job.id);
    }
    let (speed, samples): (f64, i32) = sqlx::query_as(
        "SELECT speed, samples FROM device_speeds WHERE device_id = $1 AND class = 't'",
    )
    .bind(a.id.0)
    .fetch_one(&db.pool)
    .await
    .unwrap();
    assert!(
        (speed - 0.5).abs() < 0.1,
        "A measured at {speed:.2}× reference"
    );
    assert!(samples >= 1);

    let m = started.expect("imbalance moved the job");
    assert!(m.automatic);
    assert_eq!(m.dest_device, b.id);
    assert!(
        m.reason.as_deref().unwrap_or("").contains("measured 2.00×"),
        "{:?}",
        m.reason
    );
    let rb = &m.metrics["rebalance"];
    assert_eq!(rb["basis"]["destination_speed"], json!(2.0), "{rb}");
    let log: Vec<RebalanceDecisionView> = get(&c, &format!("/v1/rooms/{}/rebalance", c.room)).await;
    assert!(
        log.iter()
            .any(|d| d.trigger == "imbalance" && d.outcome == "migrate")
    );

    // New work of this class prefers the measured-faster device.
    let next = submit(&c, "train-2", "pytorch").await;
    let mut v: JobView = get(&c, &format!("/v1/jobs/{}", next.id)).await;
    for _ in 0..50 {
        if v.lease_holder.is_some() {
            break;
        }
        heartbeat(&c, &a, true, HealthState::Healthy, 600, None).await;
        heartbeat(&c, &b, true, HealthState::Healthy, 600, None).await;
        tokio::time::sleep(Duration::from_millis(100)).await;
        v = get(&c, &format!("/v1/jobs/{}", next.id)).await;
    }
    assert_eq!(v.lease_holder, Some(b.id));
    let ect = |d: &Device| {
        v.decision.as_ref().unwrap()["candidates"]
            .as_array()
            .unwrap()
            .iter()
            .find(|x| x["device_id"] == json!(d.id))
            .and_then(|x| x["terms"]["ect_s"].as_f64())
            .unwrap()
    };
    assert!(ect(&b) < ect(&a), "B {} s vs A {} s", ect(&b), ect(&a));
    db.drop().await;
}

/// Heartbeat with the memory subsystem in `mem` for `since_s` seconds (overall health = mem).
async fn heartbeat_mem(c: &Ctx, d: &Device, sharing: bool, mem: HealthState, since_s: i64) {
    let hb = DeviceHeartbeat {
        at: chrono::Utc::now(),
        agent_version: "t".into(),
        health: mem,
        health_confidence: Confidence::High,
        capacity: CapacityView {
            cpu_millicores: layers(8000),
            memory_bytes: layers(8 << 30),
            storage_bytes: layers(1 << 30),
            gpus: vec![],
        },
        policy: nc_core::policy::SharingPolicy {
            enabled: sharing,
            version: if sharing { 2 } else { 1 },
            ..Default::default()
        },
        summary: TelemetrySummary {
            sandbox_available: true,
            cached_images: standard_images(),
            subsystems: vec![SubsystemDigest {
                subsystem: "memory".into(),
                state: mem,
                since: chrono::Utc::now() - chrono::Duration::seconds(since_s),
                metric: Some(if mem == HealthState::Healthy {
                    50.0
                } else {
                    93.0
                }),
                critical_c: None,
                seconds_to_critical: None,
                reason: None,
            }],
            ..Default::default()
        },
        candidates: vec![],
        dropped_checkpoints: vec![],
    };
    let r = c
        .http
        .post(format!("{}/v1/devices/{}/heartbeat", c.base, d.id))
        .bearer_auth(&d.token)
        .json(&hb)
        .send()
        .await
        .unwrap();
    assert!(r.status().is_success());
}

/// Memory pressure moves work only to a destination that is not short of memory itself
/// (no ping-pong between two devices under the same pressure).
#[tokio::test]
async fn memory_pressure_moves_work_only_to_a_healthy_destination() {
    let Some(db) = TestDb::new("rbm").await else {
        return;
    };
    let c = start(db.pool.clone()).await;
    let a = attach(&c, "full").await;
    let b = attach(&c, "also-full").await;
    heartbeat_mem(&c, &a, true, HealthState::Healthy, 600).await;
    heartbeat_mem(&c, &b, false, HealthState::Healthy, 600).await;
    let job = submit(&c, "train", "pytorch").await;
    let mut v: JobView = get(&c, &format!("/v1/jobs/{}", job.id)).await;
    for _ in 0..50 {
        if v.lease_holder.is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
        v = get(&c, &format!("/v1/jobs/{}", job.id)).await;
    }
    assert_eq!(v.lease_holder, Some(a.id));
    assert_eq!(exec(&c, &a, job.id, "start", json!({})).await, 200);
    // Both devices short of memory: the move is held.
    let mut held = false;
    let t0 = std::time::Instant::now();
    while !held && t0.elapsed() < Duration::from_secs(15) {
        heartbeat_mem(&c, &a, true, HealthState::Warm, 60).await;
        heartbeat_mem(&c, &b, true, HealthState::Warm, 60).await;
        tokio::time::sleep(Duration::from_millis(300)).await;
        let log: Vec<RebalanceDecisionView> =
            get(&c, &format!("/v1/rooms/{}/rebalance", c.room)).await;
        held = log.iter().any(|d| {
            d.trigger == "memory_pressure"
                && d.outcome == "hold"
                && d.reason.contains("no compatible destination")
        });
    }
    assert!(
        held,
        "a destination under the same memory pressure is not used"
    );
    let ms: Vec<MigrationView> = get(&c, &format!("/v1/rooms/{}/migrations", c.room)).await;
    assert!(ms.is_empty());
    // B recovers: the job moves there (safety trigger: no confirmations needed).
    let mut moved = None;
    let t0 = std::time::Instant::now();
    while moved.is_none() && t0.elapsed() < Duration::from_secs(15) {
        heartbeat_mem(&c, &a, true, HealthState::Warm, 60).await;
        heartbeat_mem(&c, &b, true, HealthState::Healthy, 600).await;
        tokio::time::sleep(Duration::from_millis(300)).await;
        let ms: Vec<MigrationView> = get(&c, &format!("/v1/rooms/{}/migrations", c.room)).await;
        moved = ms.into_iter().find(|m| m.job_id == job.id);
    }
    let m = moved.expect("moved once the destination had memory");
    assert_eq!(m.dest_device, b.id);
    assert!(
        m.reason.as_deref().unwrap_or("").contains("memory"),
        "{:?}",
        m.reason
    );
    db.drop().await;
}
