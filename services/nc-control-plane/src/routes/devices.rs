use crate::AppState;
use crate::audit::{self, Event};
use crate::auth::{DeviceAuth, UserAuth, issue_token};
use crate::error::{ApiResult, AppError};
use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;
use chrono::{DateTime, Utc};
use nc_api::{codes, control::*};
use nc_core::hardware::HardwareInventory;
use nc_core::{AccountId, DeviceId};
use rand::RngCore;
use sqlx::Row;
use std::sync::Arc;

pub async fn register(
    State(s): State<Arc<AppState>>,
    user: UserAuth,
    Json(req): Json<RegisterDeviceRequest>,
) -> ApiResult<RegisterDeviceResponse> {
    let name = req.name.trim();
    if name.is_empty() || name.len() > 80 {
        return Err(AppError::invalid("device name must be 1–80 characters"));
    }
    let cert = B64
        .decode(&req.cert_der_b64)
        .map_err(|_| AppError::invalid("cert_der_b64 is not base64"))?;
    let (_, fp) = nc_identity::spki_of_cert(&cert)
        .map_err(|e| AppError::invalid(format!("certificate: {e}")))?;
    let pk = nc_identity::public_key_of_cert(&cert)
        .map_err(|e| AppError::invalid(format!("certificate: {e}")))?;

    let mut tx = s.pool.begin().await?;
    if let Some(row) =
        sqlx::query("SELECT id, owner_id, revoked_at FROM devices WHERE spki_fingerprint = $1")
            .bind(&fp.0[..])
            .fetch_optional(&mut *tx)
            .await?
    {
        let owner: uuid::Uuid = row.get(1);
        if owner != user.account_id.0 {
            return Err(AppError::conflict(
                "this device key is registered to another account",
            ));
        }
        if row.get::<Option<DateTime<Utc>>, _>(2).is_some() {
            return Err(AppError::forbidden(
                "this device key was revoked; generate a new identity",
            ));
        }
        let id = DeviceId(row.get(0));
        sqlx::query(
            "UPDATE devices SET name = $2, agent_version = $3, inventory = $4 WHERE id = $1",
        )
        .bind(id.0)
        .bind(name)
        .bind(&req.agent_version)
        .bind(serde_json::to_value(&req.inventory).map_err(anyhow::Error::from)?)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        return Ok(Json(RegisterDeviceResponse {
            device_id: id,
            fingerprint: fp.to_hex(),
            existing: true,
        }));
    }

    let id = DeviceId::new();
    sqlx::query(
        "INSERT INTO devices(id, owner_id, name, spki_fingerprint, public_key, cert_der, os, arch, agent_version, inventory)
         VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10)",
    )
    .bind(id.0)
    .bind(user.account_id.0)
    .bind(name)
    .bind(&fp.0[..])
    .bind(&pk)
    .bind(&cert)
    .bind(req.inventory.os.name.clone())
    .bind(req.inventory.os.arch.clone())
    .bind(&req.agent_version)
    .bind(serde_json::to_value(&req.inventory).map_err(anyhow::Error::from)?)
    .execute(&mut *tx)
    .await?;
    audit::append_tx(
        &mut tx,
        Event {
            actor_account: Some(user.account_id),
            actor_device: Some(id),
            action: "device.register",
            target: Some(format!("device:{id}")),
            detail: serde_json::json!({ "name": name, "fingerprint": fp.to_hex() }),
        },
    )
    .await?;
    tx.commit().await?;
    Ok(Json(RegisterDeviceResponse {
        device_id: id,
        fingerprint: fp.to_hex(),
        existing: false,
    }))
}

