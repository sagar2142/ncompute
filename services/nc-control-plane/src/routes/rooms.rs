use crate::AppState;
use crate::audit::{self, Event};
use crate::auth::UserAuth;
use crate::error::{ApiResult, AppError};
use crate::routes::devices::devices_where;
use axum::Json;
use axum::extract::{Path, State};
use chrono::{DateTime, Utc};
use nc_api::control::*;
use nc_core::{AccountId, RoomId};
use rand::Rng;
use sqlx::Row;
use std::sync::Arc;

async fn role_in(
    s: &AppState,
    room: uuid::Uuid,
    account: AccountId,
) -> Result<Option<RoomRole>, AppError> {
    Ok(
        sqlx::query("SELECT role FROM room_members WHERE room_id = $1 AND account_id = $2")
            .bind(room)
            .bind(account.0)
            .fetch_optional(&s.pool)
            .await?
            .and_then(|r| RoomRole::parse(&r.get::<String, _>(0))),
    )
}

async fn require_role(
    s: &AppState,
    room: uuid::Uuid,
    user: &UserAuth,
    manage: bool,
) -> Result<RoomRole, AppError> {
    // Non-members get NOT_FOUND so room ids are not enumerable.
    let role = role_in(s, room, user.account_id)
        .await?
        .ok_or_else(|| AppError::not_found("room not found"))?;
    if manage && !role.can_manage() {
        return Err(AppError::forbidden("requires room owner or admin"));
    }
    Ok(role)
}

pub async fn create(
    State(s): State<Arc<AppState>>,
    user: UserAuth,
    Json(req): Json<CreateRoomRequest>,
) -> ApiResult<RoomView> {
    let name = req.name.trim();
    if name.is_empty() || name.len() > 80 {
        return Err(AppError::invalid("room name must be 1–80 characters"));
    }
    let id = RoomId::new();
    let mut tx = s.pool.begin().await?;
    sqlx::query("INSERT INTO rooms(id, name, owner_id) VALUES($1,$2,$3)")
        .bind(id.0)
        .bind(name)
        .bind(user.account_id.0)
        .execute(&mut *tx)
        .await?;
    sqlx::query("INSERT INTO room_members(room_id, account_id, role) VALUES($1,$2,'owner')")
        .bind(id.0)
        .bind(user.account_id.0)
        .execute(&mut *tx)
        .await?;
    audit::append_tx(
        &mut tx,
        Event {
            actor_account: Some(user.account_id),
            actor_device: None,
            action: "room.create",
            target: Some(format!("room:{id}")),
            detail: serde_json::json!({ "name": name }),
        },
    )
    .await?;
    tx.commit().await?;
    view(&s, id.0, &user).await.map(Json)
}

pub async fn list(State(s): State<Arc<AppState>>, user: UserAuth) -> ApiResult<Vec<RoomView>> {
    let ids: Vec<uuid::Uuid> =
        sqlx::query("SELECT room_id FROM room_members WHERE account_id = $1 ORDER BY joined_at")
            .bind(user.account_id.0)
            .fetch_all(&s.pool)
            .await?
            .into_iter()
            .map(|r| r.get(0))
            .collect();
    let mut out = Vec::with_capacity(ids.len());
    for id in ids {
        out.push(view(&s, id, &user).await?);
    }
    Ok(Json(out))
}

pub async fn get(
    State(s): State<Arc<AppState>>,
    user: UserAuth,
    Path(id): Path<uuid::Uuid>,
) -> ApiResult<RoomView> {
    require_role(&s, id, &user, false).await?;
    view(&s, id, &user).await.map(Json)
}

async fn view(s: &AppState, id: uuid::Uuid, user: &UserAuth) -> Result<RoomView, AppError> {
    let my_role = require_role(s, id, user, false).await?;
    let r = sqlx::query("SELECT name, owner_id, created_at FROM rooms WHERE id = $1")
        .bind(id)
        .fetch_one(&s.pool)
        .await?;
    let members = sqlx::query(
        "SELECT a.id, a.email, a.display_name, m.role FROM room_members m JOIN accounts a ON a.id = m.account_id
         WHERE m.room_id = $1 ORDER BY m.joined_at",
    )
    .bind(id)
    .fetch_all(&s.pool)
    .await?
    .into_iter()
    .map(|m| RoomMemberView {
        account_id: AccountId(m.get(0)),
        email: m.get(1),
        display_name: m.get(2),
        role: RoomRole::parse(&m.get::<String, _>(3)).unwrap_or(RoomRole::Viewer),
    })
    .collect();
    let devices = devices_where(
        s,
        "d.id IN (SELECT device_id FROM room_devices WHERE room_id = $1)",
        id,
    )
    .await?;
    Ok(RoomView {
        id: RoomId(id),
        name: r.get(0),
        owner_id: AccountId(r.get(1)),
        my_role,
        created_at: r.get::<DateTime<Utc>, _>(2),
        members,
        devices,
    })
}

