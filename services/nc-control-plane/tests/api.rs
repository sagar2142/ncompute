//! Control-plane integration tests against a real PostgreSQL.
//!
//! Requires `NC_TEST_DATABASE_URL` pointing at a database the test user can connect to
//! with CREATEDB rights. Each test creates (and drops) its own database. When the variable
//! is unset the tests print a notice and return. CI always sets it.

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;
use nc_api::control::*;
use nc_control_plane::{AppState, Config, MIGRATOR, router};
use serde_json::json;
use sqlx::postgres::PgPoolOptions;
use std::sync::Arc;

struct TestDb {
    admin_url: String,
    name: String,
    pool: sqlx::PgPool,
}

impl TestDb {
    async fn new() -> Option<Self> {
        let Ok(admin_url) = std::env::var("NC_TEST_DATABASE_URL") else {
            eprintln!("NC_TEST_DATABASE_URL not set; skipping control-plane integration test");
            return None;
        };
        let admin = PgPoolOptions::new()
            .max_connections(1)
            .connect(&admin_url)
            .await
            .expect("admin connect");
        let name = format!("nc_t_{}", uuid::Uuid::new_v4().simple());
        sqlx::query(&format!("CREATE DATABASE {name}"))
            .execute(&admin)
            .await
            .expect("create db");
        admin.close().await;
        let (base, _) = admin_url.rsplit_once('/').expect("db url");
        let pool = PgPoolOptions::new()
            .max_connections(8)
            .connect(&format!("{base}/{name}"))
            .await
            .expect("connect");
        MIGRATOR.run(&pool).await.expect("migrate");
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
            .expect("admin");
        sqlx::query(&format!("DROP DATABASE {} WITH (FORCE)", self.name))
            .execute(&admin)
            .await
            .expect("drop");
    }
}

async fn serve(pool: sqlx::PgPool) -> String {
    let state = Arc::new(AppState {
        pool,
        config: Config::default(),
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, router(state)).await.unwrap() });
    format!("http://{addr}")
}

async fn account(http: &reqwest::Client, base: &str, email: &str) -> SessionResponse {
    let r = http
        .post(format!("{base}/v1/accounts"))
        .json(
            &json!({ "email": email, "password": "correct-horse-battery", "display_name": email }),
        )
        .send()
        .await
        .unwrap();
    assert!(r.status().is_success(), "register {email}: {}", r.status());
    r.json().await.unwrap()
}