pub async fn challenge(
    State(s): State<Arc<AppState>>,
    crate::limits::ClientIp(ip): crate::limits::ClientIp,
    Json(req): Json<DeviceChallengeRequest>,
) -> ApiResult<DeviceChallengeResponse> {
    let too_many = || {
        AppError::new(
            StatusCode::TOO_MANY_REQUESTS,
            codes::RATE_LIMITED,
            "Too many device authentication requests. Try again shortly.",
        )
    };
    s.limits.take_challenge(ip).map_err(|_| too_many())?;
    let mut tx = s.pool.begin().await?;
    let exists =
        sqlx::query("SELECT 1 FROM devices WHERE id = $1 AND revoked_at IS NULL FOR NO KEY UPDATE")
            .bind(req.device_id.0)
            .fetch_optional(&mut *tx)
            .await?
            .is_some();
    if !exists {
        return Err(AppError::unauthorized("unknown or revoked device"));
    }
    let outstanding: i64 = sqlx::query_scalar("SELECT count(*) FROM device_challenges WHERE device_id = $1 AND expires_at > now() AND used_at IS NULL")
        .bind(req.device_id.0).fetch_one(&mut *tx).await?;
    if outstanding >= 8 {
        return Err(too_many());
    }
    let mut nonce = [0u8; 32];
    rand::thread_rng().fill_bytes(&mut nonce);
    let id = uuid::Uuid::now_v7();
    let expires_at = Utc::now() + chrono::Duration::seconds(60);
    sqlx::query(
        "INSERT INTO device_challenges(id, device_id, nonce, expires_at) VALUES($1,$2,$3,$4)",
    )
    .bind(id)
    .bind(req.device_id.0)
    .bind(&nonce[..])
    .bind(expires_at)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(Json(DeviceChallengeResponse {
        challenge_id: id,
        nonce_b64: B64.encode(nonce),
        expires_at,
    }))
}

pub async fn token(
    State(s): State<Arc<AppState>>,
    Json(req): Json<DeviceAuthRequest>,
) -> ApiResult<DeviceTokenResponse> {
    let mut tx = s.pool.begin().await?;
    // Single-use: mark used atomically; a replayed challenge finds no row.
    let row = sqlx::query(
        "UPDATE device_challenges c SET used_at = now()
         FROM devices d
         WHERE c.id = $1 AND c.device_id = $2 AND d.id = c.device_id
           AND c.used_at IS NULL AND c.expires_at > now() AND d.revoked_at IS NULL
         RETURNING c.nonce, d.public_key, d.owner_id",
    )
    .bind(req.challenge_id)
    .bind(req.device_id.0)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or_else(|| AppError::unauthorized("challenge unknown, expired or already used"))?;
    let nonce: Vec<u8> = row.get(0);
    let pk: Vec<u8> = row.get(1);
    let owner = AccountId(row.get(2));
    let sig = B64
        .decode(&req.signature_b64)
        .map_err(|_| AppError::invalid("signature is not base64"))?;
    let msg = nc_identity::challenge_message(&req.device_id.to_string(), &nonce);
    nc_identity::verify(&pk, &msg, &sig).map_err(|_| AppError::unauthorized("bad signature"))?;
    tx.commit().await?;
    let (token, expires_at) = issue_token(
        &s.pool,
        "device",
        owner,
        Some(req.device_id),
        s.config.device_token_ttl,
    )
    .await?;
    Ok(Json(DeviceTokenResponse { token, expires_at }))
}

