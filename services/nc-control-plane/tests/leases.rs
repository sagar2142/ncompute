//! Execution leases and epoch fencing (ADR-0007) against a real PostgreSQL.
//! Requires NC_TEST_DATABASE_URL (see tests/api.rs); skipped with a notice otherwise.

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;
use nc_api::control::*;
use nc_control_plane::{AppState, Config, MIGRATOR, router, spawn_background};
use nc_core::resources::{CapacityView, Layers};
use serde_json::json;
use sqlx::postgres::PgPoolOptions;
use std::time::Duration;

struct TestDb {
    admin_url: String,
    name: String,
    pool: sqlx::PgPool,
}

impl TestDb {
    async fn new() -> Option<Self> {
        let Ok(admin_url) = std::env::var("NC_TEST_DATABASE_URL") else {
            eprintln!("NC_TEST_DATABASE_URL not set; skipping lease tests");
            return None;
        };
        let admin = PgPoolOptions::new()
            .max_connections(1)
            .connect(&admin_url)
            .await
            .unwrap();
        let name = format!("nc_l_{}", uuid::Uuid::new_v4().simple());
        sqlx::query(&format!("CREATE DATABASE {name}"))
            .execute(&admin)
            .await
            .unwrap();
        admin.close().await;
        let (base, _) = admin_url.rsplit_once('/').unwrap();
        let pool = PgPoolOptions::new()
            .max_connections(8)
            .connect(&format!("{base}/{name}"))
            .await
            .unwrap();
        MIGRATOR.run(&pool).await.unwrap();
        Some(Self {
            admin_url,
            name,
            pool,
        })
    }
    async fn drop(self) {
        self.pool.close().await;
        let admin = PgPoolOptions::new()
            .max_connections(1)
            .connect(&self.admin_url)
            .await
            .unwrap();
        sqlx::query(&format!("DROP DATABASE {} WITH (FORCE)", self.name))
            .execute(&admin)
            .await
            .unwrap();
    }
}

struct Ctx {
    http: reqwest::Client,
    base: String,
    user: String,
    device: nc_core::DeviceId,
    device_token: String,
    room: nc_core::RoomId,
    _dir: tempfile::TempDir,
}

fn layers(n: u64) -> Layers {
    Layers {
        physical: n,
        available: n,
        contributed: n,
        reserved: 0,
        utilized: 0,
    }
}

