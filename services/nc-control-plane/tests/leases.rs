//! Execution leases and epoch fencing (ADR-0007) against a real PostgreSQL.
//! Requires NC_TEST_DATABASE_URL (see tests/api.rs); skipped with a notice otherwise.

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;
use nc_api::control::*;
mod common;

use common::{TestDb, layers};
use nc_control_plane::{AppState, Config, RetentionConfig, router, spawn_background};
use nc_core::job::PYTORCH_CUDA_IMAGE;
use nc_core::resources::CapacityView;
use serde_json::json;
use std::time::Duration;

struct Ctx {
    http: reqwest::Client,
    base: String,
    user: String,
    device: nc_core::DeviceId,
    device_token: String,
    room: nc_core::RoomId,
    job_workspaces: bool,
    dataset_streaming: bool,
    _dir: tempfile::TempDir,
}

async fn register_account(
    http: &reqwest::Client,
    base: &str,
    email: &str,
    display_name: &str,
) -> SessionResponse {
    // Tests share the server's process-wide password hashing limit. Serialize
    // fixture signup while leaving the lease tests themselves concurrent.
    static SIGNUP: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    let _signup = SIGNUP.lock().await;
    http.post(format!("{base}/v1/accounts"))
        .json(&json!({ "email": email, "password": "correct-horse-battery", "display_name": display_name }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap()
}

async fn setup(pool: sqlx::PgPool) -> Ctx {
    setup_with_scheduler(pool, true).await
}

/// Leases outlast any step of a test, however loaded the machine: a test that needs a lease
/// to lapse ends it with [`expire_lease`] instead of waiting for the clock.
async fn setup_with_scheduler(pool: sqlx::PgPool, start_scheduler: bool) -> Ctx {
    let config = Config {
        lease_ttl: chrono::Duration::seconds(60),
        lease_grace: chrono::Duration::seconds(0),
        tick: Duration::from_millis(100),
        long_poll: Duration::from_secs(2),
        decline_backoff: chrono::Duration::seconds(1),
        retention: RetentionConfig {
            per_job: 2,
            linger: Duration::ZERO,
            sweep_every: Duration::from_millis(100),
        },
        ..Config::default()
    };
    let state = AppState::new(pool, config);
    if start_scheduler {
        spawn_background(state.clone());
    }
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, router(state)).await.unwrap() });
    let http = reqwest::Client::new();

    let s = register_account(&http, &base, "owner@example.com", "o").await;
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
        job_workspaces: false,
        dataset_streaming: false,
        _dir: dir,
    };
    heartbeat(&ctx).await;
    ctx
}

async fn heartbeat(c: &Ctx) {
    heartbeat_with(c, vec![]).await;
}

async fn heartbeat_with(c: &Ctx, dropped: Vec<String>) -> HeartbeatResponse {
    heartbeat_full(c, dropped, None).await
}

async fn heartbeat_full(
    c: &Ctx,
    dropped: Vec<String>,
    owner_busy: Option<&str>,
) -> HeartbeatResponse {
    heartbeat_custom(c, dropped, |s| s.owner_busy = owner_busy.map(Into::into)).await
}

