//! Control-plane integration tests against a real PostgreSQL.
//!
//! Requires `NC_TEST_DATABASE_URL` pointing at a database the test user can connect to
//! with CREATEDB rights. Each test creates (and drops) its own database. When the variable
//! is unset the tests print a notice and return. CI always sets it.

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;
use nc_api::control::*;
mod common;

use common::{TestDb, inventory};
use nc_control_plane::{AppState, Config, router};
use serde_json::json;

async fn serve(pool: sqlx::PgPool) -> String {
    let state = AppState::new(pool, Config::default());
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

#[tokio::test]
async fn account_profile_requires_a_valid_server_session() {
    let Some(db) = TestDb::new("account").await else {
        return;
    };
    let base = serve(db.pool.clone()).await;
    let http = reqwest::Client::new();
    let profile = format!("{base}/v1/me");
    let no_token = http.get(&profile).send().await.unwrap();
    assert_eq!(no_token.status(), 401);
    let forged = http
        .get(&profile)
        .bearer_auth("unissued-session")
        .send()
        .await
        .unwrap();
    assert_eq!(forged.status(), 401);

    let user = account(&http, &base, "ncompute-user@example.com").await;
    let verified: nc_api::local::ConnectedAccount = http
        .get(&profile)
        .bearer_auth(&user.token)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(verified.email, user.email);
    let revoked = http
        .post(format!("{base}/v1/auth/logout"))
        .bearer_auth(&user.token)
        .send()
        .await
        .unwrap();
    assert_eq!(revoked.status(), 204);
    let expired = http
        .get(&profile)
        .bearer_auth(&user.token)
        .send()
        .await
        .unwrap();
    assert_eq!(expired.status(), 401);
    db.drop().await;
}

#[tokio::test]
async fn device_lifecycle_rooms_and_audit() {
    let Some(db) = TestDb::new("t").await else {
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

    // Challengeâ€“response device auth.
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

    // An uncompleted challenge does not occupy storage indefinitely or grow without bound.
    for expected in [200, 200, 200, 200, 200, 200, 200, 200, 429] {
        let response = http
            .post(format!("{base}/v1/devices/auth/challenge"))
            .json(&DeviceChallengeRequest {
                device_id: reg.device_id,
            })
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), expected);
    }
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
        dropped_checkpoints: vec![],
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

/// ADR-0019: sign-out ends exactly that session, a password change ends the others, a
/// device account can be claimed once, weak passwords are refused, and wrong passwords
/// lock the account for the rest of the window.
#[tokio::test]
async fn accounts_sign_out_password_claim_and_limits() {
    let Some(db) = TestDb::new("acct").await else {
        return;
    };
    let base = serve(db.pool.clone()).await;
    let http = reqwest::Client::new();
    let login = |email: &'static str, password: &'static str| {
        let http = http.clone();
        let base = base.clone();
        async move {
            http.post(format!("{base}/v1/auth/login"))
                .json(&json!({ "email": email, "password": password }))
                .send()
                .await
                .unwrap()
        }
    };
    let me = |token: String| {
        let http = http.clone();
        let base = base.clone();
        async move {
            http.get(format!("{base}/v1/me"))
                .bearer_auth(token)
                .send()
                .await
                .unwrap()
                .status()
        }
    };

    // Weak or email-based passwords are refused at sign-up.
    for pw in ["short", "password123", "carol.smith-2026"] {
        let r = http
            .post(format!("{base}/v1/accounts"))
            .json(&json!({ "email": "carol.smith@example.com", "password": pw, "display_name": "Carol" }))
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 400, "{pw}");
    }
    let carol = account(&http, &base, "carol.smith@example.com").await;
    let second: SessionResponse = login("carol.smith@example.com", "correct-horse-battery")
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(me(carol.token.clone()).await, 200);

    // Sign-out ends only that session.
    let r = http
        .post(format!("{base}/v1/auth/logout"))
        .bearer_auth(&carol.token)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 204);
    assert_eq!(me(carol.token.clone()).await, 401);
    assert_eq!(me(second.token.clone()).await, 200);

    // A password change needs the current password and ends every other session.
    let third: SessionResponse = login("carol.smith@example.com", "correct-horse-battery")
        .await
        .json()
        .await
        .unwrap();
    let r = http
        .post(format!("{base}/v1/me/password"))
        .bearer_auth(&second.token)
        .json(
            &json!({ "current_password": "not-the-password", "new_password": "violet-harbour-71" }),
        )
        .send()
        .await
        .unwrap();
    // 403: the session itself is fine (401 would tell clients to sign in again).
    assert_eq!(r.status(), 403);
    assert_eq!(me(second.token.clone()).await, 200);
    let r = http
        .post(format!("{base}/v1/me/password"))
        .bearer_auth(&second.token)
        .json(&json!({ "current_password": "correct-horse-battery", "new_password": "violet-harbour-71" }))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 204);
    assert_eq!(me(second.token.clone()).await, 200);
    assert_eq!(me(third.token.clone()).await, 401);
    assert_eq!(
        login("carol.smith@example.com", "correct-horse-battery")
            .await
            .status(),
        401
    );
    assert_eq!(
        login("carol.smith@example.com", "violet-harbour-71")
            .await
            .status(),
        200
    );

    // Wrong passwords lock the account (5 per window); even the right one is refused then.
    let dave = account(&http, &base, "dave@example.com").await;
    for _ in 0..nc_control_plane::limits::MAX_FAILS_PER_ACCOUNT {
        assert_eq!(
            login("dave@example.com", "guess-guess-guess")
                .await
                .status(),
            401
        );
    }
    let r = login("dave@example.com", "correct-horse-battery").await;
    assert_eq!(r.status(), 429);
    let e: serde_json::Value = r.json().await.unwrap();
    assert_eq!(e["code"], json!("RATE_LIMITED"), "{e}");
    // The existing session is unaffected.
    assert_eq!(me(dave.token.clone()).await, 200);

    // A device account (made by a join code in an earlier version) is claimed once.
    let hash = nc_control_plane::auth::hash_password("random-device-password-1").unwrap();
    sqlx::query("INSERT INTO accounts(id, email, display_name, password_hash) VALUES($1,$2,$3,$4)")
        .bind(uuid::Uuid::new_v4())
        .bind("friend.1a2b3c4d@devices.ncompute.invalid")
        .bind("Friend")
        .bind(hash)
        .execute(&db.pool)
        .await
        .unwrap();
    let dev: SessionResponse = login(
        "friend.1a2b3c4d@devices.ncompute.invalid",
        "random-device-password-1",
    )
    .await
    .json()
    .await
    .unwrap();
    let claim = |token: String, email: &'static str| {
        let http = http.clone();
        let base = base.clone();
        async move {
            http.post(format!("{base}/v1/me/claim"))
                .bearer_auth(token)
                .json(&json!({ "email": email, "display_name": "Shreya", "password": "amber-lantern-58" }))
                .send()
                .await
                .unwrap()
                .status()
        }
    };
    assert_eq!(claim(dev.token.clone(), "dave@example.com").await, 409); // taken
    assert_eq!(claim(dev.token.clone(), "shreya@example.com").await, 200);
    assert_eq!(claim(dev.token.clone(), "other@example.com").await, 409); // only once
    assert_eq!(
        login("shreya@example.com", "amber-lantern-58")
            .await
            .status(),
        200
    );
    // Join codes create device accounts (ADR-0023): the host accepts them.
    let r = http
        .post(format!("{base}/v1/accounts"))
        .json(&json!({ "email": "x.00000000@devices.ncompute.invalid", "password": "Zq8v-device-random-secret", "display_name": "x" }))
        .send()
        .await
        .unwrap();
    assert!(r.status().is_success(), "{}", r.status());
    // Such a computer gets into its own account with its key when its password is gone.
    let own: SessionResponse = r.json().await.unwrap();
    let session = |bearer: String| {
        let http = http.clone();
        let base = base.clone();
        async move {
            http.post(format!("{base}/v1/devices/auth/session"))
                .bearer_auth(bearer)
                .send()
                .await
                .unwrap()
        }
    };
    let pc = common::register_device(&http, &base, &own.token, "old-laptop").await;
    let again: SessionResponse = session(pc.token).await.json().await.unwrap();
    assert_eq!(again.account_id, own.account_id);
    assert_eq!(me(again.token).await, 200);
    // Not into a person's account, and not with anything but a device token.
    let daves = common::register_device(&http, &base, &dave.token, "daves-laptop").await;
    assert_eq!(session(daves.token).await.status(), 403);
    assert_eq!(session(dave.token.clone()).await.status(), 401);

    db.drop().await;
}

