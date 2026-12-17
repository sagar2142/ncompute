//! Shared fixtures for control-plane integration tests: a throwaway PostgreSQL database
//! per test (from `NC_TEST_DATABASE_URL`), and device registration with a real identity.

#![allow(dead_code)]

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;
use nc_api::control::*;
use nc_control_plane::MIGRATOR;
use nc_core::resources::Layers;
use sqlx::postgres::PgPoolOptions;

pub struct TestDb {
    admin_url: String,
    name: String,
    pub pool: sqlx::PgPool,
}

impl TestDb {
    /// `None` (test skipped, with a notice) when `NC_TEST_DATABASE_URL` is not set.
    pub async fn new(prefix: &'static str) -> Option<Self> {
        let Ok(admin_url) = std::env::var("NC_TEST_DATABASE_URL") else {
            eprintln!("NC_TEST_DATABASE_URL not set; skipping database tests");
            return None;
        };
        let admin = PgPoolOptions::new()
            .max_connections(1)
            .connect(&admin_url)
            .await
            .unwrap();
        let name = format!("nc_{prefix}_{}", uuid::Uuid::new_v4().simple());
        sqlx::query(sqlx::AssertSqlSafe(format!("CREATE DATABASE {name}")))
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

    pub async fn drop(self) {
        self.pool.close().await;
        let admin = PgPoolOptions::new()
            .max_connections(1)
            .connect(&self.admin_url)
            .await
            .unwrap();
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "DROP DATABASE {} WITH (FORCE)",
            self.name
        )))
        .execute(&admin)
        .await
        .unwrap();
    }
}

pub fn layers(n: u64) -> Layers {
    Layers {
        physical: n,
        available: n,
        contributed: n,
        reserved: 0,
        utilized: 0,
    }
}

pub fn inventory() -> nc_core::hardware::HardwareInventory {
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
}

/// A registered, authenticated device.
pub struct Device {
    pub id: nc_core::DeviceId,
    pub token: String,
    _dir: tempfile::TempDir,
}

/// Register a device for the signed-in user and obtain a device token (challenge–response
/// with a real ECDSA identity).
pub async fn register_device(http: &reqwest::Client, base: &str, user: &str, name: &str) -> Device {
    let dir = tempfile::tempdir().unwrap();
    let ident = nc_identity::DeviceIdentity::load_or_create(dir.path(), name).unwrap();
    let reg: RegisterDeviceResponse = http
        .post(format!("{base}/v1/devices"))
        .bearer_auth(user)
        .json(&RegisterDeviceRequest {
            name: name.into(),
            cert_der_b64: B64.encode(ident.cert_der()),
            agent_version: "t".into(),
            inventory: inventory(),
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
    Device {
        id: reg.device_id,
        token: tok.token,
        _dir: dir,
    }
}

/// The job environments a computer of the tests has: those of the app.
pub fn standard_images() -> Vec<String> {
    [
        "ncompute/worker-python:3.12-cpu",
        "ncompute/worker-pytorch:2.14.1-cpu",
        nc_core::job::NODE_IMAGE,
        nc_core::job::PYTORCH_CUDA_IMAGE,
    ]
    .map(Into::into)
    .into()
}