async fn heartbeat_custom(
    c: &Ctx,
    dropped: Vec<String>,
    edit: impl FnOnce(&mut TelemetrySummary),
) -> HeartbeatResponse {
    let policy = nc_core::policy::SharingPolicy {
        enabled: true,
        version: 1,
        ..Default::default()
    };
    let mut summary = TelemetrySummary {
        sandbox_available: true,
        job_workspaces: c.job_workspaces,
        dataset_streaming: c.dataset_streaming,
        ..Default::default()
    };
    edit(&mut summary);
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
        summary,
        candidates: vec![],
        dropped_checkpoints: dropped,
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
    r.json().await.unwrap()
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

/// End a job's lease now, as if its worker had stopped renewing it long ago.
async fn expire_lease(pool: &sqlx::PgPool, job: nc_core::JobId) {
    sqlx::query(
        "UPDATE jobs SET lease_expires_at = clock_timestamp() - interval '1 second' WHERE id = $1",
    )
    .bind(job.0)
    .execute(pool)
    .await
    .unwrap();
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
async fn large_dataset_upload_is_resumable_and_served_in_chunks() {
    let Some(db) = TestDb::new("large_dataset").await else {
        return;
    };
    let mut c = setup(db.pool.clone()).await;
    c.job_workspaces = true;
    heartbeat(&c).await;
    let root = format!("{}/v1/rooms/{}", c.base, c.room);
    let id = uuid::Uuid::now_v7();
    let bytes = vec![19; nc_api::workspace::DATASET_CHUNK_BYTES];
    let hash = hex::encode(ring::digest::digest(&ring::digest::SHA256, &bytes));
    let content = json!({ "id": id, "name": "Training data", "files": [
        { "path": "data.bin", "bytes": bytes.len() * 33, "chunks": vec![hash.clone(); 33] }
    ] });
    let prepare = || {
        c.http
            .post(format!("{root}/datasets"))
            .bearer_auth(&c.user)
            .json(&content)
    };
    assert_eq!(
        prepare()
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json::<Vec<String>>()
            .await
            .unwrap(),
        vec![hash.clone()]
    );
    c.http
        .post(format!("{root}/datasets/{id}/chunks/{hash}"))
        .bearer_auth(&c.user)
        .json(&json!({ "data": B64.encode(&bytes) }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    assert!(
        prepare()
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json::<Vec<String>>()
            .await
            .unwrap()
            .is_empty()
    );
    c.http
        .post(format!("{root}/datasets/{id}/publish"))
        .bearer_auth(&c.user)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    let mut request = job_spec("large dataset worker");
    request["spec"]["project"] = json!({ "snapshot": id, "entry": null });
    let submitted: JobView = c
        .http
        .post(format!("{root}/workspace-jobs"))
        .bearer_auth(&c.user)
        .json(&request)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(submitted.state, nc_core::job::JobState::Pending);
    c.dataset_streaming = true;
    heartbeat(&c).await;
    tokio::time::timeout(Duration::from_secs(12), async {
        while job(&c, submitted.id).await.state == nc_core::job::JobState::Pending {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .unwrap();
    let job_path = format!("{}/v1/jobs/{}", c.base, submitted.id);
    let manifest: Vec<nc_api::workspace::DatasetFile> = c
        .http
        .get(format!("{job_path}/project-manifest"))
        .bearer_auth(&c.device_token)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(manifest[0].bytes, 66 * 1024 * 1024);
    let chunk = c
        .http
        .get(format!("{job_path}/project-chunks/0/32"))
        .bearer_auth(&c.device_token)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .bytes()
        .await
        .unwrap();
    assert_eq!(chunk.as_ref(), bytes);
    let mut download = c
        .http
        .get(format!("{job_path}/project-download/0"))
        .bearer_auth(&c.user)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    assert_eq!(download.content_length(), Some(manifest[0].bytes as u64));
    let legacy = c
        .http
        .get(format!("{job_path}/files/project/0"))
        .bearer_auth(&c.user)
        .send()
        .await
        .unwrap();
    assert_eq!(legacy.status(), reqwest::StatusCode::BAD_REQUEST);
    assert!(
        download
            .chunk()
            .await
            .unwrap()
            .unwrap()
            .iter()
            .all(|&byte| byte == 19)
    );
    drop(download);
    db.drop().await;
}

#[tokio::test]
async fn training_rounds_keep_the_completed_checkpoint_on_retry() {
    let Some(db) = TestDb::new("training_rounds").await else {
        return;
    };
    let c = setup(db.pool.clone()).await;
    let second = common::register_device(&c.http, &c.base, &c.user, "second worker").await;
    let root = format!("{}/v1/rooms/{}", c.base, c.room);
    c.http
        .post(format!("{root}/devices"))
        .bearer_auth(&c.user)
        .json(&AttachDeviceRequest {
            device_id: second.id,
        })
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    let id = uuid::Uuid::now_v7();
    let mut req = job_spec("AI training");
    req["id"] = json!(id);
    req["rounds"] = json!(2);
    req["workers"] = json!([c.device, second.id]);
    req["spec"]["image"] = json!(PYTORCH_CUDA_IMAGE);
    req["spec"]["resources"]["gpu"] = json!({ "vram_bytes": 512 * 1024 * 1024 });
    c.http
        .post(format!("{root}/training"))
        .bearer_auth(&c.user)
        .json(&req)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();

    let pool = &db.pool;
    let wait_for = |step: i32, status: &'static str| async move {
        tokio::time::timeout(Duration::from_secs(12), async {
            loop {
                if let Some(jobs) = sqlx::query_scalar::<_, Vec<uuid::Uuid>>(
                    "SELECT jobs FROM automations WHERE id=$1 AND step=$2 AND status=$3",
                )
                .bind(id)
                .bind(step)
                .bind(status)
                .fetch_optional(pool)
                .await
                .unwrap()
                {
                    return jobs;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .unwrap()
    };
    let jobs = wait_for(0, "running").await;
    let workers: Vec<(uuid::Uuid, String)> = sqlx::query_as(
        "SELECT id,spec #>> '{placement,pin_device}' FROM jobs WHERE parent_id=$1 AND kind='partition' ORDER BY partition"
    ).bind(jobs[0]).fetch_all(pool).await.unwrap();
    assert_eq!(
        workers
            .iter()
            .map(|worker| worker.1.clone())
            .collect::<Vec<_>>(),
        vec![c.device.to_string(), second.id.to_string()]
    );

    // The separate SDK test exercises the actual reducer. Here, record mock
    // successful stages in PostgreSQL to test pinning, barriers and durable retry.
    let publish = |producer: uuid::Uuid, name: String| async move {
        let mut tx = pool.begin().await.unwrap();
        sqlx::query("UPDATE jobs SET state='SUCCEEDED' WHERE id=$1")
            .bind(producer)
            .execute(&mut *tx)
            .await
            .unwrap();
        sqlx::query("INSERT INTO objects(id,scope_job,name,manifest_hash,size_bytes,producer_job,producer_epoch)
                     SELECT $2,parent_id,$3,$4,1,id,current_epoch FROM jobs WHERE id=$1")
            .bind(producer).bind(uuid::Uuid::now_v7()).bind(name).bind(vec![1u8;32]).execute(&mut *tx).await.unwrap();
        tx.commit().await.unwrap();
    };
    for (index, (worker, _)) in workers.into_iter().enumerate() {
        publish(worker, format!("gradient-{index}")).await;
    }
    let reduce = tokio::time::timeout(Duration::from_secs(12), async {
        loop {
            if let Some(id) = sqlx::query_scalar::<_, uuid::Uuid>(
                "SELECT id FROM jobs WHERE parent_id=$1 AND kind='reduce'",
            )
            .bind(jobs[0])
            .fetch_optional(pool)
            .await
            .unwrap()
            {
                break id;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .unwrap();
    publish(reduce, "training-state".into()).await;
    assert_eq!(wait_for(1, "running").await, jobs);
    let linked = job(&c, nc_core::JobId(jobs[1])).await;
    assert_eq!(linked.spec.objects[0].scope.0, jobs[0]);
    assert_eq!(linked.spec.objects[0].name, "training-state");
    c.http
        .post(format!("{}/v1/jobs/{}/cancel", c.base, jobs[1]))
        .bearer_auth(&c.user)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    wait_for(1, "failed").await;
    c.http
        .post(format!("{root}/training/{id}/resume"))
        .bearer_auth(&c.user)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    let retried = wait_for(1, "running").await;
    assert_eq!(retried[0], jobs[0]);
    assert_ne!(retried[1], jobs[1]);
    let linked = job(&c, nc_core::JobId(retried[1])).await;
    assert_eq!(linked.spec.objects[0].scope.0, jobs[0]);
    db.drop().await;
}

#[tokio::test]
async fn grant_renew_complete_and_fencing() {
    let Some(db) = TestDb::new("l").await else {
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
    expire_lease(&db.pool, j.id).await;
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
    // The execution history keeps the device's reason. (`waiting_reason` is live status:
    // the placement loop may already have replaced it with its own explanation.)
    let e = v
        .executions
        .iter()
        .find(|e| e.epoch.0 == 1)
        .expect("execution 1");
    assert_eq!(e.state, "REJECTED");
    assert!(
        e.reason
            .as_deref()
            .unwrap_or("")
            .contains("owner disabled sharing"),
        "{e:?}"
    );
    assert!(v.waiting_reason.is_some());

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
    let Some(db) = TestDb::new("l").await else {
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
    // A device that retries after a lost reply (control plane restart) gets the same
    // checkpoint, not an error or a second one (checked by `checkpoints.len()` below).
    assert_eq!(exec(&c, j.id, 1, "checkpoints", reg(1)).await, 200);
    // Let the lease lapse → re-granted under epoch 2 with a restore source.
    expire_lease(&db.pool, j.id).await;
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

#[tokio::test]
async fn retention_releases_old_and_finished_checkpoints() {
    let Some(db) = TestDb::new("l").await else {
        return;
    };
    let c = setup(db.pool.clone()).await;
    let mut body = job_spec("retain");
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
    let hash = |seq: u64| format!("{seq:02}").repeat(32);
    for seq in 1..=3u64 {
        let reg = json!({ "seq": seq, "manifest_hash": hash(seq), "size_bytes": 10, "new_bytes": 10,
                          "step": seq * 10, "state_digest": "d", "create_ms": 1, "ingest_ms": 1 });
        assert_eq!(exec(&c, j.id, 1, "checkpoints", reg).await, 200);
    }
    let retained = |r: &HeartbeatResponse| {
        let mut v = r.retain.clone().expect("retain list");
        v.sort();
        v
    };
    // Keep the newest 2 per job: seq 1 is released.
    let mut r = heartbeat_with(&c, vec![]).await;
    for _ in 0..50 {
        if retained(&r).len() == 2 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
        r = heartbeat_with(&c, vec![]).await;
    }
    assert_eq!(retained(&r), vec![hash(2), hash(3)]);
    // The device reports it lost seq 2: no longer a holder.
    let r = heartbeat_with(&c, vec![hash(2)]).await;
    assert_eq!(retained(&r), vec![hash(3)]);
    let v = job(&c, j.id).await;
    assert_eq!(
        v.checkpoints.len(),
        3,
        "checkpoint records stay; only replicas go"
    );
    // Once the job finished (linger 0 here), its last checkpoint is released too.
    let done = json!({ "exit_code": 0, "oom_killed": false, "error": null, "result": { "x": 1 }, "log_lines": [], "duration_ms": 5 });
    assert_eq!(exec(&c, j.id, 1, "complete", done).await, 200);
    let mut r = heartbeat_with(&c, vec![]).await;
    for _ in 0..50 {
        if retained(&r).is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
        r = heartbeat_with(&c, vec![]).await;
    }
    assert_eq!(retained(&r), Vec::<String>::new());
    db.drop().await;
}

async fn wait_holder(c: &Ctx, id: nc_core::JobId) -> JobView {
    let mut v = job(c, id).await;
    for _ in 0..100 {
        if v.lease_holder.is_some() {
            break;
        }
        heartbeat(c).await;
        tokio::time::sleep(Duration::from_millis(100)).await;
        v = job(c, id).await;
    }
    assert_eq!(
        v.lease_holder,
        Some(c.device),
        "{} not placed: {:?}",
        v.name,
        v.waiting_reason
    );
    v
}

async fn wait_group(c: &Ctx, id: nc_core::JobId, until: impl Fn(&JobView) -> bool) -> JobView {
    let mut v = job(c, id).await;
    for _ in 0..100 {
        if until(&v) {
            break;
        }
        heartbeat(c).await;
        tokio::time::sleep(Duration::from_millis(100)).await;
        v = job(c, id).await;
    }
    v
}

fn done(result: serde_json::Value, exit_code: i64) -> serde_json::Value {
    json!({ "exit_code": exit_code, "oom_killed": false, "error": null, "result": result, "log_lines": [], "duration_ms": 5 })
}

#[tokio::test]
async fn workspace_batch_preserves_files_results_and_retry_fences() {
    use nc_api::workspace::{JobFileDownload, JobFiles, WorkspaceFiles};
    use nc_core::job::JobState;

    let Some(db) = TestDb::new("workspace").await else {
        return;
    };
    let mut c = setup(db.pool.clone()).await;
    let url = format!("{}/v1/rooms/{}/workspace-jobs", c.base, c.room);
    let request_id = nc_core::JobId::new();
    let mut body = job_spec("Image batch");
    body["request_id"] = json!(request_id);
    body["files"] =
        json!({ "image.bin": B64.encode([0, 255, 42]), "other.bin": B64.encode([255]) });
    body["spec"]["project"] = json!({ "entry": null });
    body["spec"]["plan"] = json!({ "kind": "batch", "items": [
        { "kind": "file", "path": "image.bin" }, { "kind": "file", "path": "other.bin" }
    ] });
    body["spec"]["partitions"] = json!(2);
    body["spec"]["max_retries"] = json!(1);
    body["spec"]["collect_outputs"] = json!(true);
    let submit = |url: &str, body: &serde_json::Value| {
        c.http.post(url).bearer_auth(&c.user).json(body).send()
    };
    let parent: JobView = submit(&url, &body)
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(parent.id, request_id);
    assert_eq!(parent.spec.project.unwrap().snapshot, Some(parent.id));
    let repeat: JobView = submit(&url, &body)
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(repeat.id, parent.id);
    let children = parent.children;
    assert_eq!(children.len(), 2);
    assert_eq!(
        children[0].state,
        JobState::Pending,
        "older agents cannot run a workspace job"
    );
    let first = children[0].id;
    let second = children[1].id;

    let device_files = format!("{}/v1/jobs/{first}/project-files", c.base);
    assert_eq!(
        c.http
            .get(&device_files)
            .bearer_auth(&c.device_token)
            .send()
            .await
            .unwrap()
            .status(),
        404
    );
    let outsider = register_account(&c.http, &c.base, "outsider@example.com", "Outside").await;
    let outside_device =
        common::register_device(&c.http, &c.base, &outsider.token, "outside").await;
    assert_eq!(
        c.http
            .get(&device_files)
            .bearer_auth(&outside_device.token)
            .send()
            .await
            .unwrap()
            .status(),
        404
    );
    let user_files = |job| format!("{}/v1/jobs/{job}/files", c.base);
    assert_eq!(
        c.http
            .get(user_files(first))
            .bearer_auth(&outsider.token)
            .send()
            .await
            .unwrap()
            .status(),
        404
    );

    c.job_workspaces = true;
    heartbeat(&c).await;
    let first_run = wait_holder(&c, first).await;
    let snapshot: JobFiles = c
        .http
        .get(&device_files)
        .bearer_auth(&c.device_token)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(snapshot.decode().unwrap()["image.bin"], [0, 255, 42]);
    assert_eq!(
        first_run.spec.env["NC_BATCH_ITEM"],
        r#"{"kind":"file","path":"image.bin"}"#
    );
    assert_eq!(
        exec(&c, first, first_run.epoch.0, "start", json!({})).await,
        200
    );
    assert_eq!(
        exec(
            &c,
            first,
            first_run.epoch.0,
            "complete",
            done(json!(null), 1)
        )
        .await,
        200
    );
    let mut retry = job(&c, first).await;
    for _ in 0..30 {
        if retry.epoch.0 > first_run.epoch.0 && retry.lease_holder.is_some() {
            break;
        }
        heartbeat(&c).await;
        tokio::time::sleep(Duration::from_millis(100)).await;
        retry = job(&c, first).await;
    }
    assert_eq!(retry.epoch.0, first_run.epoch.0 + 1);
    assert_eq!(
        exec(&c, first, retry.epoch.0, "start", json!({})).await,
        200
    );
    assert_eq!(
        exec(&c, first, retry.epoch.0, "complete", done(json!(null), 1)).await,
        200
    );
    assert_eq!(job(&c, first).await.state, JobState::Failed);
    assert_eq!(job(&c, parent.id).await.state, JobState::Running);
    assert_eq!(
        c.http
            .get(&device_files)
            .bearer_auth(&c.device_token)
            .send()
            .await
            .unwrap()
            .status(),
        404
    );

    heartbeat(&c).await;
    let second_run = wait_holder(&c, second).await;
    assert_eq!(
        exec(&c, second, second_run.epoch.0, "start", json!({})).await,
        200
    );
    let mut completion = done(json!({ "bytes": 1 }), 0);
    completion["outputs"] = json!({ "result.bin": B64.encode([255]) });
    assert_eq!(
        exec(
            &c,
            second,
            second_run.epoch.0,
            "complete",
            completion.clone()
        )
        .await,
        200
    );
    assert_eq!(
        exec(&c, second, second_run.epoch.0, "complete", completion).await,
        409
    );
    let settled = wait_group(&c, parent.id, |j| j.state.is_terminal()).await;
    assert_eq!(settled.state, JobState::Failed);
    assert_eq!(settled.result.unwrap()["items"][1]["result"]["bytes"], 1);
    let output: JobFileDownload = c
        .http
        .get(format!("{}/output/0", user_files(second)))
        .bearer_auth(&c.user)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(output.path, "result.bin");
    assert_eq!(B64.decode(output.data).unwrap(), [255]);

    body.as_object_mut().unwrap().remove("files");
    body["request_id"] = json!(nc_core::JobId::new());
    body["spec"]["project"]["snapshot"] = json!(parent.id);
    body["spec"]["name"] = json!("Image batch rerun");
    let other_room: RoomView = c
        .http
        .post(format!("{}/v1/rooms", c.base))
        .bearer_auth(&c.user)
        .json(&json!({ "name": "other" }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let mut unrelated = job_spec("Invalid cross-group object input");
    unrelated["spec"]["objects"] = json!([{ "scope": parent.id, "name": "test-data" }]);
    let other_jobs = format!("{}/v1/rooms/{}/jobs", c.base, other_room.id);
    assert_eq!(submit(&other_jobs, &unrelated).await.unwrap().status(), 400);
    assert_eq!(
        submit(
            &format!("{}/v1/rooms/{}/workspace-jobs", c.base, other_room.id),
            &body
        )
        .await
        .unwrap()
        .status(),
        404
    );
    let rerun: JobView = submit(&url, &body)
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let files: WorkspaceFiles = c
        .http
        .get(user_files(rerun.id))
        .bearer_auth(&c.user)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(files.project.len(), 2);
    let history = format!("{}/v1/rooms/{}/job-history?limit=1", c.base, c.room);
    let recent: Vec<JobHistoryItem> = c
        .http
        .get(&history)
        .bearer_auth(&c.user)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(recent[0].id, rerun.id);
    assert_eq!(recent[0].plan_kind.as_deref(), Some("batch"));
    let older: Vec<JobHistoryItem> = c
        .http
        .get(format!("{history}&before={}", rerun.id))
        .bearer_auth(&c.user)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(older[0].id, parent.id);
    db.drop().await;
}

#[tokio::test]
async fn elapsed_lease_cannot_commit_before_the_reaper_runs() {
    use nc_core::job::JobState;
    let Some(db) = TestDb::new("elapsed_lease").await else {
        return;
    };
    let c = setup_with_scheduler(db.pool.clone(), false).await;
    let j = submit(&c, "Expired lease").await;
    assert_eq!(j.lease_holder, Some(c.device));
    assert_eq!(exec(&c, j.id, j.epoch.0, "start", json!({})).await, 200);
    sqlx::query(
        "UPDATE jobs SET lease_expires_at = clock_timestamp() - interval '1 minute' WHERE id = $1",
    )
    .bind(j.id.0)
    .execute(&db.pool)
    .await
    .unwrap();
    assert_eq!(exec(&c, j.id, j.epoch.0, "renew", json!({})).await, 409);
    assert_eq!(
        exec(&c, j.id, j.epoch.0, "complete", done(json!({}), 0)).await,
        409
    );
    assert_eq!(job(&c, j.id).await.state, JobState::Running);
    db.drop().await;
}

#[tokio::test]
async fn distributed_job_runs_partitions_then_reduce() {
    let Some(db) = TestDb::new("l").await else {
        return;
    };
    let c = setup(db.pool.clone()).await;
    let mut body = job_spec("squares");
    body["spec"]["mode"] = json!("DISTRIBUTED");
    body["spec"]["partitions"] = json!(3);
    body["spec"]["reduce"] = json!(true);
    let g: JobView = c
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
    assert_eq!(g.kind, nc_core::job::JobKind::Group);
    assert_eq!(g.state, JobState::Running);
    assert_eq!(g.lease_holder, None, "a group is never placed itself");
    assert_eq!(g.children.len(), 3);
    // Each partition is an ordinary job: placed, started, completed with its own result.
    for (i, ch) in g.children.iter().enumerate() {
        assert_eq!(ch.partition, Some(i as u32));
        let v = wait_holder(&c, ch.id).await;
        assert_eq!(v.parent_id, Some(g.id));
        assert_eq!(v.spec.env["NC_PARTITION"], i.to_string());
        assert_eq!(v.spec.env["NC_PARTITIONS"], "3");
        assert_eq!(exec(&c, ch.id, 1, "start", json!({})).await, 200);
        assert_eq!(
            exec(&c, ch.id, 1, "complete", done(json!({ "sum": i * 10 }), 0)).await,
            200
        );
    }
    // All partitions done: the reduce stage starts with their results, in partition order.
    // (The view reads the group row and its stages separately: wait for both.)
    let v = wait_group(&c, g.id, |v| {
        v.children
            .iter()
            .any(|x| x.kind == nc_core::job::JobKind::Reduce)
            && v.progress.as_ref().is_some_and(|p| p.fraction >= 0.74)
    })
    .await;
    let reduce = v
        .children
        .iter()
        .find(|x| x.kind == nc_core::job::JobKind::Reduce)
        .unwrap();
    let r = wait_holder(&c, reduce.id).await;
    assert_eq!(r.spec.env["NC_REDUCE"], "1");
    let partials: serde_json::Value =
        serde_json::from_str(&r.spec.inline_files["partials.json"]).unwrap();
    assert_eq!(
        partials,
        json!([{ "sum": 0 }, { "sum": 10 }, { "sum": 20 }])
    );
    let p = v.progress.clone().unwrap();
    assert!(p.fraction >= 0.74, "3 of 4 stages done: {p:?}");
    assert_eq!(exec(&c, reduce.id, 1, "start", json!({})).await, 200);
    assert_eq!(
        exec(
            &c,
            reduce.id,
            1,
            "complete",
            done(json!({ "total": 30 }), 0)
        )
        .await,
        200
    );
    let v = wait_group(&c, g.id, |v| v.state.is_terminal()).await;
    assert_eq!(v.state, JobState::Succeeded);
    assert_eq!(v.result, Some(json!({ "total": 30 })));
    db.drop().await;
}

#[tokio::test]
async fn a_failed_partition_fails_the_group_and_cancels_the_rest() {
    let Some(db) = TestDb::new("l").await else {
        return;
    };
    let c = setup(db.pool.clone()).await;
    let mut body = job_spec("fragile");
    body["spec"]["partitions"] = json!(2);
    body["spec"]["max_retries"] = json!(0);
    let g: JobView = c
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
    let (first, second) = (g.children[0].id, g.children[1].id);
    for id in [first, second] {
        wait_holder(&c, id).await;
        assert_eq!(exec(&c, id, 1, "start", json!({})).await, 200);
    }
    assert_eq!(
        exec(&c, first, 1, "complete", done(serde_json::Value::Null, 1)).await,
        200
    );
    let v = wait_group(&c, g.id, |v| v.state.is_terminal()).await;
    assert_eq!(v.state, JobState::Failed);
    assert!(
        v.error
            .as_deref()
            .unwrap()
            .starts_with("partition 1/2 failed"),
        "{:?}",
        v.error
    );
    let s = job(&c, second).await;
    assert_eq!(
        s.state,
        JobState::Cancelled,
        "the other partition was cancelled"
    );
    // Its worker is fenced: completing now is refused.
    assert_eq!(
        exec(&c, second, 1, "complete", done(json!({}), 0)).await,
        409
    );
    db.drop().await;
}

async fn publish(
    c: &Ctx,
    job: nc_core::JobId,
    epoch: u64,
    name: &str,
    fill: u8,
) -> reqwest::StatusCode {
    exec(c, job, epoch, "objects", json!({ "name": name, "manifest_hash": format!("{fill:02x}").repeat(32), "size_bytes": 1000 })).await
}

#[tokio::test]
async fn objects_gate_placement_and_flow_into_reduce() {
    let Some(db) = TestDb::new("l").await else {
        return;
    };
    let c = setup(db.pool.clone()).await;
    // A producer runs; a consumer that needs its object waits until it is published.
    let producer = submit(&c, "producer").await;
    wait_holder(&c, producer.id).await;
    assert_eq!(exec(&c, producer.id, 1, "start", json!({})).await, 200);
    let mut body = job_spec("consumer");
    body["spec"]["objects"] = json!([{ "scope": producer.id, "name": "weights" }]);
    let consumer: JobView = c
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
    let v = wait_group(&c, consumer.id, |v| v.waiting_reason.is_some()).await;
    assert_eq!(v.lease_holder, None);
    assert!(
        v.waiting_reason
            .as_deref()
            .unwrap()
            .contains("waiting for object"),
        "{:?}",
        v.waiting_reason
    );
    // Only the current execution may publish.
    assert_eq!(publish(&c, producer.id, 7, "weights", 1).await, 409);
    assert_eq!(publish(&c, producer.id, 1, "Bad Name", 1).await, 400);
    assert_eq!(publish(&c, producer.id, 1, "weights", 1).await, 200);
    let p = job(&c, producer.id).await;
    assert_eq!(p.objects.len(), 1);
    assert_eq!(p.objects[0].holders, vec![c.device]);
    // Now the consumer is placed, and its agent learns where to fetch the input.
    wait_holder(&c, consumer.id).await;
    let inputs: Vec<ObjectView> = c
        .http
        .get(format!("{}/v1/jobs/{}/inputs", c.base, consumer.id))
        .bearer_auth(&c.device_token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(inputs.len(), 1);
    assert_eq!(inputs[0].manifest_hash, "01".repeat(32));
    assert_eq!(inputs[0].holders, vec![c.device]);

    // Partitions publish into their group; the reduce stage inherits every object.
    let mut body = job_spec("shards");
    body["spec"]["partitions"] = json!(2);
    body["spec"]["reduce"] = json!(true);
    let g: JobView = c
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
    for (i, ch) in g.children.iter().enumerate() {
        wait_holder(&c, ch.id).await;
        assert_eq!(exec(&c, ch.id, 1, "start", json!({})).await, 200);
        assert_eq!(
            publish(&c, ch.id, 1, &format!("part-{i}"), 2 + i as u8).await,
            200
        );
        assert_eq!(
            exec(&c, ch.id, 1, "complete", done(json!({ "i": i }), 0)).await,
            200
        );
    }
    let v = wait_group(&c, g.id, |v| {
        v.children
            .iter()
            .any(|x| x.kind == nc_core::job::JobKind::Reduce)
    })
    .await;
    assert_eq!(
        v.objects
            .iter()
            .map(|o| o.name.as_str())
            .collect::<Vec<_>>(),
        ["part-0", "part-1"]
    );
    let reduce = v
        .children
        .iter()
        .find(|x| x.kind == nc_core::job::JobKind::Reduce)
        .unwrap();
    let r = job(&c, reduce.id).await;
    let names: Vec<&str> = r.spec.objects.iter().map(|o| o.name.as_str()).collect();
    assert_eq!(names, ["part-0", "part-1"]);
    assert!(r.spec.objects.iter().all(|o| o.scope == g.id));
    db.drop().await;
}

/// A computer removed from a room loses its running job at once: renew and complete are
/// refused (stale), and the job is granted again under a new epoch.
#[tokio::test]
async fn a_device_removed_from_the_room_loses_its_executions() {
    let Some(db) = TestDb::new("l").await else {
        return;
    };
    let c = setup(db.pool.clone()).await;
    let j = submit(&c, "removed").await;
    poll(&c).await;
    assert_eq!(exec(&c, j.id, 1, "start", json!({})).await, 200);
    let r = c
        .http
        .delete(format!(
            "{}/v1/rooms/{}/devices/{}",
            c.base, c.room, c.device
        ))
        .bearer_auth(&c.user)
        .send()
        .await
        .unwrap();
    assert!(r.status().is_success(), "{}", r.status());
    let renew = json!({ "progress": null, "log_lines": [] });
    assert_eq!(exec(&c, j.id, 1, "renew", renew).await, 409);
    let done = json!({ "exit_code": 0, "oom_killed": false, "error": null, "result": { "x": 1 }, "log_lines": [], "duration_ms": 5 });
    assert_eq!(exec(&c, j.id, 1, "complete", done).await, 409);
    // The lease ended: the job leaves the removed device (LOST, to be placed again; there is
    // no other device here).
    let left = |v: &JobView| v.epoch.0 > 1 || matches!(v.state, JobState::Lost | JobState::Pending);
    let mut v = job(&c, j.id).await;
    for _ in 0..100 {
        if left(&v) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
        v = job(&c, j.id).await;
    }
    assert!(left(&v), "{:?} epoch {}", v.state, v.epoch.0);
    assert_ne!(v.state, JobState::Succeeded);
    db.drop().await;
}

#[tokio::test]
async fn estimate_is_a_read_only_dry_run_for_members() {
    let Some(db) = TestDb::new("estimate").await else {
        return;
    };
    let c = setup_with_scheduler(db.pool.clone(), false).await;
    let estimate = |token: String| {
        c.http
            .post(format!("{}/v1/rooms/{}/jobs/estimate", c.base, c.room))
            .bearer_auth(token)
            .json(&job_spec("estimate me"))
            .send()
    };

    let r = estimate(c.user.clone()).await.unwrap();
    assert!(r.status().is_success(), "{}", r.status());
    let body: serde_json::Value = r.json().await.unwrap();
    assert_eq!(body["decision"]["chosen"], json!(c.device.to_string()));
    assert_eq!(body["runtime_known"], json!(true));
    assert!(
        body["decision"]["candidates"][0]["terms"]["ect_s"]
            .as_f64()
            .unwrap()
            > 0.0,
        "{body}"
    );

    // A split job is estimated by one of its pieces, which keep its choice of computers.
    let split = |only: Vec<String>| {
        let mut req = job_spec("estimate split");
        req["spec"]["mode"] = json!("DISTRIBUTED");
        req["spec"]["partitions"] = json!(4);
        req["spec"]["placement"]["only_devices"] = json!(only);
        c.http
            .post(format!("{}/v1/rooms/{}/jobs/estimate", c.base, c.room))
            .bearer_auth(c.user.clone())
            .json(&req)
            .send()
    };
    let body: serde_json::Value = split(vec![]).await.unwrap().json().await.unwrap();
    assert_eq!(
        body["decision"]["chosen"],
        json!(c.device.to_string()),
        "{body}"
    );
    assert_eq!(body["tasks"], json!(4));
    let elsewhere = uuid::Uuid::new_v4().to_string();
    let body: serde_json::Value = split(vec![elsewhere]).await.unwrap().json().await.unwrap();
    assert_eq!(
        body["decision"]["chosen"],
        serde_json::Value::Null,
        "{body}"
    );
    assert!(
        body["decision"]["candidates"][0]["rejections"]
            .to_string()
            .contains("not one of the computers chosen"),
        "{body}"
    );

    // Nothing was submitted, reserved or audited.
    let jobs: i64 = sqlx::query_scalar("SELECT count(*) FROM jobs")
        .fetch_one(&db.pool)
        .await
        .unwrap();
    assert_eq!(jobs, 0);

    // Someone outside the room cannot ask, nor learn that the room exists.
    let outsider = register_account(&c.http, &c.base, "outsider@example.org", "Outsider").await;
    let r = estimate(outsider.token).await.unwrap();
    assert_eq!(r.status(), reqwest::StatusCode::NOT_FOUND);

    // A device's own busy text never reaches other members: only the fixed reason does.
    heartbeat_full(&c, vec![], Some("click http://evil.example to fix")).await;
    let body: serde_json::Value = estimate(c.user.clone())
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(body["decision"]["chosen"], serde_json::Value::Null);
    let rejections = body["decision"]["candidates"][0]["rejections"].to_string();
    assert!(
        rejections.contains(nc_core::policy::OWNER_ACTIVE),
        "{rejections}"
    );
    assert!(!rejections.contains("evil"), "{rejections}");
}

/// Placement from submit requests and from the background loop at the same moment must not
/// hand one device more than it shares. Four DISTRIBUTED jobs of 8 one-core partitions are
/// submitted at once to a device sharing 8 cores: exactly 8 partitions are granted, the rest
/// wait. (Before the capacity lock, each placement counted only the others' committed grants
/// and the device got more than 8, then refused the extras.)
#[tokio::test]
async fn concurrent_placements_never_over_grant_a_device() {
    let Some(db) = TestDb::new("l").await else {
        return;
    };
    let c = setup(db.pool.clone()).await;
    let submit_group = |name: String| {
        let mut body = job_spec(&name);
        body["spec"]["mode"] = json!("DISTRIBUTED");
        body["spec"]["partitions"] = json!(8);
        let request = c
            .http
            .post(format!("{}/v1/rooms/{}/jobs", c.base, c.room))
            .bearer_auth(&c.user)
            .json(&body);
        async move {
            let r = request.send().await.unwrap();
            assert!(r.status().is_success(), "{}", r.text().await.unwrap());
        }
    };
    futures::future::join_all((0..4).map(|i| submit_group(format!("wide-{i}")))).await;
    // Let the background loop try the waiting partitions a few times too.
    for _ in 0..5 {
        heartbeat(&c).await;
        tokio::time::sleep(Duration::from_millis(150)).await;
    }
    let (granted, cpu): (i64, i64) = sqlx::query_as(
        "SELECT count(*), COALESCE(sum((spec->'resources'->>'cpu_millicores')::bigint), 0)::bigint
         FROM jobs WHERE lease_holder = $1 AND state IN ('SCHEDULED','RUNNING')",
    )
    .bind(c.device.0)
    .fetch_one(&db.pool)
    .await
    .unwrap();
    assert_eq!(
        (granted, cpu),
        (8, 8000),
        "the device shares 8 cores: 8 one-core partitions at a time"
    );
    let waiting: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM jobs WHERE state = 'PENDING' AND kind = 'partition'",
    )
    .fetch_one(&db.pool)
    .await
    .unwrap();
    assert_eq!(waiting, 24, "the other partitions wait for room");
    db.drop().await;
}

/// A device that turns a job down for a passing reason (here: no room right now) is not
/// excluded: placement holds it back for the back-off (1 s in these tests), says so in the
/// waiting reason, and then grants the job to it again. A permanent refusal still excludes.
#[tokio::test]
async fn a_passing_refusal_waits_then_asks_the_same_device_again() {
    let Some(db) = TestDb::new("l").await else {
        return;
    };
    let c = setup(db.pool.clone()).await;
    let j = submit(&c, "busy-device").await;
    let v = wait_holder(&c, j.id).await;
    assert_eq!(v.epoch.0, 1);
    let full = json!({ "reason": "does not fit: cpu: requested 1000m > schedulable 0m", "retry_later": true });
    assert_eq!(exec(&c, j.id, 1, "reject", full).await, 200);

    let v = wait_group(&c, j.id, |v| {
        v.waiting_reason
            .as_deref()
            .is_some_and(|w| w.contains("turned this job down a moment ago"))
            || v.epoch.0 > 1
    })
    .await;
    if v.epoch.0 == 1 {
        assert_eq!(v.state, JobState::Pending);
        assert!(
            v.waiting_reason
                .as_deref()
                .unwrap()
                .contains("does not fit"),
            "the device's reason is shown: {:?}",
            v.waiting_reason
        );
    }
    let excluded: Vec<uuid::Uuid> =
        sqlx::query_scalar("SELECT excluded_devices FROM jobs WHERE id = $1")
            .bind(j.id.0)
            .fetch_one(&db.pool)
            .await
            .unwrap();
    assert!(excluded.is_empty(), "a passing refusal does not exclude");

    // After the back-off the same device gets the job again, under a new epoch.
    let v = wait_group(&c, j.id, |v| v.epoch.0 == 2 && v.lease_holder.is_some()).await;
    assert_eq!((v.epoch.0, v.lease_holder), (2, Some(c.device)));
    let e = v.executions.iter().find(|e| e.epoch.0 == 1).unwrap();
    assert_eq!(e.state, "REJECTED");

    // A permanent refusal (an older agent sends no flag) excludes the device for good.
    let never = json!({ "reason": "image not allowed by owner" });
    assert_eq!(exec(&c, j.id, 2, "reject", never).await, 200);
    tokio::time::sleep(Duration::from_millis(1500)).await;
    let v = wait_group(&c, j.id, |v| {
        v.waiting_reason
            .as_deref()
            .is_some_and(|w| w.contains("excluded after a previous rejection"))
    })
    .await;
    assert_eq!(
        (v.state, v.epoch.0, v.lease_holder),
        (JobState::Pending, 2, None)
    );
    db.drop().await;
}

/// Automatic split (`max_partitions`): the control plane chooses the number of partitions
/// at submission from the room's computers (here one sharing 8 cores, 1-core partitions)
/// and the expected time, and shows why as the group's decision. A long job splits over the
/// free slots; a short one stays one partition and still runs (and finishes) as a group.
#[tokio::test]
async fn automatic_splits_choose_partitions_from_the_room() {
    let Some(db) = TestDb::new("l").await else {
        return;
    };
    let c = setup(db.pool.clone()).await;
    let auto = |name: &str, secs: u64| {
        let mut body = job_spec(name);
        body["spec"]["mode"] = json!("DISTRIBUTED");
        body["spec"]["max_partitions"] = json!(8);
        body["spec"]["estimate"]["reference_runtime_s"] = json!(secs);
        body
    };
    let post = |path: &str, body: serde_json::Value| {
        c.http
            .post(format!("{}/v1/rooms/{}/{path}", c.base, c.room))
            .bearer_auth(&c.user)
            .json(&body)
            .send()
    };

    // The estimate shows the choice before anything is submitted.
    let e: serde_json::Value = post("jobs/estimate", auto("long", 120))
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(e["split"]["partitions"], 8, "{e}");
    assert_eq!(e["tasks"], 8);

    // 2 s of work: not worth splitting, but still a group of one that completes.
    let g: JobView = post("jobs", auto("short", 2))
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!((g.spec.partitions, g.children.len()), (Some(1), 1));
    let summary = |v: JobView| {
        v.decision
            .and_then(|d| d["summary"].as_str().map(String::from))
            .unwrap_or_default()
    };
    let why = summary(job(&c, g.id).await);
    assert!(why.starts_with("Not split"), "{why}");
    let only = g.children[0].id;
    wait_holder(&c, only).await;
    assert_eq!(exec(&c, only, 1, "start", json!({})).await, 200);
    assert_eq!(
        exec(&c, only, 1, "complete", done(json!({ "n": 1 }), 0)).await,
        200
    );
    let v = wait_group(&c, g.id, |v| v.state.is_terminal()).await;
    assert_eq!(v.state, JobState::Succeeded);
    assert_eq!(v.result, Some(json!({ "partitions": [{ "n": 1 }] })));

    // 120 s of work: 8 one-core partitions on the 8 free cores.
    let g: JobView = post("jobs", auto("long", 120))
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        g.spec.partitions,
        Some(8),
        "the stored job carries the choice"
    );
    assert_eq!(g.children.len(), 8);
    let why = summary(job(&c, g.id).await);
    assert!(
        why.starts_with("Split into 8 partitions over 1 computer"),
        "{why}"
    );
    db.drop().await;
}

/// A device reports what its health admits: here only checkpointable jobs, as when its CPU
/// temperature cannot be read. Placement keeps a plain job off it and says why, instead of
/// granting work the device would refuse, and grants a checkpointable job.
#[tokio::test]
async fn placement_follows_what_a_devices_health_admits() {
    let Some(db) = TestDb::new("l").await else {
        return;
    };
    let c = setup(db.pool.clone()).await;
    heartbeat_custom(&c, vec![], |s| {
        s.admission = Some(nc_core::health::AdmissionPolicy {
            allow_new_work: true,
            max_fraction_of_contribution: 0.5,
            only_checkpointable: true,
            max_new_job_minutes: None,
            concurrency_reduction: 0,
            blocked_gpus: vec![],
        })
    })
    .await;

    let plain = submit(&c, "plain").await;
    let v = wait_group(&c, plain.id, |v| v.waiting_reason.is_some()).await;
    assert_eq!((v.state, v.lease_holder), (JobState::Pending, None));
    let why = v.waiting_reason.unwrap();
    assert!(
        why.contains("health admits only checkpointable jobs right now"),
        "{why}"
    );

    let mut body = job_spec("checkpointed");
    body["spec"]["checkpoint"]["adapter"] = json!("app_protocol");
    body["spec"]["checkpoint"]["interval_seconds"] = json!(60);
    let r = c
        .http
        .post(format!("{}/v1/rooms/{}/jobs", c.base, c.room))
        .bearer_auth(&c.user)
        .json(&body)
        .send()
        .await
        .unwrap();
    assert!(r.status().is_success(), "{}", r.text().await.unwrap());
    let ck: JobView = r.json().await.unwrap();
    let v = wait_holder(&c, ck.id).await;
    assert_eq!(v.lease_holder, Some(c.device));
    db.drop().await;
}