pub async fn heartbeat(
    State(s): State<Arc<AppState>>,
    dev: DeviceAuth,
    Path(id): Path<uuid::Uuid>,
    Json(hb): Json<DeviceHeartbeat>,
) -> ApiResult<HeartbeatResponse> {
    if dev.device_id.0 != id {
        return Err(AppError::forbidden("token does not belong to this device"));
    }
    let mut tx = s.pool.begin().await?;
    sqlx::query("UPDATE devices SET last_seen_at = now(), agent_version = $2 WHERE id = $1")
        .bind(id)
        .bind(&hb.agent_version)
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "INSERT INTO device_snapshots(device_id, at, health, health_confidence, capacity, summary, candidates)
         VALUES($1,$2,$3,$4,$5,$6,$7)
         ON CONFLICT(device_id) DO UPDATE SET at = excluded.at, health = excluded.health,
           health_confidence = excluded.health_confidence, capacity = excluded.capacity,
           summary = excluded.summary, candidates = excluded.candidates",
    )
    .bind(id)
    .bind(hb.at)
    .bind(hb.health.as_str())
    .bind(serde_json::to_value(hb.health_confidence).map_err(anyhow::Error::from)?.as_str().unwrap_or("none").to_string())
    .bind(serde_json::to_value(&hb.capacity).map_err(anyhow::Error::from)?)
    .bind(serde_json::to_value(&hb.summary).map_err(anyhow::Error::from)?)
    .bind(serde_json::to_value(&hb.candidates).map_err(anyhow::Error::from)?)
    .execute(&mut *tx)
    .await?;
    // Policy: the device's copy is authoritative; keep the newest version only.
    let prev_version: Option<i64> =
        sqlx::query("SELECT version FROM sharing_policies WHERE device_id = $1")
            .bind(id)
            .fetch_optional(&mut *tx)
            .await?
            .map(|r| r.get(0));
    if prev_version.is_none_or(|v| (hb.policy.version as i64) > v) {
        sqlx::query(
            "INSERT INTO sharing_policies(device_id, version, policy) VALUES($1,$2,$3)
             ON CONFLICT(device_id) DO UPDATE SET version = excluded.version, policy = excluded.policy, updated_at = now()",
        )
        .bind(id)
        .bind(hb.policy.version as i64)
        .bind(serde_json::to_value(&hb.policy).map_err(anyhow::Error::from)?)
        .execute(&mut *tx)
        .await?;
        if prev_version.is_some() {
            audit::append_tx(
                &mut tx,
                Event {
                    actor_account: Some(dev.owner_id),
                    actor_device: Some(dev.device_id),
                    action: "device.sharing_policy",
                    target: Some(format!("device:{id}")),
                    detail: serde_json::json!({ "version": hb.policy.version, "enabled": hb.policy.enabled }),
                },
            )
            .await?;
        }
    }
    if !hb.dropped_checkpoints.is_empty() {
        let n =
            crate::routes::migration::drop_replicas(&mut tx, id, &hb.dropped_checkpoints).await?;
        tracing::info!(device = %id, reported = hb.dropped_checkpoints.len(), released = n, "device dropped checkpoint replicas");
    }
    let retain = crate::routes::migration::retained_manifests(&mut tx, id).await?;
    let rooms: Vec<nc_core::RoomId> =
        sqlx::query("SELECT room_id FROM room_devices WHERE device_id = $1")
            .bind(id)
            .fetch_all(&mut *tx)
            .await?
            .into_iter()
            .map(|r| nc_core::RoomId(r.get(0)))
            .collect();
    // Peers: online, non-revoked devices that share a room with this one.
    let online_after = Utc::now() - s.config.online_window;
    let peers = sqlx::query(
        "SELECT DISTINCT d.id, d.name, d.spki_fingerprint, COALESCE(sn.candidates, '[]'::jsonb)
         FROM room_devices mine
         JOIN room_devices other ON other.room_id = mine.room_id AND other.device_id <> mine.device_id
         JOIN devices d ON d.id = other.device_id
         LEFT JOIN device_snapshots sn ON sn.device_id = d.id
         WHERE mine.device_id = $1 AND d.revoked_at IS NULL AND d.last_seen_at > $2",
    )
    .bind(id)
    .bind(online_after)
    .fetch_all(&mut *tx)
    .await?
    .into_iter()
    .map(|r| {
        let peer = DeviceId(r.get(0));
        PeerView {
            device_id: peer,
            name: r.get(1),
            fingerprint: hex::encode(r.get::<Vec<u8>, _>(2)),
            candidates: serde_json::from_value(r.get(3)).unwrap_or_default(),
            relay: s.config.relay.as_ref().map(|rl| {
                let exp = Utc::now() + rl.ticket_ttl;
                RelayTicketView {
                    addr: rl.addr.clone(),
                    token: nc_relay::Ticket::new(dev.device_id, peer, exp.timestamp().max(0) as u64)
                        .sign(&rl.secret),
                    expires_at: exp,
                }
            }),
        }
    })
    .collect();
    tx.commit().await?;
    let host_backup = crate::host::is_backup(&s, dev.device_id).await?;
    Ok(Json(HeartbeatResponse {
        server_time: Utc::now(),
        rooms,
        peers,
        stun: s.config.relay.iter().map(|r| r.addr.clone()).collect(),
        retain: Some(retain),
        host_backup,
    }))
}