/// Group owners remove members (and their computers leave with them); members may leave;
/// nobody removes the owner; a member cannot remove others.
#[tokio::test]
async fn members_are_removed_by_managers_and_can_leave() {
    let Some(db) = TestDb::new("mem").await else {
        return;
    };
    let base = serve(db.pool.clone()).await;
    let http = reqwest::Client::new();
    let owner = account(&http, &base, "owner@example.com").await;
    let bob = account(&http, &base, "bob@example.com").await;
    let eve = account(&http, &base, "eve@example.com").await;
    let room: RoomView = http
        .post(format!("{base}/v1/rooms"))
        .bearer_auth(&owner.token)
        .json(&json!({ "name": "lab" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    for who in [&bob, &eve] {
        let inv: InviteResponse = http
            .post(format!("{base}/v1/rooms/{}/invites", room.id))
            .bearer_auth(&owner.token)
            .json(&json!({}))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let r = http
            .post(format!("{base}/v1/rooms/join"))
            .bearer_auth(&who.token)
            .json(&JoinRoomRequest { code: inv.code })
            .send()
            .await
            .unwrap();
        assert!(r.status().is_success());
    }
    let remove = |token: String, account: nc_core::AccountId| {
        let http = http.clone();
        let base = base.clone();
        let room = room.id;
        async move {
            http.delete(format!("{base}/v1/rooms/{room}/members/{account}"))
                .bearer_auth(token)
                .send()
                .await
                .unwrap()
                .status()
        }
    };
    let get = |token: String| {
        let http = http.clone();
        let base = base.clone();
        let room = room.id;
        async move {
            http.get(format!("{base}/v1/rooms/{room}"))
                .bearer_auth(token)
                .send()
                .await
                .unwrap()
                .status()
        }
    };
    // A member cannot remove another member or the owner.
    assert_eq!(remove(bob.token.clone(), eve.account_id).await, 403);
    assert_eq!(remove(bob.token.clone(), owner.account_id).await, 403);
    // The owner cannot be removed, not even by themself.
    assert_eq!(remove(owner.token.clone(), owner.account_id).await, 409);
    // The owner removes Eve; Bob leaves on his own.
    assert_eq!(remove(owner.token.clone(), eve.account_id).await, 204);
    assert_eq!(get(eve.token.clone()).await, 404);
    assert_eq!(remove(bob.token.clone(), bob.account_id).await, 204);
    assert_eq!(get(bob.token.clone()).await, 404);
    let v: RoomView = http
        .get(format!("{base}/v1/rooms/{}", room.id))
        .bearer_auth(&owner.token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(v.members.len(), 1);
    db.drop().await;
}