pub async fn invite(
    State(s): State<Arc<AppState>>,
    user: UserAuth,
    Path(id): Path<uuid::Uuid>,
) -> ApiResult<InviteResponse> {
    require_role(&s, id, &user, true).await?;
    // 12 chars from an unambiguous alphabet ≈ 60 bits.
    const ALPHABET: &[u8] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789";
    // ThreadRng is !Send: keep it out of scope across awaits.
    let raw: String = {
        let mut rng = rand::thread_rng();
        (0..12)
            .map(|_| ALPHABET[rng.gen_range(0..ALPHABET.len())] as char)
            .collect()
    };
    let code = format!("{}-{}-{}", &raw[0..4], &raw[4..8], &raw[8..12]);
    let expires_at = Utc::now() + chrono::Duration::days(7);
    let mut tx = s.pool.begin().await?;
    sqlx::query(
        "INSERT INTO room_invites(code, room_id, created_by, expires_at) VALUES($1,$2,$3,$4)",
    )
    .bind(&code)
    .bind(id)
    .bind(user.account_id.0)
    .bind(expires_at)
    .execute(&mut *tx)
    .await?;
    audit::append_tx(
        &mut tx,
        Event {
            actor_account: Some(user.account_id),
            actor_device: None,
            action: "room.invite",
            target: Some(format!("room:{id}")),
            detail: serde_json::json!({}),
        },
    )
    .await?;
    tx.commit().await?;
    Ok(Json(InviteResponse { code, expires_at }))
}

pub async fn join(
    State(s): State<Arc<AppState>>,
    user: UserAuth,
    Json(req): Json<JoinRoomRequest>,
) -> ApiResult<RoomView> {
    let code = req.code.trim().to_uppercase();
    let mut tx = s.pool.begin().await?;
    let row = sqlx::query(
        "UPDATE room_invites SET uses = uses + 1
         WHERE code = $1 AND expires_at > now() AND uses < max_uses
         RETURNING room_id, role",
    )
    .bind(&code)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or_else(|| AppError::not_found("invite code invalid or expired"))?;
    let room: uuid::Uuid = row.get(0);
    let role: String = row.get(1);
    sqlx::query("INSERT INTO room_members(room_id, account_id, role) VALUES($1,$2,$3) ON CONFLICT DO NOTHING")
        .bind(room)
        .bind(user.account_id.0)
        .bind(&role)
        .execute(&mut *tx)
        .await?;
    audit::append_tx(
        &mut tx,
        Event {
            actor_account: Some(user.account_id),
            actor_device: None,
            action: "room.join",
            target: Some(format!("room:{room}")),
            detail: serde_json::json!({ "role": role }),
        },
    )
    .await?;
    tx.commit().await?;
    view(&s, room, &user).await.map(Json)
}

/// Share one of *your own* devices into a room you belong to (explicit consent).
pub async fn attach_device(
    State(s): State<Arc<AppState>>,
    user: UserAuth,
    Path(id): Path<uuid::Uuid>,
    Json(req): Json<AttachDeviceRequest>,
) -> ApiResult<RoomView> {
    let role = require_role(&s, id, &user, false).await?;
    if role == RoomRole::Viewer {
        return Err(AppError::forbidden("viewers cannot contribute devices"));
    }
    let owned =
        sqlx::query("SELECT 1 FROM devices WHERE id = $1 AND owner_id = $2 AND revoked_at IS NULL")
            .bind(req.device_id.0)
            .bind(user.account_id.0)
            .fetch_optional(&s.pool)
            .await?
            .is_some();
    if !owned {
        return Err(AppError::forbidden("you can only share devices you own"));
    }
    let mut tx = s.pool.begin().await?;
    sqlx::query("INSERT INTO room_devices(room_id, device_id, added_by) VALUES($1,$2,$3) ON CONFLICT DO NOTHING")
        .bind(id)
        .bind(req.device_id.0)
        .bind(user.account_id.0)
        .execute(&mut *tx)
        .await?;
    audit::append_tx(
        &mut tx,
        Event {
            actor_account: Some(user.account_id),
            actor_device: Some(req.device_id),
            action: "room.attach_device",
            target: Some(format!("room:{id}")),
            detail: serde_json::json!({}),
        },
    )
    .await?;
    tx.commit().await?;
    view(&s, id, &user).await.map(Json)
}