pub async fn revoke(
    State(s): State<Arc<AppState>>,
    user: UserAuth,
    Path(id): Path<uuid::Uuid>,
) -> ApiResult<serde_json::Value> {
    let mut tx = s.pool.begin().await?;
    let n = sqlx::query("UPDATE devices SET revoked_at = now() WHERE id = $1 AND owner_id = $2 AND revoked_at IS NULL")
        .bind(id)
        .bind(user.account_id.0)
        .execute(&mut *tx)
        .await?
        .rows_affected();
    if n == 0 {
        return Err(AppError::not_found(
            "device not found, not yours, or already revoked",
        ));
    }
    sqlx::query("DELETE FROM tokens WHERE device_id = $1")
        .bind(id)
        .execute(&mut *tx)
        .await?;
    sqlx::query("DELETE FROM room_devices WHERE device_id = $1")
        .bind(id)
        .execute(&mut *tx)
        .await?;
    audit::append_tx(
        &mut tx,
        Event {
            actor_account: Some(user.account_id),
            actor_device: None,
            action: "device.revoke",
            target: Some(format!("device:{id}")),
            detail: serde_json::json!({}),
        },
    )
    .await?;
    tx.commit().await?;
    Ok(Json(serde_json::json!({ "revoked": true })))
}

/// Devices visible to the user: their own plus devices shared into rooms they belong to.
pub async fn list(State(s): State<Arc<AppState>>, user: UserAuth) -> ApiResult<Vec<DeviceView>> {
    Ok(Json(devices_where(&s, "d.owner_id = $1 OR d.id IN (SELECT rd.device_id FROM room_devices rd JOIN room_members rm ON rm.room_id = rd.room_id WHERE rm.account_id = $1)", user.account_id.0).await?))
}

pub(crate) async fn devices_where(
    s: &AppState,
    predicate: &'static str,
    bind: uuid::Uuid,
) -> Result<Vec<DeviceView>, AppError> {
    let sql = format!(
        "SELECT d.id, d.owner_id, a.email, d.name, d.spki_fingerprint, d.os, d.arch, d.agent_version,
                d.registered_at, d.last_seen_at, d.revoked_at, sn.health, sn.capacity, sn.summary, d.inventory
         FROM devices d JOIN accounts a ON a.id = d.owner_id
         LEFT JOIN device_snapshots sn ON sn.device_id = d.id
         WHERE {predicate} ORDER BY d.registered_at"
    );
    let rows = sqlx::query(sqlx::AssertSqlSafe(sql))
        .bind(bind)
        .fetch_all(&s.pool)
        .await?;
    let now = Utc::now();
    Ok(rows
        .into_iter()
        .map(|r| {
            let last_seen: Option<DateTime<Utc>> = r.get(9);
            let revoked = r.get::<Option<DateTime<Utc>>, _>(10).is_some();
            DeviceView {
                id: DeviceId(r.get(0)),
                owner_id: AccountId(r.get(1)),
                owner_email: r.get(2),
                name: r.get(3),
                fingerprint: hex::encode(r.get::<Vec<u8>, _>(4)),
                os: r.get(5),
                arch: r.get(6),
                agent_version: r.get(7),
                registered_at: r.get(8),
                last_seen_at: last_seen,
                online: !revoked && last_seen.is_some_and(|t| now - t < s.config.online_window),
                revoked,
                health: r
                    .get::<Option<String>, _>(11)
                    .and_then(|h| serde_json::from_value(serde_json::Value::String(h)).ok()),
                capacity: r
                    .get::<Option<serde_json::Value>, _>(12)
                    .and_then(|v| serde_json::from_value(v).ok()),
                summary: r
                    .get::<Option<serde_json::Value>, _>(13)
                    .and_then(|v| serde_json::from_value(v).ok()),
                inventory: serde_json::from_value::<HardwareInventory>(r.get(14)).ok(),
            }
        })
        .collect())
}
