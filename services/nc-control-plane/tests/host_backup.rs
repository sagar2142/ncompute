//! Backup host (ADR-0027), against a real PostgreSQL.
//! Requires NC_TEST_DATABASE_URL (see tests/api.rs); skipped with a notice otherwise.

mod common;

use common::{TestDb, layers, register_device};
use nc_api::control::*;
use nc_control_plane::{AppState, Config, router};
use nc_core::resources::CapacityView;
use serde_json::json;

const HOST: &str = "host@example.com";

async fn serve(pool: sqlx::PgPool, config: Config) -> String {
    let state = AppState::new(pool, config);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, router(state)).await.unwrap() });
    base
}

async fn account(http: &reqwest::Client, base: &str, email: &str) -> SessionResponse {
    http.post(format!("{base}/v1/accounts"))
        .json(
            &json!({ "email": email, "password": "correct-horse-battery", "display_name": email }),
        )
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap()
}

async fn heartbeat(http: &reqwest::Client, base: &str, d: &common::Device) -> HeartbeatResponse {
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
        policy: nc_core::policy::SharingPolicy::default(),
        summary: TelemetrySummary::default(),
        candidates: vec![],
        dropped_checkpoints: vec![],
    };
    http.post(format!("{base}/v1/devices/{}/heartbeat", d.id))
        .bearer_auth(&d.token)
        .json(&hb)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap()
}

#[tokio::test]
async fn only_the_chosen_backup_host_gets_the_group_and_key() {
    let Some(db) = TestDb::new("hb").await else {
        return;
    };
    let tls = tempfile::tempdir().unwrap();
    let tls_dir = tls.path().join("tls");
    let key =
        nc_identity::DeviceIdentity::load_or_create(&tls_dir, "ncompute-control-plane").unwrap();
    let base = serve(
        db.pool.clone(),
        Config {
            host_owner: Some(HOST.into()),
            host_tls_dir: Some(tls_dir.clone()),
            ..Config::default()
        },
    )
    .await;
    let http = reqwest::Client::new();

    let status: HostStatus = http
        .get(format!("{base}/v1/host/status"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(status.generation, 0);

    let host = account(&http, &base, HOST).await;
    let guest = account(&http, &base, "guest@example.com").await;
    let room: RoomView = http
        .post(format!("{base}/v1/rooms"))
        .bearer_auth(&host.token)
        .json(&json!({ "name": "r" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let inv: InviteResponse = http
        .post(format!("{base}/v1/rooms/{}/invites", room.id))
        .bearer_auth(&host.token)
        .json(&json!({}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let joined: RoomView = http
        .post(format!("{base}/v1/rooms/join"))
        .bearer_auth(&guest.token)
        .json(&JoinRoomRequest { code: inv.code })
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(joined.my_role, RoomRole::Member);
    let host_pc = register_device(&http, &base, &host.token, "host-pc").await;
    let guest_pc = register_device(&http, &base, &guest.token, "guest-pc").await;
    let outsider = account(&http, &base, "outsider@example.com").await;
    let outsider_pc = register_device(&http, &base, &outsider.token, "outsider-pc").await;
    for (user, d) in [(&host, &host_pc), (&guest, &guest_pc)] {
        let r = http
            .post(format!("{base}/v1/rooms/{}/devices", room.id))
            .bearer_auth(&user.token)
            .json(&AttachDeviceRequest { device_id: d.id })
            .send()
            .await
            .unwrap();
        assert!(r.status().is_success());
    }
    assert!(!heartbeat(&http, &base, &guest_pc).await.host_backup);

    // Only the host's own account chooses, and only a computer in a group it owns.
    let set = |token: &str, device: Option<nc_core::DeviceId>| {
        http.put(format!("{base}/v1/host/backup"))
            .bearer_auth(token.to_owned())
            .json(&SetBackupHost { device_id: device })
            .send()
    };
    assert_eq!(
        set(&guest.token, Some(guest_pc.id)).await.unwrap().status(),
        403
    );
    assert_eq!(
        set(&host.token, Some(outsider_pc.id))
            .await
            .unwrap()
            .status(),
        400
    );
    let r = http
        .get(format!("{base}/v1/devices/{}/host-backup", guest_pc.id))
        .bearer_auth(&guest_pc.token)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 404, "not chosen yet");

    let view: HostView = set(&host.token, Some(guest_pc.id))
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let backup = view.backup.expect("backup host chosen");
    assert_eq!(backup.device_id, guest_pc.id);
    assert_eq!(backup.name, "guest-pc");
    assert!(backup.synced_at.is_none());
    assert!(heartbeat(&http, &base, &guest_pc).await.host_backup);
    assert!(!heartbeat(&http, &base, &host_pc).await.host_backup);
    let room_now: RoomView = http
        .get(format!("{base}/v1/rooms/{}", room.id))
        .bearer_auth(&guest.token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        room_now.my_role,
        RoomRole::Admin,
        "the backup host's user can invite"
    );

    // Another device, even the host's own, cannot read the copy.
    for (path_device, token) in [(host_pc.id, &host_pc.token), (guest_pc.id, &host_pc.token)] {
        let r = http
            .get(format!("{base}/v1/devices/{path_device}/host-backup"))
            .bearer_auth(token)
            .send()
            .await
            .unwrap();
        assert!(matches!(r.status().as_u16(), 403 | 404), "{}", r.status());
    }
    let copy: HostBackupArchive = http
        .get(format!("{base}/v1/devices/{}/host-backup", guest_pc.id))
        .bearer_auth(&guest_pc.token)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(copy.generation, 0);
    assert_eq!(copy.tls_cert, key.cert_der());
    assert!(copy.tls_key.contains("PRIVATE KEY"));
    assert!(
        !format!("{copy:?}").contains("PRIVATE KEY"),
        "Debug hides the key"
    );
    let view: HostView = http
        .get(format!("{base}/v1/host"))
        .bearer_auth(&host.token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(view.backup.unwrap().synced_at.is_some());

    // The copy restores into an empty database with the next generation; members keep their
    // accounts and devices there.
    let Some(next) = TestDb::new("hb2").await else {
        return;
    };
    nc_control_plane::group_backup::restore_from(
        &next.pool,
        &serde_json::to_vec(&copy.database).unwrap(),
        Some(copy.generation + 1),
    )
    .await
    .unwrap();
    let base2 = serve(next.pool.clone(), Config::default()).await;
    let status: HostStatus = http
        .get(format!("{base2}/v1/host/status"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(status.generation, 1);
    let devices: i64 = sqlx::query_scalar("SELECT count(*) FROM devices")
        .fetch_one(&next.pool)
        .await
        .unwrap();
    assert_eq!(devices, 3);
    let login = http
        .post(format!("{base2}/v1/auth/login"))
        .json(&json!({ "email": "guest@example.com", "password": "correct-horse-battery" }))
        .send()
        .await
        .unwrap();
    assert!(login.status().is_success());

    // Without a host owner (a shared deployment) there is no backup host at all.
    let shared = serve(db.pool.clone(), Config::default()).await;
    let r = http
        .get(format!("{shared}/v1/host"))
        .bearer_auth(&host.token)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 404);

    // Choosing none clears it.
    let view: HostView = set(&host.token, None).await.unwrap().json().await.unwrap();
    assert!(view.backup.is_none());
    assert!(!heartbeat(&http, &base, &guest_pc).await.host_backup);
    next.drop().await;
    db.drop().await;
}
