//! Relay tickets in heartbeat responses (ADR-0014), against a real PostgreSQL.
//! Requires NC_TEST_DATABASE_URL (see tests/api.rs); skipped with a notice otherwise.

mod common;

use common::{TestDb, layers, register_device};
use nc_api::control::*;
use nc_control_plane::{AppState, Config, RelayIssuer, router};
use nc_core::resources::CapacityView;
use serde_json::json;

const SECRET: &[u8] = b"relay-secret-for-tests";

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
        candidates: vec!["198.51.100.7:47620".into()],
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
async fn heartbeat_offers_signed_relay_tickets_per_holder() {
    let Some(db) = TestDb::new("rl").await else {
        return;
    };
    let config = Config {
        relay: Some(RelayIssuer {
            addr: "relay.example.net:3478".into(),
            secret: SECRET.to_vec(),
            ticket_ttl: chrono::Duration::minutes(30),
        }),
        ..Config::default()
    };
    let state = AppState::new(db.pool.clone(), config);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, router(state)).await.unwrap() });
    let http = reqwest::Client::new();
    let s: SessionResponse = http
        .post(format!("{base}/v1/accounts"))
        .json(&json!({ "email": "o@example.com", "password": "correct-horse-battery", "display_name": "o" }))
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
    let a = register_device(&http, &base, &s.token, "a").await;
    let b = register_device(&http, &base, &s.token, "b").await;
    for d in [&a, &b] {
        let r = http
            .post(format!("{base}/v1/rooms/{}/devices", room.id))
            .bearer_auth(&s.token)
            .json(&AttachDeviceRequest { device_id: d.id })
            .send()
            .await
            .unwrap();
        assert!(r.status().is_success());
    }
    heartbeat(&http, &base, &b).await;
    let resp = heartbeat(&http, &base, &a).await;
    assert_eq!(resp.stun, vec!["relay.example.net:3478".to_string()]);
    let peer = resp
        .peers
        .iter()
        .find(|p| p.device_id == b.id)
        .expect("b is a peer of a");
    assert_eq!(peer.candidates, vec!["198.51.100.7:47620".to_string()]);
    let t = peer.relay.as_ref().expect("relay ticket offered");
    assert_eq!(t.addr, "relay.example.net:3478");
    let now = chrono::Utc::now().timestamp() as u64;
    let ticket =
        nc_relay::Ticket::verify(&t.token, SECRET, now).expect("verifies with the relay secret");
    assert_eq!(ticket.holder, a.id, "issued to the requesting device");
    assert!(ticket.a == b.id || ticket.b == b.id);
    // B's ticket for A names the same session (both sides meet there).
    let resp_b = heartbeat(&http, &base, &b).await;
    let tb = resp_b.peers[0].relay.as_ref().unwrap();
    let tb = nc_relay::Ticket::verify(&tb.token, SECRET, now).unwrap();
    assert_eq!(tb.session, ticket.session);
    assert_eq!(tb.holder, b.id);
    // A wrong secret does not verify.
    assert!(nc_relay::Ticket::verify(&t.token, b"another-secret-value", now).is_err());
    db.drop().await;
}