/// Minimal synthetic inventory (control-plane tests don't need real hardware).
fn inventory() -> nc_core::hardware::HardwareInventory {
    use nc_core::hardware::*;
    HardwareInventory {
        collected_at: chrono::Utc::now(),
        os: OsInfo {
            family: OsFamily::Linux,
            name: "TestOS".into(),
            version: None,
            kernel: None,
            arch: "x86_64".into(),
            hostname: None,
        },
        cpu: CpuInfo {
            brand: "cpu".into(),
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
}

#[tokio::test]
async fn device_lifecycle_rooms_and_audit() {
    let Some(db) = TestDb::new().await else {
        return;
    };
    let base = serve(db.pool.clone()).await;
    let http = reqwest::Client::new();

    let alice = account(&http, &base, "alice@example.com").await;
    let bob = account(&http, &base, "bob@example.com").await;

    // Duplicate email (case-insensitive) is rejected.
    let r = http
        .post(format!("{base}/v1/accounts"))
        .json(&json!({ "email": "ALICE@example.com", "password": "another-long-pw", "display_name": "x" }))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 409);

    // Wrong password.
    let r = http
        .post(format!("{base}/v1/auth/login"))
        .json(&json!({ "email": "alice@example.com", "password": "nope-nope-nope" }))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 401);

    // Alice registers a device with a real identity.
    let idir = tempfile::tempdir().unwrap();
    let ident = nc_identity::DeviceIdentity::load_or_create(idir.path(), "alice-laptop").unwrap();
    let reg: RegisterDeviceResponse = http
        .post(format!("{base}/v1/devices"))
        .bearer_auth(&alice.token)
        .json(&RegisterDeviceRequest {
            name: "alice-laptop".into(),
            cert_der_b64: B64.encode(ident.cert_der()),
            agent_version: "0.1.0".into(),
            inventory: inventory(),
        })
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(reg.fingerprint, ident.fingerprint().to_hex());
    assert!(!reg.existing);

    // Bob cannot claim Alice's device key.
    let r = http
        .post(format!("{base}/v1/devices"))
        .bearer_auth(&bob.token)
        .json(&RegisterDeviceRequest {
            name: "stolen".into(),
            cert_der_b64: B64.encode(ident.cert_der()),
            agent_version: "0.1.0".into(),
            inventory: inventory(),
        })
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 409);

    // Challenge–response device auth.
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
    let nonce = B64.decode(&ch.nonce_b64).unwrap();
    let sig = ident
        .sign(&nc_identity::challenge_message(
            &reg.device_id.to_string(),
            &nonce,
        ))
        .unwrap();
    let auth_req = DeviceAuthRequest {
        device_id: reg.device_id,
        challenge_id: ch.challenge_id,
        signature_b64: B64.encode(&sig),
    };
    let tok: DeviceTokenResponse = http
        .post(format!("{base}/v1/devices/auth/token"))
        .json(&auth_req)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    // Replay of the same challenge fails.
    let r = http
        .post(format!("{base}/v1/devices/auth/token"))
        .json(&auth_req)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 401);

    // Heartbeat.
    let policy = nc_core::policy::SharingPolicy {
        enabled: true,
        version: 1,
        ..Default::default()
    };
    let hb = DeviceHeartbeat {
        at: chrono::Utc::now(),
        agent_version: "0.1.0".into(),
        health: nc_core::health::HealthState::Healthy,
        health_confidence: nc_core::health::Confidence::Medium,
        capacity: Default::default(),
        policy,
        summary: TelemetrySummary::default(),
        candidates: vec![],
    };
    let r = http
        .post(format!("{base}/v1/devices/{}/heartbeat", reg.device_id))
        .bearer_auth(&tok.token)
        .json(&hb)
        .send()
        .await
        .unwrap();
    assert!(r.status().is_success());
    // A user session token is not a device token.
    let r = http
        .post(format!("{base}/v1/devices/{}/heartbeat", reg.device_id))
        .bearer_auth(&alice.token)
        .json(&hb)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 401);

    // Rooms: Alice creates, invites; Bob joins; Alice shares her device.
    let room: RoomView = http
        .post(format!("{base}/v1/rooms"))
        .bearer_auth(&alice.token)
        .json(&json!({ "name": "lab" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    // Bob cannot see the room before joining.
    let r = http
        .get(format!("{base}/v1/rooms/{}", room.id))
        .bearer_auth(&bob.token)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 404);
    let inv: InviteResponse = http
        .post(format!("{base}/v1/rooms/{}/invites", room.id))
        .bearer_auth(&alice.token)
        .json(&json!({}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let joined: RoomView = http
        .post(format!("{base}/v1/rooms/join"))
        .bearer_auth(&bob.token)
        .json(&JoinRoomRequest {
            code: inv.code.to_lowercase(),
        })
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(joined.my_role, RoomRole::Member);
    // Bob cannot share Alice's device.
    let r = http
        .post(format!("{base}/v1/rooms/{}/devices", room.id))
        .bearer_auth(&bob.token)
        .json(&AttachDeviceRequest {
            device_id: reg.device_id,
        })
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 403);
    let after: RoomView = http
        .post(format!("{base}/v1/rooms/{}/devices", room.id))
        .bearer_auth(&alice.token)
        .json(&AttachDeviceRequest {
            device_id: reg.device_id,
        })
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(after.devices.len(), 1);
    assert!(after.devices[0].online);
    // Bob now sees the device through the room.
    let devs: Vec<DeviceView> = http
        .get(format!("{base}/v1/devices"))
        .bearer_auth(&bob.token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(devs.len(), 1);

    // Revocation kills the device token immediately.
    let r = http
        .post(format!("{base}/v1/devices/{}/revoke", reg.device_id))
        .bearer_auth(&alice.token)
        .send()
        .await
        .unwrap();
    assert!(r.status().is_success());
    let r = http
        .post(format!("{base}/v1/devices/{}/heartbeat", reg.device_id))
        .bearer_auth(&tok.token)
        .json(&hb)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 401);

    // Audit chain intact and append-only.
    let v: serde_json::Value = http
        .get(format!("{base}/v1/audit/verify"))
        .bearer_auth(&alice.token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(v["intact"], json!(true), "{v}");
    let tamper = sqlx::query("UPDATE audit_log SET action = 'x' WHERE seq = 1")
        .execute(&db.pool)
        .await;
    assert!(tamper.is_err(), "audit_log must reject UPDATE");

    db.drop().await;
}