async fn setup(pool: sqlx::PgPool) -> Ctx {
    let config = Config {
        lease_ttl: chrono::Duration::seconds(2),
        lease_grace: chrono::Duration::seconds(0),
        tick: Duration::from_millis(100),
        long_poll: Duration::from_secs(2),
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
        .send().await.unwrap().json().await.unwrap();
    let dir = tempfile::tempdir().unwrap();
    let ident = nc_identity::DeviceIdentity::load_or_create(dir.path(), "worker").unwrap();
    let inventory = {
        use nc_core::hardware::*;
        HardwareInventory {
            collected_at: chrono::Utc::now(),
            os: OsInfo {
                family: OsFamily::Linux,
                name: "t".into(),
                version: None,
                kernel: None,
                arch: "x86_64".into(),
                hostname: None,
            },
            cpu: CpuInfo {
                brand: "c".into(),
                vendor: "v".into(),
                physical_cores: Some(4),
                logical_cores: 8,
                base_mhz: None,
            },
            memory: MemoryInfo {
                total_bytes: 16 << 30,
                swap_total_bytes: 0,
            },
            gpus: vec![],
            disks: vec![],
            power: PowerInfo { has_battery: false },
            sensors: SensorAvailability::default(),
        }
    };
    let reg: RegisterDeviceResponse = http
        .post(format!("{base}/v1/devices"))
        .bearer_auth(&s.token)
        .json(&RegisterDeviceRequest {
            name: "worker".into(),
            cert_der_b64: B64.encode(ident.cert_der()),
            agent_version: "t".into(),
            inventory,
        })
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let ch: DeviceChallengeResponse = http
        .post(format!("{base}/v1/devices/auth/challenge"))
        .json(&DeviceChallengeRequest {
            device_id: reg.device_id,
        })
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let sig = ident
        .sign(&nc_identity::challenge_message(
            &reg.device_id.to_string(),
            &B64.decode(&ch.nonce_b64).unwrap(),
        ))
        .unwrap();
    let tok: DeviceTokenResponse = http
        .post(format!("{base}/v1/devices/auth/token"))
        .json(&DeviceAuthRequest {
            device_id: reg.device_id,
            challenge_id: ch.challenge_id,
            signature_b64: B64.encode(sig),
        })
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
    let _: RoomView = http
        .post(format!("{base}/v1/rooms/{}/devices", room.id))
        .bearer_auth(&s.token)
        .json(&AttachDeviceRequest {
            device_id: reg.device_id,
        })
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();

    let ctx = Ctx {
        http,
        base,
        user: s.token,
        device: reg.device_id,
        device_token: tok.token,
        room: room.id,
        _dir: dir,
    };
    heartbeat(&ctx).await;
    ctx
}

async fn heartbeat(c: &Ctx) {
    let policy = nc_core::policy::SharingPolicy {
        enabled: true,
        version: 1,
        ..Default::default()
    };
    let hb = DeviceHeartbeat {
        at: chrono::Utc::now(),
        agent_version: "t".into(),
        health: nc_core::health::HealthState::Healthy,
        health_confidence: nc_core::health::Confidence::High,
        capacity: CapacityView {
            cpu_millicores: layers(8000),
            memory_bytes: layers(8 << 30),
            storage_bytes: layers(1 << 30),
            gpus: vec![],
        },
        policy,
        summary: TelemetrySummary {
            sandbox_available: true,
            ..Default::default()
        },
        candidates: vec![],
    };
    let r = c
        .http
        .post(format!("{}/v1/devices/{}/heartbeat", c.base, c.device))
        .bearer_auth(&c.device_token)
        .json(&hb)
        .send()
        .await
        .unwrap();
    assert!(r.status().is_success());
}

fn job_spec(name: &str) -> serde_json::Value {
    json!({ "spec": {
        "name": name, "image": "ncompute/worker-python:3.12-cpu", "command": [], "env": {},
        "resources": { "cpu_millicores": 1000, "memory_bytes": 268435456u64, "storage_bytes": 0, "gpu": null },
        "checkpoint": { "adapter": "none", "interval_seconds": null, "replicas": 2 }, "inputs": [], "mode": "AUTO",
        "placement": { "prefer_device": null, "avoid_devices": [], "pin_device": null },
        "estimate": { "class": "t", "reference_runtime_s": 10, "work_units": null, "long_running": false },
        "max_retries": 2, "network": false, "partitions": null, "inline_files": { "main.py": "print(1)" } } })
}

async fn submit(c: &Ctx, name: &str) -> JobView {
    c.http
        .post(format!("{}/v1/rooms/{}/jobs", c.base, c.room))
        .bearer_auth(&c.user)
        .json(&job_spec(name))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap()
}

async fn poll(c: &Ctx) -> AssignmentsResponse {
    c.http
        .get(format!(
            "{}/v1/devices/{}/assignments?wait=1",
            c.base, c.device
        ))
        .bearer_auth(&c.device_token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap()
}

async fn exec(
    c: &Ctx,
    job: nc_core::JobId,
    epoch: u64,
    op: &str,
    body: serde_json::Value,
) -> reqwest::StatusCode {
    c.http
        .post(format!("{}/v1/executions/{job}/{epoch}/{op}", c.base))
        .bearer_auth(&c.device_token)
        .json(&body)
        .send()
        .await
        .unwrap()
        .status()
}

async fn job(c: &Ctx, id: nc_core::JobId) -> JobView {
    c.http
        .get(format!("{}/v1/jobs/{id}", c.base))
        .bearer_auth(&c.user)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap()
}

#[tokio::test]
async fn grant_renew_complete_and_fencing() {
    let Some(db) = TestDb::new().await else {
        return;
    };
    let c = setup(db.pool.clone()).await;

    // Happy path.
    let j = submit(&c, "ok").await;
    assert_eq!(j.state, JobState::Scheduled);
    assert_eq!(j.epoch.0, 1);
    let a = poll(&c).await;
    assert_eq!(a.assignments.len(), 1);
    assert_eq!(exec(&c, j.id, 1, "start", json!({})).await, 200);
    assert_eq!(
        exec(
            &c,
            j.id,
            1,
            "renew",
            json!({ "progress": null, "log_lines": ["hello"] })
        )
        .await,
        200
    );
    let done = json!({ "exit_code": 0, "oom_killed": false, "error": null, "result": { "x": 1 }, "log_lines": [], "duration_ms": 5 });
    assert_eq!(exec(&c, j.id, 1, "complete", done.clone()).await, 200);
    let v = job(&c, j.id).await;
    assert_eq!(v.state, JobState::Succeeded);
    assert_eq!(v.result, Some(json!({ "x": 1 })));
    // A second completion of the same epoch is fenced.
    assert_eq!(exec(&c, j.id, 1, "complete", done.clone()).await, 409);

    // Lease expiry: the worker stops renewing → LOST → re-granted under epoch 2.
    let j = submit(&c, "expire").await;
    assert_eq!(exec(&c, j.id, 1, "start", json!({})).await, 200);
    let mut regranted = None;
    for _ in 0..100 {
        tokio::time::sleep(Duration::from_millis(100)).await;
        heartbeat(&c).await; // device stays online; only the lease lapses
        let v = job(&c, j.id).await;
        if v.epoch.0 == 2 {
            regranted = Some(v);
            break;
        }
    }
    let v = regranted.expect("job re-granted after lease expiry");
    assert_eq!(v.executions[0].state, "LOST");
    // The stale worker (epoch 1) can neither renew nor commit.
    assert_eq!(
        exec(
            &c,
            j.id,
            1,
            "renew",
            json!({ "progress": null, "log_lines": [] })
        )
        .await,
        409
    );
    assert_eq!(exec(&c, j.id, 1, "complete", done.clone()).await, 409);
    // The valid set names only epoch 2.
    let a = poll(&c).await;
    assert!(a.valid.iter().any(|r| r.job_id == j.id && r.epoch.0 == 2));
    assert!(!a.valid.iter().any(|r| r.job_id == j.id && r.epoch.0 == 1));
    assert_eq!(exec(&c, j.id, 2, "start", json!({})).await, 200);
    assert_eq!(exec(&c, j.id, 2, "complete", done.clone()).await, 200);
    assert_eq!(job(&c, j.id).await.state, JobState::Succeeded);

    // Cancellation fences the worker.
    let j = submit(&c, "cancel").await;
    assert_eq!(exec(&c, j.id, 1, "start", json!({})).await, 200);
    let r = c
        .http
        .post(format!("{}/v1/jobs/{}/cancel", c.base, j.id))
        .bearer_auth(&c.user)
        .send()
        .await
        .unwrap();
    assert!(r.status().is_success());
    assert_eq!(
        exec(
            &c,
            j.id,
            1,
            "renew",
            json!({ "progress": null, "log_lines": [] })
        )
        .await,
        409
    );
    let a = poll(&c).await;
    assert!(!a.valid.iter().any(|r| r.job_id == j.id));

    // A device rejection puts the job back and excludes that device.
    let j = submit(&c, "reject").await;
    assert_eq!(
        exec(
            &c,
            j.id,
            1,
            "reject",
            json!({ "reason": "owner disabled sharing" })
        )
        .await,
        200
    );
    let v = job(&c, j.id).await;
    assert_eq!(v.state, JobState::Pending);
    assert!(v.waiting_reason.unwrap().contains("rejected by device"));

    // Audit chain still intact after all of this.
    let v: serde_json::Value = c
        .http
        .get(format!("{}/v1/audit/verify", c.base))
        .bearer_auth(&c.user)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(v["intact"], json!(true));
    db.drop().await;
}

#[tokio::test]
async fn checkpoints_are_fenced_and_used_for_restore() {
    let Some(db) = TestDb::new().await else {
        return;
    };
    let c = setup(db.pool.clone()).await;
    let mut body = job_spec("ckpt");
    body["spec"]["checkpoint"]["adapter"] = json!("pytorch");
    let j: JobView = c
        .http
        .post(format!("{}/v1/rooms/{}/jobs", c.base, c.room))
        .bearer_auth(&c.user)
        .json(&body)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(exec(&c, j.id, 1, "start", json!({})).await, 200);
    let reg = |seq: u64| {
        json!({ "seq": seq, "manifest_hash": "ab".repeat(32), "size_bytes": 10, "new_bytes": 10,
                                 "step": seq * 10, "state_digest": "d", "create_ms": 1, "ingest_ms": 1 })
    };
    assert_eq!(exec(&c, j.id, 1, "checkpoints", reg(1)).await, 200);
    // Let the lease lapse → re-granted under epoch 2 with a restore source.
    let mut v = job(&c, j.id).await;
    for _ in 0..100 {
        if v.epoch.0 == 2 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
        heartbeat(&c).await;
        v = job(&c, j.id).await;
    }
    assert_eq!(v.epoch.0, 2);
    // The fenced epoch cannot register checkpoints any more.
    assert_eq!(exec(&c, j.id, 1, "checkpoints", reg(2)).await, 409);
    // The new grant carries the latest checkpoint as its restore source.
    let a = poll(&c).await;
    let grant = a
        .assignments
        .iter()
        .find(|x| x.job_id == j.id)
        .expect("re-grant delivered");
    let src = grant.restore.as_ref().expect("restore source attached");
    assert_eq!(src.seq, 1);
    assert_eq!(src.holders, vec![c.device]);
    assert_eq!(v.checkpoints.len(), 1);
    db.drop().await;
}