/// Remove a device: its owner may always do so; room managers may remove any device.
pub async fn detach_device(
    State(s): State<Arc<AppState>>,
    user: UserAuth,
    Path((id, device_id)): Path<(uuid::Uuid, uuid::Uuid)>,
) -> ApiResult<RoomView> {
    let role = require_role(&s, id, &user, false).await?;
    let owner: Option<uuid::Uuid> = sqlx::query("SELECT owner_id FROM devices WHERE id = $1")
        .bind(device_id)
        .fetch_optional(&s.pool)
        .await?
        .map(|r| r.get(0));
    if owner != Some(user.account_id.0) && !role.can_manage() {
        return Err(AppError::forbidden(
            "only the device owner or a room manager can remove it",
        ));
    }
    let mut tx = s.pool.begin().await?;
    sqlx::query("DELETE FROM room_devices WHERE room_id = $1 AND device_id = $2")
        .bind(id)
        .bind(device_id)
        .execute(&mut *tx)
        .await?;
    end_leases(&mut tx, id, &[device_id]).await?;
    audit::append_tx(
        &mut tx,
        Event {
            actor_account: Some(user.account_id),
            actor_device: Some(nc_core::DeviceId(device_id)),
            action: "room.detach_device",
            target: Some(format!("room:{id}")),
            detail: serde_json::json!({}),
        },
    )
    .await?;
    tx.commit().await?;
    view(&s, id, &user).await.map(Json)
}

/// Remove a member: room managers remove anyone but the owner; a member may leave. The
/// member's computers leave the room with them; their running jobs continue elsewhere.
pub async fn remove_member(
    State(s): State<Arc<AppState>>,
    user: UserAuth,
    Path((id, account_id)): Path<(uuid::Uuid, uuid::Uuid)>,
) -> Result<axum::http::StatusCode, AppError> {
    let role = require_role(&s, id, &user, false).await?;
    let leaving = account_id == user.account_id.0;
    if !leaving && !role.can_manage() {
        return Err(AppError::forbidden(
            "only the group owner or an admin can remove members",
        ));
    }
    let target = role_in(&s, id, AccountId(account_id))
        .await?
        .ok_or_else(|| AppError::not_found("not a member of this group"))?;
    if target == RoomRole::Owner {
        return Err(AppError::conflict("the group owner cannot be removed"));
    }
    let mut tx = s.pool.begin().await?;
    let devices: Vec<uuid::Uuid> = sqlx::query(
        "DELETE FROM room_devices WHERE room_id = $1
         AND device_id IN (SELECT id FROM devices WHERE owner_id = $2) RETURNING device_id",
    )
    .bind(id)
    .bind(account_id)
    .fetch_all(&mut *tx)
    .await?
    .into_iter()
    .map(|r| r.get(0))
    .collect();
    end_leases(&mut tx, id, &devices).await?;
    sqlx::query("DELETE FROM room_members WHERE room_id = $1 AND account_id = $2")
        .bind(id)
        .bind(account_id)
        .execute(&mut *tx)
        .await?;
    audit::append_tx(
        &mut tx,
        Event {
            actor_account: Some(user.account_id),
            actor_device: None,
            action: if leaving {
                "room.leave"
            } else {
                "room.remove_member"
            },
            target: Some(format!("room:{id}")),
            detail: serde_json::json!({ "account": account_id }),
        },
    )
    .await?;
    tx.commit().await?;
    Ok(axum::http::StatusCode::NO_CONTENT)
}

/// Devices that left a room lose their leases on its jobs at once: they can no longer renew,
/// complete, checkpoint or publish there (every lease check also requires membership), and
/// the reaper re-places the jobs, restored from their latest checkpoints.
async fn end_leases(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    room: uuid::Uuid,
    devices: &[uuid::Uuid],
) -> Result<(), AppError> {
    if devices.is_empty() {
        return Ok(());
    }
    sqlx::query(
        "UPDATE jobs SET lease_expires_at = LEAST(lease_expires_at, now()), updated_at = now()
         WHERE room_id = $1 AND lease_holder = ANY($2)
           AND state IN ('SCHEDULED','RUNNING','CHECKPOINTING','MIGRATING')",
    )
    .bind(room)
    .bind(devices)
    .execute(&mut **tx)
    .await?;
    Ok(())
}
