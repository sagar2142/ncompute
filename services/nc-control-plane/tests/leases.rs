//! Execution leases and epoch fencing (ADR-0007) against a real PostgreSQL.
//! Requires NC_TEST_DATABASE_URL (see tests/api.rs); skipped with a notice otherwise.

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;
use nc_api::control::*;
mod common;

use common::{TestDb, layers, standard_images};
use nc_control_plane::{
    AppState, Config, RetentionConfig, placement_pass, router, spawn_background,
};
use nc_core::job::PYTORCH_CUDA_IMAGE;
use nc_core::resources::CapacityView;
use serde_json::json;
use std::time::Duration;

struct Ctx {
    state: std::sync::Arc<AppState>,
    http: reqwest::Client,
    base: String,
    user: String,
    device: nc_core::DeviceId,
    device_token: String,
    room: nc_core::RoomId,
    job_workspaces: bool,
    dataset_streaming: bool,
    /// The device's owner allows package installs (ADR-0029); a change needs a newer version.
    package_installs: bool,
    policy_version: u64,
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
    setup_config(pool, start_scheduler, |_| {}).await
}

async fn setup_config(
    pool: sqlx::PgPool,
    start_scheduler: bool,
    edit: impl FnOnce(&mut Config),
) -> Ctx {
    let mut config = Config {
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
    edit(&mut config);
    let state = AppState::new(pool, config);
    if start_scheduler {
        spawn_background(state.clone());
    }
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let served = state.clone();
    tokio::spawn(async move { axum::serve(listener, router(served)).await.unwrap() });
    let http = reqwest::Client::new();

    let s = register_account(&http, &base, "owner@example.com", "o").await;
    let (device, device_token, dir) = enroll(&http, &base, &s.token, "worker", "x86_64").await;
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
    attach(&http, &base, &s.token, room.id, device).await;

    let ctx = Ctx {
        state: state.clone(),
        http,
        base,
        user: s.token,
        device,
        device_token,
        room: room.id,
        job_workspaces: false,
        dataset_streaming: false,
        package_installs: false,
        policy_version: 1,
        _dir: dir,
    };
    heartbeat(&ctx).await;
    ctx
}

/// Register a computer of `token`'s account and sign it in.
async fn enroll(
    http: &reqwest::Client,
    base: &str,
    token: &str,
    name: &str,
    arch: &str,
) -> (nc_core::DeviceId, String, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let ident = nc_identity::DeviceIdentity::load_or_create(dir.path(), name).unwrap();
    let inventory = {
        use nc_core::hardware::*;
        HardwareInventory {
            collected_at: chrono::Utc::now(),
            os: OsInfo {
                family: OsFamily::Linux,
                name: "t".into(),
                version: None,
                kernel: None,
                arch: arch.into(),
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
        .bearer_auth(token)
        .json(&RegisterDeviceRequest {
            name: name.into(),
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
    (reg.device_id, tok.token, dir)
}

async fn attach(
    http: &reqwest::Client,
    base: &str,
    token: &str,
    room: nc_core::RoomId,
    device: nc_core::DeviceId,
) {
    let _: RoomView = http
        .post(format!("{base}/v1/rooms/{}/devices", room))
        .bearer_auth(token)
        .json(&AttachDeviceRequest { device_id: device })
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
}

/// Another computer of the same person in the same group, seen through its own [`Ctx`].
async fn second_computer(c: &Ctx, name: &str, arch: &str) -> Ctx {
    let (device, device_token, dir) = enroll(&c.http, &c.base, &c.user, name, arch).await;
    attach(&c.http, &c.base, &c.user, c.room, device).await;
    let other = Ctx {
        state: c.state.clone(),
        http: c.http.clone(),
        base: c.base.clone(),
        user: c.user.clone(),
        device,
        device_token,
        room: c.room,
        job_workspaces: false,
        dataset_streaming: false,
        package_installs: false,
        policy_version: 1,
        _dir: dir,
    };
    heartbeat(&other).await;
    other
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
    let mut policy = nc_core::policy::SharingPolicy {
        enabled: true,
        version: c.policy_version,
        ..Default::default()
    };
    policy.workloads.allow_package_installs = c.package_installs;
    let mut summary = TelemetrySummary {
        sandbox_available: true,
        job_workspaces: c.job_workspaces,
        dataset_streaming: c.dataset_streaming,
        cached_images: standard_images(),
        teams: true,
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
    // Not from the answer: the background pass may be placing it at that moment.
    let j = submit(&c, "ok").await;
    let j = wait_holder(&c, j.id).await;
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
    // A fresh heartbeat first: on a slow runner the one from setup can be older than the online
    // window by now, and the job would wait instead of being granted.
    heartbeat(&c).await;
    let j = submit(&c, "expire").await;
    let j = wait_holder(&c, j.id).await;
    assert_eq!(j.state, JobState::Scheduled, "{:?}", j.waiting_reason);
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

/// A shared model's copy is the object of its finished download job. Retention kept it only
/// for the linger after the download (an hour by default), so it went under the model server
/// still using it, and a start that had chosen it waited forever. It now stays while a job
/// that takes it as an input is unfinished (then for the linger, 0 here).
#[tokio::test]
async fn retention_keeps_objects_that_unfinished_jobs_take_as_inputs() {
    let Some(db) = TestDb::new("l").await else {
        return;
    };
    let c = setup(db.pool.clone()).await;
    let submit = |body: serde_json::Value| {
        let c = &c;
        async move {
            let r = c
                .http
                .post(format!("{}/v1/rooms/{}/jobs", c.base, c.room))
                .bearer_auth(&c.user)
                .json(&body)
                .send()
                .await
                .unwrap();
            assert_eq!(r.status(), 200);
            r.json::<JobView>().await.unwrap().id
        }
    };
    let used = submit(job_spec("download")).await;
    let unused = submit(job_spec("other-download")).await;
    let mut body = job_spec("model-server");
    body["spec"]["objects"] = json!([{ "scope": used, "name": "model" }]);
    let server = submit(body).await;

    // Both downloads finish and publish `model`; nothing takes the second one.
    let object = |n: u8| uuid::Uuid::from_bytes([n; 16]);
    let mut tx = db.pool.begin().await.unwrap();
    for (n, producer) in [(1u8, used), (2, unused)] {
        sqlx::query("UPDATE jobs SET state='SUCCEEDED', finished_at=now() WHERE id=$1")
            .bind(producer.0)
            .execute(&mut *tx)
            .await
            .unwrap();
        sqlx::query("INSERT INTO objects(id,scope_job,name,manifest_hash,size_bytes,producer_job,producer_epoch)
                     VALUES($1,$2,'model',$3,1,$2,1)")
            .bind(object(n))
            .bind(producer.0)
            .bind(vec![n; 32])
            .execute(&mut *tx)
            .await
            .unwrap();
    }
    tx.commit().await.unwrap();
    let exists = |n: u8| {
        let pool = db.pool.clone();
        async move {
            sqlx::query_scalar::<_, i64>("SELECT count(*) FROM objects WHERE id=$1")
                .bind(object(n))
                .fetch_one(&pool)
                .await
                .unwrap()
                == 1
        }
    };
    let gone = |n: u8| async move {
        for _ in 0..100 {
            if !exists(n).await {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        false
    };
    assert!(
        gone(2).await,
        "an object nothing takes goes after the linger"
    );
    assert!(
        exists(1).await,
        "the model server has not finished: its input stays"
    );

    let r = c
        .http
        .post(format!("{}/v1/jobs/{server}/cancel", c.base))
        .bearer_auth(&c.user)
        .send()
        .await
        .unwrap();
    assert!(r.status().is_success(), "cancel: {}", r.status());
    assert!(
        gone(1).await,
        "once the server finished, its input goes after the linger"
    );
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

/// A job that ran out of memory is not tried again on the same device. With no other computer
/// it may use it ends, with the reason, instead of waiting for ever; with one it goes there.
#[tokio::test]
async fn out_of_memory_ends_a_job_that_has_nowhere_else_to_go() {
    let Some(db) = TestDb::new("l").await else {
        return;
    };
    let c = setup(db.pool.clone()).await;
    let killed = json!({ "exit_code": 137, "oom_killed": true, "error": null, "result": null, "log_lines": [], "duration_ms": 5 });
    let j = submit(&c, "too big").await;
    wait_holder(&c, j.id).await;
    assert_eq!(exec(&c, j.id, 1, "complete", killed.clone()).await, 200);
    let v = job(&c, j.id).await;
    assert_eq!(v.state, JobState::Failed);
    assert!(v.error.as_deref().unwrap().starts_with("out of memory"));

    let j = submit(&c, "too big here").await;
    wait_holder(&c, j.id).await;
    let second = second_computer(&c, "second", "x86_64").await;
    assert_eq!(exec(&c, j.id, 1, "complete", killed).await, 200);
    let v = wait_group(&c, j.id, |v| v.lease_holder.is_some()).await;
    assert_eq!((v.epoch.0, v.lease_holder), (2, Some(second.device)));
    assert!(v.error.as_deref().unwrap().starts_with("out of memory"));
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

// ---------------------------------------------------------------- fair sharing (ADR-0028)

/// A second member of the test room; returns their session token.
async fn add_member(c: &Ctx, pool: &sqlx::PgPool, email: &str) -> String {
    let s = register_account(&c.http, &c.base, email, "m").await;
    sqlx::query("INSERT INTO room_members(room_id, account_id, role) VALUES ($1, $2, 'member')")
        .bind(c.room.0)
        .bind(s.account_id.0)
        .execute(pool)
        .await
        .unwrap();
    s.token
}

/// A job of `cpu` millicores at `priority`, optionally saving checkpoints.
fn sized_spec(name: &str, cpu: u64, priority: &str, checkpoints: bool) -> serde_json::Value {
    let mut body = job_spec(name);
    body["spec"]["resources"]["cpu_millicores"] = json!(cpu);
    body["spec"]["priority"] = json!(priority);
    if checkpoints {
        body["spec"]["checkpoint"]["adapter"] = json!("app_protocol");
    }
    body
}

async fn submit_as(c: &Ctx, token: &str, body: &serde_json::Value) -> reqwest::Response {
    c.http
        .post(format!("{}/v1/rooms/{}/jobs", c.base, c.room))
        .bearer_auth(token)
        .json(body)
        .send()
        .await
        .unwrap()
}

async fn submitted(c: &Ctx, token: &str, body: &serde_json::Value) -> JobView {
    let r = submit_as(c, token, body).await;
    assert!(r.status().is_success(), "{}", r.text().await.unwrap());
    r.json().await.unwrap()
}

/// Fair-sharing tests place jobs one pass at a time (no background loop), so a pass never
/// sees the computer change halfway through it.
async fn fair_setup(pool: sqlx::PgPool) -> Ctx {
    setup_config(pool, false, |cfg| {
        cfg.fair_share.preempt_after = chrono::Duration::zero();
        cfg.fair_share.min_run = chrono::Duration::zero();
    })
    .await
}

/// Heartbeat and run a placement pass until `until` holds (at most 30 passes).
async fn wait_for(c: &Ctx, mut until: impl AsyncFnMut() -> bool) {
    for _ in 0..30 {
        if until().await {
            return;
        }
        heartbeat(c).await;
        placement_pass(&c.state).await;
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let jobs: Vec<(String, String, Option<String>)> =
        sqlx::query_as("SELECT name, state, waiting_reason FROM jobs ORDER BY created_at")
            .fetch_all(&c.state.pool)
            .await
            .unwrap();
    panic!("condition not reached: {jobs:#?}");
}

async fn granted_names(pool: &sqlx::PgPool, device: nc_core::DeviceId) -> Vec<String> {
    sqlx::query_scalar(
        "SELECT name FROM jobs WHERE lease_holder = $1 AND state IN ('SCHEDULED','RUNNING') ORDER BY name",
    )
    .bind(device.0)
    .fetch_all(pool)
    .await
    .unwrap()
}

/// With one computer busy, a member who queued 10 jobs does not keep another member's 2 jobs
/// waiting: when 8 cores free up, both members' jobs take turns.
#[tokio::test]
async fn waiting_jobs_take_turns_between_members() {
    let Some(db) = TestDb::new("l").await else {
        return;
    };
    let c = fair_setup(db.pool.clone()).await;
    let member = add_member(&c, &db.pool, "member@example.com").await;
    // The owner is using the computer (game mode): jobs queue up meanwhile.
    heartbeat_full(&c, vec![], Some("busy")).await;
    for i in 0..10 {
        submitted(&c, &c.user, &job_spec(&format!("owner-{i}"))).await;
    }
    for i in 0..2 {
        submitted(&c, &member, &job_spec(&format!("member-{i}"))).await;
    }
    placement_pass(&c.state).await;
    assert!(granted_names(&db.pool, c.device).await.is_empty());
    let pool = db.pool.clone();
    wait_for(&c, async || granted_names(&pool, c.device).await.len() == 8).await;
    let names = granted_names(&db.pool, c.device).await;
    assert!(
        names.contains(&"member-0".into()) && names.contains(&"member-1".into()),
        "{names:?}"
    );
    assert_eq!(
        names.iter().filter(|n| n.starts_with("owner-")).count(),
        6,
        "{names:?}"
    );
    // Within one member, the oldest jobs go first.
    assert!(
        names.contains(&"owner-0".into()) && !names.contains(&"owner-9".into()),
        "{names:?}"
    );
    db.drop().await;
}

/// High priority is the managers' to give, and goes ahead of normal and low work.
#[tokio::test]
async fn high_priority_is_for_managers_and_goes_first() {
    let Some(db) = TestDb::new("l").await else {
        return;
    };
    let c = fair_setup(db.pool.clone()).await;
    let member = add_member(&c, &db.pool, "member@example.com").await;
    let r = submit_as(&c, &member, &sized_spec("mine-first", 1000, "high", false)).await;
    assert_eq!(r.status(), 403);
    assert!(r.text().await.unwrap().contains("owner and admins"));

    heartbeat_full(&c, vec![], Some("busy")).await;
    let low = submitted(&c, &c.user, &sized_spec("low", 8000, "low", false)).await;
    let normal = submitted(&c, &member, &sized_spec("normal", 8000, "normal", false)).await;
    let high = submitted(&c, &c.user, &sized_spec("high", 8000, "high", false)).await;
    assert_eq!(
        job(&c, low.id).await.spec.priority,
        nc_core::job::Priority::Low
    );
    let pool = db.pool.clone();
    wait_for(&c, async || {
        !granted_names(&pool, c.device).await.is_empty()
    })
    .await;
    assert_eq!(
        granted_names(&db.pool, c.device).await,
        vec!["high".to_string()]
    );
    // The high job ends: normal goes before low (which came first).
    assert_eq!(exec(&c, high.id, 1, "start", json!({})).await, 200);
    assert_eq!(
        exec(&c, high.id, 1, "complete", done(json!(1), 0)).await,
        200
    );
    wait_for(&c, async || {
        granted_names(&pool, c.device).await == vec!["normal".to_string()]
    })
    .await;
    assert_eq!(job(&c, low.id).await.state, nc_core::job::JobState::Pending);
    let _ = normal;
    db.drop().await;
}

/// The device's pending command for `job`, if the control plane sent one.
async fn command_for(c: &Ctx, job: nc_core::JobId, want: &str) -> Option<CommandEnvelope> {
    poll(c)
        .await
        .commands
        .into_iter()
        .find(|e| match &e.command {
            DeviceCommand::Checkpoint {
                job_id,
                pause,
                migration_id,
                ..
            } => want == "checkpoint" && *job_id == job && *pause && migration_id.is_none(),
            DeviceCommand::Resume {
                job_id,
                migration_id,
                ..
            } => want == "resume" && *job_id == job && migration_id.is_none(),
            _ => false,
        })
}

async fn ack(c: &Ctx, cmd: i64, ok: bool) {
    let r = c
        .http
        .post(format!(
            "{}/v1/devices/{}/commands/{cmd}/ack",
            c.base, c.device
        ))
        .bearer_auth(&c.device_token)
        .json(&json!({ "ok": ok, "error": null, "data": {} }))
        .send()
        .await
        .unwrap();
    assert!(r.status().is_success(), "{}", r.text().await.unwrap());
}

/// A low-priority job that saves checkpoints fills the computer; a normal job then waits.
/// Returns (low, normal).
async fn computer_full_of_low_priority_work(c: &Ctx, member: &str) -> (JobView, JobView) {
    let low = submitted(c, &c.user, &sized_spec("low", 8000, "low", true)).await;
    assert_eq!(job(c, low.id).await.lease_holder, Some(c.device));
    assert_eq!(exec(c, low.id, 1, "start", json!({})).await, 200);
    let normal = submitted(c, member, &sized_spec("normal", 8000, "normal", false)).await;
    (low, normal)
}

fn checkpoint(seq: u64) -> serde_json::Value {
    json!({ "seq": seq, "manifest_hash": "cd".repeat(32), "size_bytes": 10, "new_bytes": 10,
            "step": seq, "state_digest": "d", "create_ms": 1, "ingest_ms": 1 })
}

/// The waiting normal job pauses the low one: a checkpoint first, then the low job goes back
/// to the queue (no attempt used up), the normal job runs, and the low job resumes from its
/// checkpoint afterwards.
#[tokio::test]
async fn a_waiting_job_pauses_a_lower_priority_job_that_saves_checkpoints() {
    let Some(db) = TestDb::new("l").await else {
        return;
    };
    let c = fair_setup(db.pool.clone()).await;
    let member = add_member(&c, &db.pool, "member@example.com").await;
    let (low, normal) = computer_full_of_low_priority_work(&c, &member).await;

    let mut cmd = None;
    wait_for(&c, async || {
        cmd = command_for(&c, low.id, "checkpoint").await;
        cmd.is_some()
    })
    .await;
    let waiting = job(&c, normal.id).await;
    assert!(
        waiting
            .waiting_reason
            .as_deref()
            .unwrap_or("")
            .starts_with("Making room on worker"),
        "{:?}",
        waiting.waiting_reason
    );
    // Not yet: the low job keeps its lease until its checkpoint is saved.
    assert_eq!(job(&c, low.id).await.state, nc_core::job::JobState::Running);

    assert_eq!(exec(&c, low.id, 1, "checkpoints", checkpoint(1)).await, 200);
    ack(&c, cmd.unwrap().id, true).await;
    let paused = job(&c, low.id).await;
    assert_eq!(paused.state, nc_core::job::JobState::Pending);
    assert_eq!(
        paused.waiting_reason.as_deref(),
        Some(nc_control_plane::fairshare::PAUSED_REASON)
    );
    assert_eq!(paused.attempts, 0, "making room does not use up a retry");
    assert_eq!(paused.executions[0].state, "FENCED");
    assert!(
        poll(&c).await.valid.iter().all(|e| e.job_id != low.id),
        "the device stops it"
    );

    let pool = db.pool.clone();
    wait_for(&c, async || {
        granted_names(&pool, c.device).await == vec!["normal".to_string()]
    })
    .await;
    // The computer is still stopping the paused job and turns the grant down for now: the
    // paused job must not take the room back meanwhile.
    let n = job(&c, normal.id).await;
    let busy = json!({ "reason": "does not fit: cpu: requested 8000m > schedulable 0m", "retry_later": true });
    assert_eq!(exec(&c, normal.id, n.epoch.0, "reject", busy).await, 200);
    for _ in 0..5 {
        heartbeat(&c).await;
        placement_pass(&c.state).await;
    }
    // (The normal job may be granted again already: its back-off is 1 s in tests.)
    let held = granted_names(&pool, c.device).await;
    assert!(
        !held.contains(&"low".to_string()),
        "the paused job waits for the job it made room for: {held:?}"
    );
    assert_eq!(job(&c, low.id).await.state, nc_core::job::JobState::Pending);
    sqlx::query("DELETE FROM job_declines")
        .execute(&pool)
        .await
        .unwrap(); // its back-off is over
    wait_for(&c, async || {
        granted_names(&pool, c.device).await == vec!["normal".to_string()]
    })
    .await;
    let n = job(&c, normal.id).await;
    assert_eq!(
        exec(&c, normal.id, n.epoch.0, "start", json!({})).await,
        200
    );
    assert_eq!(
        exec(&c, normal.id, n.epoch.0, "complete", done(json!(2), 0)).await,
        200
    );

    wait_for(&c, async || {
        granted_names(&pool, c.device).await == vec!["low".to_string()]
    })
    .await;
    let resumed = job(&c, low.id).await;
    assert_eq!(resumed.epoch.0, 2);
    let grant = poll(&c)
        .await
        .assignments
        .into_iter()
        .find(|a| a.job_id == low.id)
        .expect("re-grant");
    assert_eq!(grant.restore.expect("resumes from its checkpoint").seq, 1);
    let events: i64 =
        sqlx::query_scalar("SELECT count(*) FROM audit_log WHERE action = 'job.preempted'")
            .fetch_one(&db.pool)
            .await
            .unwrap();
    assert_eq!(events, 1);
    db.drop().await;
}

/// When the waiting job no longer needs the room (cancelled here) before the checkpoint is
/// saved, the paused job is told to carry on and keeps running where it is. Jobs that do not
/// save checkpoints, or have a higher priority, are never paused.
#[tokio::test]
async fn a_pause_no_longer_needed_is_called_off() {
    let Some(db) = TestDb::new("l").await else {
        return;
    };
    let c = fair_setup(db.pool.clone()).await;
    let member = add_member(&c, &db.pool, "member@example.com").await;
    let (low, normal) = computer_full_of_low_priority_work(&c, &member).await;
    let mut cmd = None;
    wait_for(&c, async || {
        cmd = command_for(&c, low.id, "checkpoint").await;
        cmd.is_some()
    })
    .await;
    let r = c
        .http
        .post(format!("{}/v1/jobs/{}/cancel", c.base, normal.id))
        .bearer_auth(&member)
        .send()
        .await
        .unwrap();
    assert!(r.status().is_success());
    wait_for(&c, async || {
        command_for(&c, low.id, "resume").await.is_some()
    })
    .await;
    ack(&c, cmd.unwrap().id, true).await; // the late checkpoint changes nothing
    let kept = job(&c, low.id).await;
    assert_eq!(
        (kept.state, kept.epoch.0),
        (nc_core::job::JobState::Running, 1)
    );
    let marker: Option<chrono::DateTime<chrono::Utc>> =
        sqlx::query_scalar("SELECT preempt_requested_at FROM jobs WHERE id = $1")
            .bind(low.id.0)
            .fetch_one(&db.pool)
            .await
            .unwrap();
    assert!(marker.is_none());

    // A job without checkpoints is never paused, whatever waits.
    assert_eq!(
        exec(&c, low.id, 1, "complete", done(json!(0), 0)).await,
        200
    );
    let plain = submitted(&c, &c.user, &sized_spec("plain-low", 8000, "low", false)).await;
    assert_eq!(exec(&c, plain.id, 1, "start", json!({})).await, 200);
    let high = submitted(&c, &c.user, &sized_spec("high", 8000, "high", false)).await;
    for _ in 0..5 {
        heartbeat(&c).await;
        placement_pass(&c.state).await;
    }
    assert!(command_for(&c, plain.id, "checkpoint").await.is_none());
    assert_eq!(
        job(&c, high.id).await.state,
        nc_core::job::JobState::Pending
    );
    db.drop().await;
}

// ---------------------------------------------------------------- package environments

fn with_packages(name: &str, requirements: &str) -> serde_json::Value {
    let mut body = job_spec(name);
    body["spec"]["packages"] = json!({ "kind": "python", "manifest": requirements });
    body
}

async fn install_jobs(pool: &sqlx::PgPool) -> Vec<nc_core::JobId> {
    sqlx::query_scalar::<_, uuid::Uuid>(
        "SELECT id FROM jobs WHERE spec ? 'installs' ORDER BY created_at",
    )
    .fetch_all(pool)
    .await
    .unwrap()
    .into_iter()
    .map(nc_core::JobId)
    .collect()
}

async fn place_until(c: &Ctx, pool: &sqlx::PgPool, want: &[&str]) {
    for _ in 0..30 {
        if granted_names(pool, c.device).await == want {
            return;
        }
        heartbeat(c).await;
        placement_pass(&c.state).await;
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let waiting: Vec<(String, Option<String>)> =
        sqlx::query_as("SELECT name, waiting_reason FROM jobs WHERE state IN ('PENDING','LOST')")
            .fetch_all(pool)
            .await
            .unwrap();
    panic!(
        "expected {want:?} granted, got {:?}; waiting: {waiting:?}",
        granted_names(pool, c.device).await
    );
}

/// Packages a job lists are installed once for the group, by a computer whose owner allows
/// package installs; jobs wait for them, get them mounted, and share them (ADR-0029). A failed
/// install fails the jobs waiting for it; the next submission tries again.
#[tokio::test]
async fn packages_are_installed_once_per_group_and_mounted() {
    let Some(db) = TestDb::new("l").await else {
        return;
    };
    let mut c = setup_with_scheduler(db.pool.clone(), false).await;
    let pool = db.pool.clone();
    let user = c.user.clone();

    // Registry access is the group host's decision, and only registry packages are accepted.
    let mut sneaky = job_spec("sneaky");
    sneaky["spec"]["installs"] = json!("python");
    assert_eq!(submit_as(&c, &user, &sneaky).await.status(), 400);
    let other_index = with_packages("bad", "--index-url https://example.com/simple\npandas\n");
    assert_eq!(submit_as(&c, &user, &other_index).await.status(), 400);

    // Before anything is submitted, the dry run says that nobody could install them.
    let ask = |name: &'static str| {
        let (c, user) = (&c, &user);
        async move {
            let v: serde_json::Value = c
                .http
                .post(format!("{}/v1/rooms/{}/jobs/estimate", c.base, c.room))
                .bearer_auth(user)
                .json(&with_packages(name, "tabulate==0.9.0\nidna\n"))
                .send()
                .await
                .unwrap()
                .json()
                .await
                .unwrap();
            assert!(v["decision"]["chosen"].is_string(), "{v}");
            v["packages_wait"].as_str().map(String::from)
        }
    };
    let wait = ask("asked").await.unwrap_or_default();
    assert!(
        wait.starts_with("Waiting for its Python packages (tabulate, idna) to be installed: ")
            && wait.contains("owner does not allow package installs"),
        "{wait}"
    );
    assert!(install_jobs(&pool).await.is_empty());

    let first = submitted(
        &c,
        &user,
        &with_packages("first", "tabulate==0.9.0\nidna\n"),
    )
    .await;
    let installs = install_jobs(&pool).await;
    assert_eq!(installs.len(), 1);
    let install = job(&c, installs[0]).await;
    assert_eq!(install.name, "Install Python packages: tabulate, idna");
    assert_eq!(
        install.spec.installs,
        Some(nc_core::environment::EnvironmentKind::Python)
    );

    // This computer does not allow package installs: both wait and say why.
    placement_pass(&c.state).await;
    let waiting = job(&c, first.id).await;
    let reason = waiting.waiting_reason.clone().unwrap_or_default();
    assert!(
        reason.starts_with("Waiting for its Python packages (tabulate, idna) to be installed"),
        "{reason}"
    );
    assert!(
        reason.contains("owner does not allow package installs"),
        "{reason}"
    );
    assert_eq!(
        waiting.environment.as_ref().map(|e| e.state.as_str()),
        Some("installing")
    );

    // Once its owner allows it, the computer installs them; the job waits for the install.
    c.package_installs = true;
    c.policy_version = 2;
    place_until(&c, &pool, &["Install Python packages: tabulate, idna"]).await;
    let grant = poll(&c)
        .await
        .assignments
        .into_iter()
        .find(|a| a.job_id == install.id)
        .expect("install granted");
    assert_eq!(
        grant.spec.inline_files["requirements.txt"],
        "idna\ntabulate==0.9.0\n"
    );
    placement_pass(&c.state).await;
    let reason = job(&c, first.id).await.waiting_reason.unwrap_or_default();
    assert!(
        reason.starts_with("Installing its Python packages (tabulate, idna) on worker"),
        "{reason}"
    );
    assert_eq!(exec(&c, install.id, 1, "start", json!({})).await, 200);
    assert_eq!(publish(&c, install.id, 1, "env", 0xe1).await, 200);
    assert_eq!(
        exec(
            &c,
            install.id,
            1,
            "complete",
            done(json!({"packages": ["idna", "tabulate"]}), 0)
        )
        .await,
        200
    );

    // Installed: the job runs with the environment mounted where it looks for packages.
    place_until(&c, &pool, &["first"]).await;
    let inputs: Vec<ObjectView> = c
        .http
        .get(format!("{}/v1/jobs/{}/inputs", c.base, first.id))
        .bearer_auth(&c.device_token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(inputs.len(), 1);
    assert_eq!(
        (inputs[0].name.as_str(), inputs[0].mount.as_deref()),
        ("env", Some("env"))
    );
    let env = job(&c, first.id).await.environment.expect("environment");
    assert_eq!(
        (env.state.as_str(), env.holders, env.size_bytes),
        ("ready", 1, Some(1000))
    );
    assert_eq!(exec(&c, first.id, 1, "start", json!({})).await, 200);
    assert_eq!(
        exec(&c, first.id, 1, "complete", done(json!(1), 0)).await,
        200
    );

    // Installed: the dry run has nothing to say about them any more.
    let v: serde_json::Value = c
        .http
        .post(format!("{}/v1/rooms/{}/jobs/estimate", c.base, c.room))
        .bearer_auth(&user)
        .json(&with_packages("asked", "tabulate==0.9.0\nidna\n"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(v["packages_wait"].is_null(), "{v}");

    // The same packages in another order and with comments: no second install.
    let second = submitted(
        &c,
        &user,
        &with_packages("second", "# again\nidna\ntabulate==0.9.0  # tables\n"),
    )
    .await;
    assert_eq!(install_jobs(&pool).await.len(), 1);
    place_until(&c, &pool, &["second"]).await;
    assert_eq!(
        job(&c, second.id).await.environment.map(|e| e.id),
        Some(env.id)
    );
    // A computer that fetched it keeps a copy (here the same one: still one holder).
    let r = c
        .http
        .post(format!("{}/v1/objects/{}/held", c.base, inputs[0].id))
        .bearer_auth(&c.device_token)
        .json(&json!({ "manifest_hash": inputs[0].manifest_hash }))
        .send()
        .await
        .unwrap();
    assert!(r.status().is_success());
    let r = c
        .http
        .post(format!(
            "{}/v1/objects/{}/held",
            c.base,
            uuid::Uuid::now_v7()
        ))
        .bearer_auth(&c.device_token)
        .json(&json!({ "manifest_hash": inputs[0].manifest_hash }))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 404);
    assert_eq!(exec(&c, second.id, 1, "start", json!({})).await, 200);
    assert_eq!(
        exec(&c, second.id, 1, "complete", done(json!(1), 0)).await,
        200
    );

    // A failed (here cancelled) install fails the jobs waiting for it...
    c.package_installs = false;
    c.policy_version = 3;
    heartbeat(&c).await;
    let third = submitted(&c, &user, &with_packages("third", "no-such-package-xyz\n")).await;
    let failing = *install_jobs(&pool).await.last().unwrap();
    let r = c
        .http
        .post(format!("{}/v1/jobs/{}/cancel", c.base, failing))
        .bearer_auth(&user)
        .send()
        .await
        .unwrap();
    assert!(r.status().is_success());
    placement_pass(&c.state).await;
    let failed = job(&c, third.id).await;
    assert_eq!(failed.state, nc_core::job::JobState::Failed);
    let error = failed.error.unwrap_or_default();
    assert!(
        error.starts_with("Its Python packages (no-such-package-xyz) could not be installed"),
        "{error}"
    );
    // ...and the next submission tries again.
    submitted(&c, &user, &with_packages("fourth", "no-such-package-xyz\n")).await;
    assert_eq!(install_jobs(&pool).await.len(), 3);
    db.drop().await;
}

async fn inputs_on(c: &Ctx, id: nc_core::JobId) -> Vec<ObjectView> {
    c.http
        .get(format!("{}/v1/jobs/{id}/inputs", c.base))
        .bearer_auth(&c.device_token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap()
}

/// Run the job installing packages that `c`'s computer was granted, publishing `env` as `tag`.
async fn install_on(c: &Ctx, id: nc_core::JobId, tag: u8) {
    assert_eq!(exec(c, id, 1, "start", json!({})).await, 200);
    assert_eq!(publish(c, id, 1, "env", tag).await, 200);
    assert_eq!(
        exec(
            c,
            id,
            1,
            "complete",
            done(json!({ "packages": ["idna"] }), 0)
        )
        .await,
        200
    );
}

/// Packages installed on an Intel or AMD computer do not run on an ARM one: each processor
/// type in the group gets and uses its own copy (SIMULATED computers: only what they report).
#[tokio::test]
async fn computers_with_different_processors_never_share_packages() {
    let Some(db) = TestDb::new("l").await else {
        return;
    };
    let pool = db.pool.clone();
    let mut pc = setup_with_scheduler(db.pool.clone(), false).await;
    let mut pi = second_computer(&pc, "pi", "aarch64").await;
    for c in [&mut pc, &mut pi] {
        c.package_installs = true;
        c.policy_version = 2;
        heartbeat(c).await;
    }
    let only = |name: &str, on: &Ctx| {
        let mut b = with_packages(name, "idna\n");
        b["spec"]["placement"]["pin_device"] = json!(on.device);
        b
    };

    // Needed on the ARM computer first: installed there, for it.
    let first = submitted(&pc, &pc.user, &only("on-pi", &pi)).await;
    let installs = install_jobs(&pool).await;
    assert_eq!(installs.len(), 1);
    let install = job(&pc, installs[0]).await;
    assert_eq!(install.name, "Install Python packages (ARM): idna");
    assert_eq!(install.spec.placement.arch.as_deref(), Some("aarch64"));
    assert_eq!(install.lease_holder, Some(pi.device));
    install_on(&pi, install.id, 0xa1).await;
    place_until(&pi, &pool, &["on-pi"]).await;
    let on_pi = inputs_on(&pi, first.id).await;
    assert_eq!(on_pi.len(), 1);

    // The same packages on the PC: not that copy. It gets its own.
    let second = submitted(&pc, &pc.user, &only("on-pc", &pc)).await;
    assert_ne!(job(&pc, second.id).await.lease_holder, Some(pc.device));
    let installs = install_jobs(&pool).await;
    assert_eq!(installs.len(), 2);
    let install = job(&pc, installs[1]).await;
    assert_eq!(install.name, "Install Python packages: idna");
    assert_eq!(install.lease_holder, Some(pc.device));
    install_on(&pc, install.id, 0xb2).await;
    place_until(&pc, &pool, &["on-pc"]).await;
    let on_pc = inputs_on(&pc, second.id).await;
    assert_eq!(on_pc.len(), 1);
    assert_ne!(on_pi[0].manifest_hash, on_pc[0].manifest_hash);
    assert_eq!(on_pc[0].holders, [pc.device]);
    // Each job shows the copy it used.
    let env = |v: JobView| v.environment.expect("environment").id;
    assert_ne!(
        env(job(&pc, first.id).await),
        env(job(&pc, second.id).await)
    );

    // Both have it: any computer takes the next job, and nothing is installed again.
    submitted(&pc, &pc.user, &with_packages("anywhere", "idna\n")).await;
    placement_pass(&pc.state).await;
    let placed = [
        granted_names(&pool, pc.device).await,
        granted_names(&pool, pi.device).await,
    ]
    .concat();
    assert!(placed.contains(&"anywhere".to_string()), "{placed:?}");
    assert_eq!(install_jobs(&pool).await.len(), 2);
    db.drop().await;
}

fn step(key: &str, after: &[&str]) -> serde_json::Value {
    let mut b = job_spec(key);
    json!({ "key": key, "spec": b["spec"].take(), "after": after })
}

async fn post_pipeline(c: &Ctx, body: &serde_json::Value) -> reqwest::Response {
    c.http
        .post(format!("{}/v1/rooms/{}/pipelines", c.base, c.room))
        .bearer_auth(&c.user)
        .json(body)
        .send()
        .await
        .unwrap()
}

#[tokio::test]
async fn pipeline_steps_run_in_order_get_earlier_results_and_stop_after_a_failure() {
    let Some(db) = TestDb::new("l").await else {
        return;
    };
    let c = setup(db.pool.clone()).await;
    // A circle is refused before anything is submitted.
    let r = post_pipeline(
        &c,
        &json!({ "name": "circle", "steps": [step("a", &["b"]), step("b", &["a"])] }),
    )
    .await;
    assert_eq!(r.status(), 400);
    assert!(r.text().await.unwrap().contains("circle"));
    let jobs: i64 = sqlx::query_scalar("SELECT count(*) FROM jobs")
        .fetch_one(&db.pool)
        .await
        .unwrap();
    assert_eq!(jobs, 0);

    let request = uuid::Uuid::new_v4();
    let body = json!({ "name": "nightly", "request_id": request, "steps": [
        step("eval", &["train"]), step("prep", &[]), step("train", &["prep"]), step("report", &["prep"]),
    ] });
    let r = post_pipeline(&c, &body).await;
    assert_eq!(r.status(), 200);
    let p: PipelineView = r.json().await.unwrap();
    let keys: Vec<&str> = p.steps.iter().map(|s| s.key.as_str()).collect();
    assert_eq!(
        keys,
        ["prep", "train", "report", "eval"],
        "each after the steps it runs after"
    );
    let id = |k: &str| p.steps.iter().find(|s| s.key == k).unwrap().job.id;
    // The same request submits nothing twice.
    let again: PipelineView = post_pipeline(&c, &body).await.json().await.unwrap();
    assert_eq!(
        again.steps.iter().map(|s| s.job.id).collect::<Vec<_>>(),
        p.steps.iter().map(|s| s.job.id).collect::<Vec<_>>()
    );

    let train = job(&c, id("train")).await;
    assert_eq!(train.lease_holder, None);
    assert_eq!(
        train.waiting_reason.as_deref(),
        Some("Waiting for “prep” to finish")
    );
    assert_eq!(train.spec.env["NC_STEP"], "train");
    assert_eq!(train.spec.env["NC_PIPELINE"], "nightly");
    assert_eq!(
        train.spec.env["NC_AFTER_PREP"],
        format!("/nc/in/after/{}.json", id("prep"))
    );
    assert_eq!(
        train
            .after_steps
            .iter()
            .map(|s| s.name.as_str())
            .collect::<Vec<_>>(),
        ["prep"]
    );
    let prep = job(&c, id("prep")).await;
    assert_eq!(
        prep.next_steps
            .iter()
            .map(|s| s.name.as_str())
            .collect::<Vec<_>>(),
        ["train", "report"]
    );

    // prep runs and succeeds; train is placed and its agent gets prep's result.
    wait_holder(&c, id("prep")).await;
    assert_eq!(exec(&c, id("prep"), 1, "start", json!({})).await, 200);
    assert_eq!(
        exec(&c, id("prep"), 1, "complete", done(json!({ "rows": 3 }), 0)).await,
        200
    );
    wait_holder(&c, id("train")).await;
    let results: serde_json::Value = c
        .http
        .get(format!("{}/v1/jobs/{}/after-results", c.base, id("train")))
        .bearer_auth(&c.device_token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(results, json!({ id("prep").to_string(): { "rows": 3 } }));
    // Only the job's own executor may read them.
    let r = c
        .http
        .get(format!("{}/v1/jobs/{}/after-results", c.base, id("eval")))
        .bearer_auth(&c.device_token)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 404);

    // train is cancelled: eval, which runs after it, fails without running; report runs.
    let r = c
        .http
        .post(format!("{}/v1/jobs/{}/cancel", c.base, id("train")))
        .bearer_auth(&c.user)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    let eval = wait_group(&c, id("eval"), |v| {
        v.state == nc_core::job::JobState::Failed
    })
    .await;
    assert_eq!(eval.state, nc_core::job::JobState::Failed);
    assert_eq!(
        eval.error.as_deref(),
        Some("Did not run: “train”, which it runs after, was cancelled.")
    );
    assert!(eval.executions.is_empty(), "never ran");
    wait_holder(&c, id("report")).await;

    // A job waiting for an object of a job that failed fails too.
    let producer = submit(&c, "producer").await;
    let mut b = job_spec("consumer");
    b["spec"]["objects"] = json!([{ "scope": producer.id, "name": "weights" }]);
    let consumer: JobView = c
        .http
        .post(format!("{}/v1/rooms/{}/jobs", c.base, c.room))
        .bearer_auth(&c.user)
        .json(&b)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    c.http
        .post(format!("{}/v1/jobs/{}/cancel", c.base, producer.id))
        .bearer_auth(&c.user)
        .send()
        .await
        .unwrap();
    let v = wait_group(&c, consumer.id, |v| {
        v.state == nc_core::job::JobState::Failed
    })
    .await;
    assert_eq!(
        v.error.as_deref(),
        Some("Did not run: “producer”, which it runs after, was cancelled.")
    );
    // A job runs only after jobs of its own group.
    let mut b = job_spec("stranger");
    b["spec"]["after"] = json!([uuid::Uuid::new_v4()]);
    let r = c
        .http
        .post(format!("{}/v1/rooms/{}/jobs", c.base, c.room))
        .bearer_auth(&c.user)
        .json(&b)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 400);
    db.drop().await;
}

fn renew_with(points: &[(u64, f64)]) -> serde_json::Value {
    let metrics: Vec<_> = points
        .iter()
        .map(|(step, loss)| json!({ "step": step, "values": { "loss": loss, "bad name": 1.0 }, "at": chrono::Utc::now() }))
        .collect();
    json!({ "progress": null, "log_lines": [], "metrics": metrics })
}

#[tokio::test]
async fn sweeps_record_metrics_and_stop_trials_that_fall_behind() {
    let Some(db) = TestDb::new("l").await else {
        return;
    };
    let c = setup(db.pool.clone()).await;
    let mut body = job_spec("tune");
    body["spec"]["mode"] = json!("DISTRIBUTED");
    body["spec"]["partitions"] = json!(4);
    body["spec"]["plan"] = json!({ "kind": "sweep", "parameters": { "lr": [0.1, 0.2, 0.3, 0.4] },
        "stop_early": { "metric": "loss", "goal": "min", "after_steps": 2, "min_trials": 3 } });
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
    assert_eq!(g.children.len(), 4, "{:?}", g.error);
    let trials: Vec<nc_core::JobId> = g.children.iter().map(|ch| ch.id).collect();
    for t in &trials {
        wait_holder(&c, *t).await;
        assert_eq!(exec(&c, *t, 1, "start", json!({})).await, 200);
    }
    // Three trials learn; the fourth does not.
    for (i, t) in trials.iter().enumerate().take(3) {
        let curve: Vec<(u64, f64)> = (0..4)
            .map(|s| (s, 1.0 / (s as f64 + 1.0) + i as f64 * 0.01))
            .collect();
        assert_eq!(exec(&c, *t, 1, "renew", renew_with(&curve)).await, 200);
    }
    let weak = trials[3];
    assert_eq!(
        exec(&c, weak, 1, "renew", renew_with(&[(0, 1.0), (1, 0.99)])).await,
        200
    );
    // Before its warm-up (step 2) it is not compared.
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert_eq!(job(&c, weak).await.state, nc_core::job::JobState::Running);
    assert_eq!(
        exec(&c, weak, 1, "renew", renew_with(&[(2, 0.98)])).await,
        200
    );
    let v = wait_group(&c, weak, |v| v.state == nc_core::job::JobState::Cancelled).await;
    assert_eq!(v.state, nc_core::job::JobState::Cancelled);
    let why = v.error.unwrap_or_default();
    assert!(
        why.starts_with("Stopped early: best loss 0.98 by step 2 was higher than the median 0.34"),
        "{why}"
    );
    // Its computer is told: further renewals are fenced.
    assert_eq!(
        exec(&c, weak, 1, "renew", renew_with(&[(3, 0.97)])).await,
        409
    );

    // Every trial's curve is there for charts; names that are not plain were dropped.
    let m: JobMetrics = c
        .http
        .get(format!("{}/v1/jobs/{}/metrics", c.base, g.id))
        .bearer_auth(&c.user)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(m.runs.len(), 4);
    assert_eq!(m.runs[0].series.keys().collect::<Vec<_>>(), ["loss"]);
    assert_eq!(m.runs[0].series["loss"].len(), 4);
    assert_eq!(
        m.runs[3].series["loss"],
        vec![(0, 1.0), (1, 0.99), (2, 0.98)]
    );
    assert_eq!(m.runs[3].state, nc_core::job::JobState::Cancelled);

    // The others finish: a trial stopped early is not a failure of the sweep.
    for t in trials.iter().take(3) {
        assert_eq!(
            exec(&c, *t, 1, "complete", done(json!({ "loss": 0.25 }), 0)).await,
            200
        );
    }
    let g = wait_group(&c, g.id, |v| v.state.is_terminal()).await;
    assert_eq!(g.state, nc_core::job::JobState::Succeeded, "{:?}", g.error);
    db.drop().await;
}

#[tokio::test]
async fn a_computer_says_what_it_does_before_the_program_starts() {
    let Some(db) = TestDb::new("l").await else {
        return;
    };
    let c = setup(db.pool.clone()).await;
    let job: JobView = submit_as(&c, &c.user, &job_spec("model"))
        .await
        .json()
        .await
        .unwrap();
    wait_holder(&c, job.id).await;
    let said = |preparing: serde_json::Value| {
        let c = &c;
        async move {
            let r = c
                .http
                .post(format!("{}/v1/executions/{}/1/renew", c.base, job.id))
                .bearer_auth(&c.device_token)
                .json(&json!({ "progress": null, "preparing": preparing }))
                .send()
                .await
                .unwrap();
            assert_eq!(r.status(), 200);
            let v: JobView = c
                .http
                .get(format!("{}/v1/jobs/{}", c.base, job.id))
                .bearer_auth(&c.user)
                .send()
                .await
                .unwrap()
                .json()
                .await
                .unwrap();
            v.waiting_reason
        }
    };
    let copying = "Copying model: 1.2 GB of 3.1 GB (38%)";
    assert_eq!(said(json!(copying)).await.as_deref(), Some(copying));
    assert_eq!(said(json!(null)).await, None, "gone once the program runs");
    db.drop().await;
}

/// A device row for `account`, in the test room unless `in_room` is false.
async fn fake_device(
    c: &Ctx,
    pool: &sqlx::PgPool,
    account: uuid::Uuid,
    in_room: bool,
) -> uuid::Uuid {
    let id = uuid::Uuid::new_v4();
    let fp: Vec<u8> = blake3::hash(id.as_bytes()).as_bytes().to_vec();
    sqlx::query(
        "INSERT INTO devices(id, owner_id, name, spki_fingerprint, public_key, cert_der, os, arch, agent_version, inventory)
         VALUES ($1, $2, 'laptop', $3, '\\x00', '\\x00', 'windows', 'x86_64', '0.0.0', '{}')",
    )
    .bind(id)
    .bind(account)
    .bind(fp)
    .execute(pool)
    .await
    .unwrap();
    if in_room {
        sqlx::query("INSERT INTO room_devices(room_id, device_id, added_by) VALUES ($1, $2, $3)")
            .bind(c.room.0)
            .bind(id)
            .bind(account)
            .execute(pool)
            .await
            .unwrap();
    }
    id
}

async fn may_connect(c: &Ctx, job: nc_core::JobId, device: uuid::Uuid) -> (u16, serde_json::Value) {
    let r = c
        .http
        .get(format!("{}/v1/jobs/{job}/service/peers/{device}", c.base))
        .bearer_auth(&c.device_token)
        .send()
        .await
        .unwrap();
    (r.status().as_u16(), r.json().await.unwrap_or_default())
}

async fn renew_stop(c: &Ctx, job: nc_core::JobId, epoch: u64) -> bool {
    let r: serde_json::Value = c
        .http
        .post(format!("{}/v1/executions/{job}/{epoch}/renew", c.base))
        .bearer_auth(&c.device_token)
        .json(&json!({ "progress": null, "log_lines": [] }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    r["stop"].as_bool().unwrap_or(false)
}

#[tokio::test]
async fn services_admit_only_allowed_devices_and_stop_keeping_their_files() {
    let Some(db) = TestDb::new("l").await else {
        return;
    };
    let c = setup(db.pool.clone()).await;
    let me: uuid::Uuid = sqlx::query_scalar("SELECT owner_id FROM devices WHERE id = $1")
        .bind(c.device.0)
        .fetch_one(&db.pool)
        .await
        .unwrap();
    let member_token = add_member(&c, &db.pool, "member@example.com").await;
    let member: uuid::Uuid =
        sqlx::query_scalar("SELECT id FROM accounts WHERE email = 'member@example.com'")
            .fetch_one(&db.pool)
            .await
            .unwrap();
    let my_laptop = fake_device(&c, &db.pool, me, true).await;
    let their_laptop = fake_device(&c, &db.pool, member, true).await;
    let elsewhere = fake_device(&c, &db.pool, member, false).await;

    // A privileged port is refused.
    let mut body = job_spec("notebook");
    body["spec"]["service"] = json!({ "port": 80 });
    assert_eq!(submit_as(&c, &c.user, &body).await.status(), 400);

    body["spec"]["service"] = json!({ "port": 8888 });
    let nb = submitted(&c, &c.user, &body).await;
    assert_eq!(nb.spec.service.map(|s| s.port), Some(8888));
    // Not running yet: nobody may connect (the device does not hold it).
    assert_eq!(may_connect(&c, nb.id, my_laptop).await.0, 404);
    let v = wait_holder(&c, nb.id).await;
    let epoch = v.epoch.0;
    assert_eq!(exec(&c, nb.id, epoch, "start", json!(null)).await, 200);

    // `share: me`: only the starter's own computers.
    let (status, a) = may_connect(&c, nb.id, my_laptop).await;
    assert_eq!(
        (status, a["allowed"].as_bool(), a["port"].as_u64()),
        (200, Some(true), Some(8888))
    );
    assert_eq!(
        may_connect(&c, nb.id, their_laptop).await.1["allowed"],
        json!(false)
    );
    assert_eq!(
        may_connect(&c, nb.id, elsewhere).await.1["allowed"],
        json!(false)
    );
    assert_eq!(
        may_connect(&c, nb.id, uuid::Uuid::new_v4()).await.1["allowed"],
        json!(false)
    );
    // A computer of the starter's that was removed loses access.
    let removed = fake_device(&c, &db.pool, me, true).await;
    assert_eq!(
        may_connect(&c, nb.id, removed).await.1["allowed"],
        json!(true)
    );
    sqlx::query("UPDATE devices SET revoked_at = now() WHERE id = $1")
        .bind(removed)
        .execute(&db.pool)
        .await
        .unwrap();
    assert_eq!(
        may_connect(&c, nb.id, removed).await.1["allowed"],
        json!(false)
    );

    // Another member cannot stop it; a job that is not a service cannot be stopped.
    let r = c
        .http
        .post(format!("{}/v1/jobs/{}/stop", c.base, nb.id))
        .bearer_auth(&member_token)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 403);
    let plain = submit(&c, "plain").await;
    let r = c
        .http
        .post(format!("{}/v1/jobs/{}/stop", c.base, plain.id))
        .bearer_auth(&c.user)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 400);

    // Stop and keep its files: the holder learns it from its renewal, reports the exit,
    // and the job succeeds with its outputs.
    assert!(!renew_stop(&c, nb.id, epoch).await);
    let stopped: JobView = c
        .http
        .post(format!("{}/v1/jobs/{}/stop", c.base, nb.id))
        .bearer_auth(&c.user)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(stopped.stopping);
    assert_eq!(stopped.state, nc_core::job::JobState::Running);
    assert!(renew_stop(&c, nb.id, epoch).await);
    assert_eq!(
        exec(&c, nb.id, epoch, "complete", done(json!(null), 0)).await,
        200
    );
    let v = job(&c, nb.id).await;
    assert_eq!(v.state, nc_core::job::JobState::Succeeded, "{:?}", v.error);
    assert!(!v.stopping);

    // `share: group`: every member who runs jobs; a stopped service that never started is
    // cancelled.
    let mut body = job_spec("model");
    body["spec"]["service"] = json!({ "port": 8000, "share": "group" });
    let model = submitted(&c, &c.user, &body).await;
    let v = wait_holder(&c, model.id).await;
    assert_eq!(
        exec(&c, model.id, v.epoch.0, "start", json!(null)).await,
        200
    );
    assert_eq!(
        may_connect(&c, model.id, their_laptop).await.1["allowed"],
        json!(true)
    );
    assert_eq!(
        may_connect(&c, model.id, elsewhere).await.1["allowed"],
        json!(false)
    );
    sqlx::query("UPDATE room_members SET role = 'viewer' WHERE account_id = $1")
        .bind(member)
        .execute(&db.pool)
        .await
        .unwrap();
    assert_eq!(
        may_connect(&c, model.id, their_laptop).await.1["allowed"],
        json!(false),
        "viewers do not"
    );

    let mut body = job_spec("queued");
    body["spec"]["service"] = json!({ "port": 8000 });
    body["spec"]["resources"]["cpu_millicores"] = json!(64_000);
    let queued = submitted(&c, &c.user, &body).await;
    let v: JobView = c
        .http
        .post(format!("{}/v1/jobs/{}/stop", c.base, queued.id))
        .bearer_auth(&c.user)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(v.state, nc_core::job::JobState::Cancelled);

    // A holder that does not stop it in time: cancelled by the sweep.
    let _: JobView = c
        .http
        .post(format!("{}/v1/jobs/{}/stop", c.base, model.id))
        .bearer_auth(&c.user)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    sqlx::query("UPDATE jobs SET stop_requested_at = now() - interval '1 hour' WHERE id = $1")
        .bind(model.id.0)
        .execute(&db.pool)
        .await
        .unwrap();
    let v = wait_group(&c, model.id, |v| v.state.is_terminal()).await;
    assert_eq!(v.state, nc_core::job::JobState::Cancelled);
    db.drop().await;
}

#[tokio::test]
async fn the_groups_models_are_listed_kept_for_days_and_removed() {
    use nc_api::control::GroupModels;
    use nc_core::job::JobState;
    let Some(db) = TestDb::new("models").await else {
        return;
    };
    let c = setup(db.pool.clone()).await;
    let member = add_member(&c, &db.pool, "member@example.com").await;
    let models = |token: String| {
        let c = &c;
        async move {
            c.http
                .get(format!("{}/v1/rooms/{}/models", c.base, c.room))
                .bearer_auth(token)
                .send()
                .await
                .unwrap()
                .json::<GroupModels>()
                .await
                .unwrap()
        }
    };
    let remove = |token: String, id: nc_core::JobId| {
        let c = &c;
        async move {
            c.http
                .delete(format!("{}/v1/rooms/{}/models/{id}", c.base, c.room))
                .bearer_auth(token)
                .send()
                .await
                .unwrap()
                .status()
        }
    };

    // As the app submits it: the download, then the server that takes its object.
    let download = submitted(&c, &c.user, &job_spec("Model download: acme/chat")).await;
    let mut body = job_spec("Model: acme/chat");
    body["spec"]["service"] = json!({ "port": 8000, "share": "group" });
    body["spec"]["objects"] = json!([{ "scope": download.id, "name": "model" }]);
    let server = submitted(&c, &c.user, &body).await;
    let mut body = job_spec("Model: acme/private");
    body["spec"]["service"] = json!({ "port": 8000 });
    body["spec"]["resources"]["cpu_millicores"] = json!(64_000);
    let private = submitted(&c, &c.user, &body).await;
    // Not models: an ordinary job with such a name, and another service.
    submitted(&c, &c.user, &job_spec("Model: not a service")).await;

    // The Train page's list: PyTorch jobs, without services and package installs.
    let mut train = job_spec("train");
    train["spec"]["image"] = json!("ncompute/worker-pytorch:2.14.1-cpu");
    submitted(&c, &c.user, &train).await;
    let mut install = train.clone();
    install["spec"]["estimate"]["class"] = json!("install");
    submitted(&c, &c.user, &install).await;
    train["spec"]["service"] = json!({ "port": 8000 });
    submitted(&c, &c.user, &train).await;
    let history = |query: &'static str| {
        let c = &c;
        async move {
            c.http
                .get(format!("{}/v1/rooms/{}/job-history{query}", c.base, c.room))
                .bearer_auth(&c.user)
                .send()
                .await
                .unwrap()
                .json::<Vec<nc_api::control::JobHistoryItem>>()
                .await
                .unwrap()
        }
    };
    assert_eq!(history("").await.len(), 7);
    let found = history("?pytorch=true").await;
    assert_eq!(found.len(), 1);
    assert_eq!(
        found[0].image.as_deref(),
        Some("ncompute/worker-pytorch:2.14.1-cpu")
    );

    let m = models(c.user.clone()).await;
    assert_eq!(
        m.servers
            .iter()
            .map(|s| s.model.as_str())
            .collect::<Vec<_>>(),
        ["acme/private", "acme/chat"]
    );
    let s = &m.servers[1];
    assert!(s.mine && s.can_use && s.can_stop);
    assert_eq!(s.id, server.id);
    assert_eq!(s.download.as_ref().map(|d| d.id), Some(download.id));
    assert!(m.copies.is_empty(), "nothing downloaded yet");
    // A member sees what is shared, and can use it but not stop it.
    let m = models(member.clone()).await;
    assert_eq!(m.servers.len(), 1);
    assert!(!m.servers[0].mine && m.servers[0].can_use && !m.servers[0].can_stop);

    // Downloaded: the group holds a copy, in use by the waiting server.
    sqlx::query(
        "UPDATE jobs SET state='SUCCEEDED', finished_at=now(), result='{\"revision\":\"abc\",\"bytes\":7}' WHERE id=$1",
    )
    .bind(download.id.0)
    .execute(&db.pool)
    .await
    .unwrap();
    let object = uuid::Uuid::new_v4();
    sqlx::query(
        "INSERT INTO objects(id,scope_job,name,manifest_hash,size_bytes,producer_job,producer_epoch)
         VALUES($1,$2,'model',$3,7,$2,1)",
    )
    .bind(object)
    .bind(download.id.0)
    .bind(vec![7u8; 32])
    .execute(&db.pool)
    .await
    .unwrap();
    sqlx::query("INSERT INTO object_replicas(object_id,device_id,manifest_hash) VALUES($1,$2,$3)")
        .bind(object)
        .bind(c.device.0)
        .bind(vec![7u8; 32])
        .execute(&db.pool)
        .await
        .unwrap();
    let m = models(c.user.clone()).await;
    assert_eq!(m.copies.len(), 1);
    let copy = &m.copies[0];
    assert_eq!(
        (
            copy.model.as_str(),
            copy.revision.as_deref(),
            copy.size_bytes
        ),
        ("acme/chat", Some("abc"), 7)
    );
    assert_eq!(copy.computers.len(), 1);
    assert!(copy.in_use && copy.kept_until.is_none() && copy.can_remove);
    assert_eq!(remove(c.user.clone(), download.id).await, 409, "in use");

    // The server failed: shown with its reason, until it is started again.
    for (id, state) in [(server.id, "FAILED"), (private.id, "CANCELLED")] {
        sqlx::query(
            "UPDATE jobs SET state=$2, error='out of memory', finished_at=now(), lease_holder=NULL, lease_expires_at=NULL WHERE id=$1",
        )
        .bind(id.0)
        .bind(state)
        .execute(&db.pool)
        .await
        .unwrap();
    }
    let m = models(c.user.clone()).await;
    assert_eq!(m.servers.len(), 1);
    assert_eq!(m.servers[0].state, JobState::Failed);
    assert_eq!(m.servers[0].error.as_deref(), Some("out of memory"));
    assert!(m.copies[0].kept_until.is_some() && !m.copies[0].in_use);

    // Kept although nothing uses it (these tests keep other objects for no time at all).
    let exists = || async {
        sqlx::query_scalar::<_, bool>("SELECT EXISTS (SELECT 1 FROM objects WHERE id=$1)")
            .bind(object)
            .fetch_one(&db.pool)
            .await
            .unwrap()
    };
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(exists().await);
    assert_eq!(remove(member, download.id).await, 403);
    assert_eq!(remove(c.user.clone(), server.id).await, 404);
    assert_eq!(remove(c.user.clone(), download.id).await, 200);
    assert!(!exists().await);
    assert!(models(c.user.clone()).await.copies.is_empty());

    // Unused for longer than that, a copy goes by itself.
    sqlx::query(
        "INSERT INTO objects(id,scope_job,name,manifest_hash,size_bytes,producer_job,producer_epoch)
         VALUES($1,$2,'model',$3,7,$2,1)",
    )
    .bind(object)
    .bind(download.id.0)
    .bind(vec![7u8; 32])
    .execute(&db.pool)
    .await
    .unwrap();
    sqlx::query("UPDATE jobs SET finished_at = now() - interval '8 days' WHERE id = ANY($1)")
        .bind(vec![download.id.0, server.id.0])
        .execute(&db.pool)
        .await
        .unwrap();
    for _ in 0..100 {
        if !exists().await {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(!exists().await, "released after a week without use");
    db.drop().await;
}

/// What a model was taught cannot be made again without the examples: it is kept until someone
/// removes it, on two computers when the group has them.
#[tokio::test]
async fn taught_models_are_listed_kept_and_copied_to_a_second_computer() {
    use nc_api::control::{DeviceCommand, GroupModels, TaughtModel};
    let Some(db) = TestDb::new("taught").await else {
        return;
    };
    let c = setup(db.pool.clone()).await;
    let member = add_member(&c, &db.pool, "member@example.com").await;
    let taught = |token: String| {
        let c = &c;
        async move {
            c.http
                .get(format!("{}/v1/rooms/{}/models", c.base, c.room))
                .bearer_auth(token)
                .send()
                .await
                .unwrap()
                .json::<GroupModels>()
                .await
                .unwrap()
                .taught
                .expect("this host knows taught models")
        }
    };
    let remove = |token: String, id: nc_core::JobId| {
        let c = &c;
        async move {
            c.http
                .delete(format!("{}/v1/rooms/{}/models/{id}", c.base, c.room))
                .bearer_auth(token)
                .send()
                .await
                .unwrap()
                .status()
        }
    };

    // As the app submits it: the download, then the job that teaches.
    let download = submitted(&c, &c.user, &job_spec("Model download: acme/chat")).await;
    let teach = || async {
        let mut body = job_spec("Teach: shop helper");
        body["spec"]["command"] = json!([
            "/nc/in/main.py",
            "--base",
            "acme/chat",
            "--name",
            "shop helper"
        ]);
        body["spec"]["objects"] = json!([{ "scope": download.id, "name": "model" }]);
        submitted(&c, &c.user, &body).await.id
    };
    let (first, second) = (teach().await, teach().await);
    let list: Vec<TaughtModel> = taught(member.clone()).await;
    assert_eq!(
        list.iter().map(|t| t.job).collect::<Vec<_>>(),
        [second, first],
        "newest first"
    );
    let t = &list[1];
    assert_eq!(
        (t.name.as_str(), t.base.as_str()),
        ("shop helper", "acme/chat")
    );
    assert_eq!(t.download.as_ref().map(|d| d.id), Some(download.id));
    assert!(!t.mine && !t.can_remove && t.size_bytes.is_none() && !t.in_use);

    // Both are done; this computer holds what they learned.
    for (n, job) in [first, second].into_iter().enumerate() {
        let (object, hash) = (uuid::Uuid::new_v4(), vec![n as u8 + 1; 32]);
        sqlx::query(
            "INSERT INTO objects(id,scope_job,name,manifest_hash,size_bytes,producer_job,producer_epoch)
             VALUES($1,$2,'adapter',$3,9,$2,1)",
        )
        .bind(object)
        .bind(job.0)
        .bind(&hash)
        .execute(&db.pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO object_replicas(object_id,device_id,manifest_hash) VALUES($1,$2,$3)",
        )
        .bind(object)
        .bind(c.device.0)
        .bind(&hash)
        .execute(&db.pool)
        .await
        .unwrap();
    }
    // Long ago: nothing is released for its age.
    sqlx::query(
        "UPDATE jobs SET state='SUCCEEDED', finished_at=now() - interval '90 days', result='{\"examples\":40}',
                lease_holder=NULL, lease_expires_at=NULL WHERE id = ANY($1)",
    )
    .bind(vec![first.0, second.0])
    .execute(&db.pool)
    .await
    .unwrap();

    // Another computer joins the group: it is asked to keep a copy of each, once.
    let other = second_computer(&c, "other", "x86_64").await;
    let asked = || async {
        sqlx::query_as::<_, (uuid::Uuid, serde_json::Value)>(
            "SELECT device_id, command FROM device_commands WHERE command->>'type' = 'replicate_object'",
        )
        .fetch_all(&db.pool)
        .await
        .unwrap()
    };
    wait_for(&c, async || {
        heartbeat(&other).await;
        asked().await.len() >= 2
    })
    .await;
    for _ in 0..5 {
        heartbeat(&other).await;
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let commands = asked().await;
    assert_eq!(commands.len(), 2, "not asked again");
    for (device, command) in commands {
        assert_eq!(device, other.device.0);
        let DeviceCommand::ReplicateObject { holders, .. } =
            serde_json::from_value(command).unwrap()
        else {
            panic!("another command");
        };
        assert_eq!(holders, [c.device]);
    }

    let list = taught(c.user.clone()).await;
    assert_eq!(list.len(), 2, "kept after three months");
    assert!(list[0].mine && list[0].can_remove && !list[0].in_use);
    assert_eq!((list[0].size_bytes, list[0].computers.len()), (Some(9), 1));
    assert_eq!(list[0].result.as_ref().unwrap()["examples"], 40);

    // In use by a server; then removed, without the other one of the same name.
    let mut body = job_spec("Model: shop helper");
    body["spec"]["service"] = json!({ "port": 8000, "share": "group" });
    body["spec"]["objects"] =
        json!([{ "scope": download.id, "name": "model" }, { "scope": first, "name": "adapter" }]);
    let server = submitted(&c, &c.user, &body).await;
    assert!(taught(c.user.clone()).await[1].in_use);
    assert_eq!(remove(c.user.clone(), first).await, 409, "in use");
    sqlx::query("UPDATE jobs SET state='CANCELLED', finished_at=now() WHERE id=$1")
        .bind(server.id.0)
        .execute(&db.pool)
        .await
        .unwrap();
    assert_eq!(remove(member, first).await, 403);
    assert_eq!(remove(c.user.clone(), first).await, 200);
    let list = taught(c.user.clone()).await;
    assert_eq!(list.iter().map(|t| t.job).collect::<Vec<_>>(), [second]);
    db.drop().await;
}

/// A job goes only to a computer that has its job environment: one that does not would have to
/// turn it down.
#[tokio::test]
async fn a_job_waits_for_a_computer_with_its_environment() {
    let Some(db) = TestDb::new("environment").await else {
        return;
    };
    let c = setup(db.pool.clone()).await;
    let without = || {
        heartbeat_custom(&c, vec![], |s| {
            s.cached_images.retain(|i| !i.contains("python"));
        })
    };
    without().await;
    let j = submitted(&c, &c.user, &job_spec("needs Python")).await;
    let mut v = job(&c, j.id).await;
    for _ in 0..100 {
        if v.waiting_reason.is_some() {
            break;
        }
        without().await;
        tokio::time::sleep(Duration::from_millis(100)).await;
        v = job(&c, j.id).await;
    }
    let why = v.waiting_reason.unwrap_or_default();
    assert!(
        why.contains("job environment ncompute/worker-python:3.12-cpu is not ready"),
        "{why}"
    );
    assert_eq!(v.state, JobState::Pending);
    let v = wait_group(&c, j.id, |v| v.state == JobState::Scheduled).await;
    assert_eq!(v.state, JobState::Scheduled, "{:?}", v.waiting_reason);
}

/// Passwords and tokens in a job's environment are its starter's: other members see the names
/// only, and cannot get the values by running or scheduling that job themselves.
#[tokio::test]
async fn a_jobs_secrets_are_shown_to_its_starter_only() {
    let Some(db) = TestDb::new("secrets").await else {
        return;
    };
    let c = setup(db.pool.clone()).await;
    let member = add_member(&c, &db.pool, "member@example.com").await;
    let view = async |token: &str, id: nc_core::JobId| -> JobView {
        let r = c
            .http
            .get(format!("{}/v1/jobs/{id}", c.base))
            .bearer_auth(token)
            .send()
            .await
            .unwrap();
        r.json().await.unwrap()
    };

    let mut body = job_spec("with secrets");
    body["spec"]["env"] = json!({
        "HF_TOKEN": "t0p", "db-password": "t0p", "STORE": "postgres://me:t0p@db/x",
        "LEARNING_RATE": "0.1", "TOKENIZERS_PARALLELISM": "false", "SITE": "https://example.com/a@b:c",
    });
    let j = submitted(&c, &c.user, &body).await;
    assert_eq!(j.spec.env["HF_TOKEN"], "t0p");
    assert_eq!(view(&c.user, j.id).await.spec.env["HF_TOKEN"], "t0p");
    let seen = view(&member, j.id).await.spec.env;
    for name in ["HF_TOKEN", "db-password", "STORE"] {
        assert_eq!(seen[name], "(hidden)", "{name}");
    }
    for name in ["LEARNING_RATE", "TOKENIZERS_PARALLELISM", "SITE"] {
        assert_eq!(seen[name], j.spec.env[name], "{name}");
    }
    let listed = c
        .http
        .get(format!("{}/v1/rooms/{}/jobs", c.base, c.room))
        .bearer_auth(&member)
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(listed.contains("(hidden)") && !listed.contains("t0p"));

    // Running the copy a member sees is refused with the reason, not started without it.
    let mut again = job_spec("again");
    again["spec"]["env"] = json!(seen);
    let r = submit_as(&c, &member, &again).await;
    assert_eq!(r.status(), 400);
    assert!(r.text().await.unwrap().contains("is hidden from you"));
    // Nor can a schedule of the member's repeat it with the values in it.
    let schedule = json!({
        "id": uuid::Uuid::now_v7(), "name": "nightly", "templates": [j.id],
        "next_at": chrono::Utc::now() + chrono::Duration::hours(1),
    });
    let mut wanted = Vec::new();
    for (token, status) in [(&member, 403), (&c.user, 200)] {
        let r = c
            .http
            .post(format!("{}/v1/rooms/{}/automations", c.base, c.room))
            .bearer_auth(token)
            .json(&schedule)
            .send()
            .await
            .unwrap();
        wanted.push((r.status().as_u16(), status));
    }
    assert!(wanted.iter().all(|(got, want)| got == want), "{wanted:?}");

    // A notebook's address carries its token: shared with the group, the members who may open
    // it see that one, and no other secret.
    let mut nb = job_spec("notebook");
    nb["spec"]["env"] = json!({ "NC_NOTEBOOK_TOKEN": "n0te", "HF_TOKEN": "t0p" });
    nb["spec"]["service"] = json!({ "port": 8888 });
    let mine = submitted(&c, &c.user, &nb).await;
    nb["spec"]["service"] = json!({ "port": 8888, "share": "group" });
    let shared = submitted(&c, &c.user, &nb).await;
    let token = |v: JobView| v.spec.env["NC_NOTEBOOK_TOKEN"].clone();
    assert_eq!(token(view(&member, mine.id).await), "(hidden)");
    let seen = view(&member, shared.id).await;
    assert_eq!(seen.spec.env["HF_TOKEN"], "(hidden)");
    assert_eq!(token(seen), "n0te");
    sqlx::query("UPDATE room_members SET role = 'viewer' WHERE room_id = $1 AND account_id = (SELECT id FROM accounts WHERE email = 'member@example.com')")
        .bind(c.room.0)
        .execute(&db.pool)
        .await
        .unwrap();
    assert_eq!(token(view(&member, shared.id).await), "(hidden)", "viewers");
    db.drop().await;
}

/// A viewer looks: keeping a copy of an object on somebody's computer takes a member.
#[tokio::test]
async fn viewers_cannot_put_objects_on_computers() {
    let Some(db) = TestDb::new("pin").await else {
        return;
    };
    let c = setup(db.pool.clone()).await;
    let member = add_member(&c, &db.pool, "member@example.com").await;
    let j = submit(&c, "makes data").await;
    let v = wait_holder(&c, j.id).await;
    assert_eq!(exec(&c, j.id, v.epoch.0, "start", json!(null)).await, 200);
    let object = json!({ "name": "data", "manifest_hash": "ab".repeat(32), "size_bytes": 10 });
    let r = exec(&c, j.id, v.epoch.0, "objects", object).await;
    assert!(r.is_success(), "{r}");
    let pin = async || {
        c.http
            .post(format!("{}/v1/jobs/{}/objects/data/pin", c.base, j.id))
            .bearer_auth(&member)
            .json(&json!({ "device_id": c.device }))
            .send()
            .await
            .unwrap()
            .status()
            .as_u16()
    };
    assert_eq!(pin().await, 200);
    sqlx::query("UPDATE room_members SET role = 'viewer' WHERE room_id = $1 AND account_id = (SELECT id FROM accounts WHERE email = 'member@example.com')")
        .bind(c.room.0)
        .execute(&db.pool)
        .await
        .unwrap();
    assert_eq!(pin().await, 403);
    db.drop().await;
}

/// Several computers on one training (ADR-0037): helpers wait for it, run on other computers, are
/// the only ones let in, and leave with it.
#[tokio::test]
async fn helpers_join_a_training_and_leave_with_it() {
    use nc_core::job::JobState;
    let Some(db) = TestDb::new("l").await else {
        return;
    };
    let c = setup(db.pool.clone()).await;
    let other = second_computer(&c, "other", "x86_64").await;
    let me: uuid::Uuid = sqlx::query_scalar("SELECT owner_id FROM devices WHERE id = $1")
        .bind(c.device.0)
        .fetch_one(&db.pool)
        .await
        .unwrap();
    let mine = fake_device(&c, &db.pool, me, true).await;
    let member = add_member(&c, &db.pool, "member@example.com").await;

    let mut body = job_spec("Teach: shop");
    body["spec"]["team"] = json!({ "port": 8790 });
    body["spec"]["placement"]["pin_device"] = json!(c.device);
    let training = submitted(&c, &c.user, &body).await;
    let help = |of: nc_core::JobId, name: &str| {
        let mut body = job_spec(name);
        body["spec"]["team"] = json!({ "port": 8790, "helps": of });
        body
    };

    // Only a training of one's own can be helped, not another job, and not a helper.
    let plain = submit(&c, "plain").await;
    for (token, of) in [
        (&c.user, plain.id),
        (&c.user, nc_core::JobId(uuid::Uuid::new_v4())),
        (&member, training.id),
    ] {
        assert_eq!(submit_as(&c, token, &help(of, "x")).await.status(), 400);
    }
    let helper = submitted(&c, &c.user, &help(training.id, "Help: shop")).await;
    let r = submit_as(&c, &c.user, &help(helper.id, "x")).await;
    assert_eq!(r.status(), 400);

    // It waits for the training, and is never placed where that runs.
    let v = wait_holder(&c, training.id).await;
    let reason = async |id| job(&c, id).await.waiting_reason.unwrap_or_default();
    wait_for(&c, async || {
        reason(helper.id).await == "Waiting for “Teach: shop” to start"
    })
    .await;
    // Before the training starts: from then on the helper may get the other computer at any moment.
    heartbeat_custom(&other, vec![], |s| s.teams = false).await;
    assert_eq!(
        exec(&c, training.id, v.epoch.0, "start", json!(null)).await,
        200
    );
    wait_for(&c, async || {
        let r = reason(helper.id).await;
        r.contains("works on this training already") || r.contains("newer version of the app")
    })
    .await;
    assert_eq!(job(&c, helper.id).await.state, JobState::Pending);
    heartbeat(&other).await;
    let h = wait_holder(&other, helper.id).await;

    // Only the computer that runs a helper is let in, and only to the training.
    let may = async |job, device: uuid::Uuid| {
        let (status, a) = may_connect(&c, job, device).await;
        (status, a["allowed"] == json!(true), a["port"].as_u64())
    };
    assert_eq!(
        may(training.id, other.device.0).await,
        (200, false, None),
        "it has not started"
    );
    assert_eq!(
        exec(&other, helper.id, h.epoch.0, "start", json!(null)).await,
        200
    );
    assert_eq!(
        may(training.id, other.device.0).await,
        (200, true, Some(8790))
    );
    assert_eq!(may(training.id, mine).await, (200, false, None));
    let team = async |at: &Ctx, id: nc_core::JobId| {
        at.http
            .get(format!("{}/v1/jobs/{id}/team", at.base))
            .bearer_auth(&at.device_token)
            .send()
            .await
            .unwrap()
    };
    let view: nc_api::control::TeamView = team(&other, helper.id).await.json().await.unwrap();
    assert_eq!((view.helps, view.holder), (training.id, Some(c.device)));
    assert!(!team(&c, helper.id).await.status().is_success());
    assert_eq!(team(&c, training.id).await.status(), 400);

    // The training waits for a computer itself: its helpers give theirs back, as if they had
    // never started.
    sqlx::query(
        "UPDATE jobs SET state = 'PENDING', lease_holder = NULL, lease_expires_at = NULL,
                spec = jsonb_set(spec, '{placement,pin_device}', to_jsonb($2::text)) WHERE id = $1",
    )
    .bind(training.id.0)
    .bind(uuid::Uuid::new_v4().to_string())
    .execute(&db.pool)
    .await
    .unwrap();
    let end_before = async |seconds: f64| {
        sqlx::query("UPDATE job_executions SET state = 'FENCED', ended_at = now() - make_interval(secs => $2) WHERE job_id = $1")
            .bind(training.id.0)
            .bind(seconds)
            .execute(&db.pool)
            .await
            .unwrap();
    };
    end_before(2.0).await;
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert_eq!(
        job(&c, helper.id).await.state,
        JobState::Running,
        "it may be back in a moment"
    );
    end_before(60.0).await;
    wait_for(&c, async || {
        job(&c, helper.id).await.state == JobState::Pending
    })
    .await;
    let v = job(&c, helper.id).await;
    assert_eq!((v.attempts, v.lease_holder), (0, None));
    assert!(!may(training.id, other.device.0).await.1);
    assert_eq!(
        exec(&other, helper.id, h.epoch.0, "complete", done(json!(1), 0)).await,
        409
    );

    // Whoever stops the training stops its helpers.
    let r = c
        .http
        .post(format!("{}/v1/jobs/{}/cancel", c.base, training.id))
        .bearer_auth(&c.user)
        .send()
        .await
        .unwrap();
    assert!(r.status().is_success());
    wait_for(&c, async || {
        job(&c, helper.id).await.state == JobState::Cancelled
    })
    .await;
    assert_eq!(
        job(&c, helper.id).await.error.as_deref(),
        Some("“Teach: shop” was cancelled.")
    );
    let late = submit_as(&c, &c.user, &help(training.id, "late")).await;
    assert_eq!(late.status(), 400);
}
