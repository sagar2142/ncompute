//! Backup host (ADR-0027). A desktop-hosted group can name one member computer as its backup
//! host. That computer keeps a current copy of the group's membership and of the control
//! plane's TLS key, so it can take over hosting with the key every member already pins.
//!
//! Only a control plane started by a desktop host (`--host-owner` and `--tls-dir`) offers
//! this, and only that host's own account chooses the backup: on a shared deployment no room
//! owner can obtain the server's key or other rooms' membership.

use crate::AppState;
use crate::audit::{self, Event};
use crate::auth::{DeviceAuth, UserAuth};
use crate::error::{ApiResult, AppError};
use axum::Json;
use axum::extract::{Path, State};
use nc_api::control::{BackupHostView, HostBackupArchive, HostStatus, HostView, SetBackupHost};
use nc_core::DeviceId;
use sqlx::Row;
use std::sync::Arc;

/// Which hosting generation answers here. No sign-in: members ask it over the pinned
/// connection to decide which of two hosts with the same key is current.
pub async fn status(State(s): State<Arc<AppState>>) -> ApiResult<HostStatus> {
    Ok(Json(HostStatus {
        generation: generation(&s.pool).await?,
    }))
}

pub async fn generation(pool: &sqlx::PgPool) -> Result<i64, sqlx::Error> {
    sqlx::query_scalar("SELECT generation FROM host_state")
        .fetch_one(pool)
        .await
}

fn offered(s: &AppState) -> bool {
    s.config.host_owner.is_some() && s.config.host_tls_dir.is_some()
}

fn require_host_owner(s: &AppState, user: &UserAuth) -> Result<(), AppError> {
    match &s.config.host_owner {
        Some(owner) if offered(s) && owner.eq_ignore_ascii_case(&user.email) => Ok(()),
        Some(_) if offered(s) => Err(AppError::forbidden(
            "Only the computer hosting the group chooses its backup host.",
        )),
        _ => Err(AppError::not_found(
            "This group host does not offer a backup host.",
        )),
    }
}

pub async fn get(State(s): State<Arc<AppState>>, user: UserAuth) -> ApiResult<HostView> {
    require_host_owner(&s, &user)?;
    Ok(Json(view(&s.pool).await?))
}

async fn view(pool: &sqlx::PgPool) -> Result<HostView, sqlx::Error> {
    let r = sqlx::query(
        "SELECT h.generation, d.id, d.name, h.backup_set_at, h.backup_synced_at
         FROM host_state h LEFT JOIN devices d ON d.id = h.backup_device AND d.revoked_at IS NULL",
    )
    .fetch_one(pool)
    .await?;
    let backup = match (
        r.get::<Option<uuid::Uuid>, _>(1),
        r.get::<Option<String>, _>(2),
        r.get::<Option<chrono::DateTime<chrono::Utc>>, _>(3),
    ) {
        (Some(id), Some(name), Some(set_at)) => Some(BackupHostView {
            device_id: DeviceId(id),
            name,
            set_at,
            synced_at: r.get(4),
        }),
        _ => None,
    };
    Ok(HostView {
        generation: r.get(0),
        backup,
    })
}

/// Choose the backup host (or none). It must be a computer in a group this host's owner owns.
/// Its user becomes an admin of those groups: with the host's key it could run the group
/// anyway, and after a takeover someone must be able to invite computers.
pub async fn set_backup(
    State(s): State<Arc<AppState>>,
    user: UserAuth,
    Json(req): Json<SetBackupHost>,
) -> ApiResult<HostView> {
    require_host_owner(&s, &user)?;
    let mut tx = s.pool.begin().await?;
    match req.device_id {
        None => {
            sqlx::query(
                "UPDATE host_state SET backup_device = NULL, backup_set_at = NULL, backup_synced_at = NULL",
            )
            .execute(&mut *tx)
            .await?;
        }
        Some(device) => {
            let owner: uuid::Uuid = sqlx::query_scalar(
                "SELECT d.owner_id FROM devices d
                 WHERE d.id = $1 AND d.revoked_at IS NULL AND EXISTS (
                   SELECT 1 FROM room_devices rd JOIN room_members m ON m.room_id = rd.room_id
                   WHERE rd.device_id = d.id AND m.account_id = $2 AND m.role = 'owner')",
            )
            .bind(device.0)
            .bind(user.account_id.0)
            .fetch_optional(&mut *tx)
            .await?
            .ok_or_else(|| AppError::invalid("Choose a computer in a group you own."))?;
            sqlx::query(
                "UPDATE room_members SET role = 'admin'
                 WHERE account_id = $1 AND role IN ('member', 'viewer') AND room_id IN (
                   SELECT rd.room_id FROM room_devices rd JOIN room_members m ON m.room_id = rd.room_id
                   WHERE rd.device_id = $2 AND m.account_id = $3 AND m.role = 'owner')",
            )
            .bind(owner)
            .bind(device.0)
            .bind(user.account_id.0)
            .execute(&mut *tx)
            .await?;
            sqlx::query(
                "UPDATE host_state SET backup_device = $1, backup_set_at = now(), backup_synced_at = NULL
                 WHERE backup_device IS DISTINCT FROM $1",
            )
            .bind(device.0)
            .execute(&mut *tx)
            .await?;
        }
    }
    audit::append_tx(
        &mut tx,
        Event {
            actor_account: Some(user.account_id),
            actor_device: None,
            action: "host.backup_set",
            target: req.device_id.map(|d| format!("device:{d}")),
            detail: serde_json::json!({ "device_id": req.device_id }),
        },
    )
    .await?;
    tx.commit().await?;
    Ok(Json(view(&s.pool).await?))
}

/// Is `device` this control plane's backup host? (Heartbeats tell it to keep a copy.)
pub async fn is_backup(s: &AppState, device: DeviceId) -> Result<bool, sqlx::Error> {
    if !offered(s) {
        return Ok(false);
    }
    sqlx::query_scalar("SELECT backup_device IS NOT DISTINCT FROM $1 FROM host_state")
        .bind(device.0)
        .fetch_one(&s.pool)
        .await
}

/// The backup host's copy: membership, generation and the TLS key. Only for the designated
/// device, over the pinned connection its own key authenticated.
pub async fn device_backup(
    State(s): State<Arc<AppState>>,
    dev: DeviceAuth,
    Path(id): Path<uuid::Uuid>,
) -> ApiResult<HostBackupArchive> {
    if dev.device_id.0 != id {
        return Err(AppError::forbidden("token does not belong to this device"));
    }
    if !is_backup(&s, dev.device_id).await? {
        return Err(AppError::not_found(
            "This computer is not the group's backup host.",
        ));
    }
    let dir = s
        .config
        .host_tls_dir
        .clone()
        .ok_or_else(|| AppError::not_found("This group host does not offer a backup host."))?;
    let (tls_key, tls_cert) = tokio::task::spawn_blocking(move || {
        let key = nc_identity::DeviceIdentity::backup_key(&dir)?
            .ok_or_else(|| anyhow::anyhow!("the host key is unavailable"))?;
        let cert = std::fs::read(dir.join(nc_identity::CERT_FILE))?;
        anyhow::Ok((key, cert))
    })
    .await
    .map_err(anyhow::Error::from)??;
    let generation = generation(&s.pool).await?;
    let database = crate::group_backup::snapshot(&s.pool).await?;
    sqlx::query("UPDATE host_state SET backup_synced_at = now() WHERE backup_device = $1")
        .bind(id)
        .execute(&s.pool)
        .await?;
    Ok(Json(HostBackupArchive {
        generation,
        tls_key,
        tls_cert,
        database,
    }))
}
