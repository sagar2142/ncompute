pub mod accounts;
pub mod devices;
pub mod jobs;
pub mod migration;
pub mod rooms;

use crate::AppState;
use crate::auth::UserAuth;
use crate::error::{ApiResult, AppError};
use axum::Json;
use axum::extract::State;
use nc_api::control::AuditView;
use nc_core::{AccountId, DeviceId};
use sqlx::Row;
use std::sync::Arc;

/// Audit entries where the caller is the actor, or that concern rooms they manage.
pub async fn audit_list(
    State(s): State<Arc<AppState>>,
    user: UserAuth,
) -> ApiResult<Vec<AuditView>> {
    let rows = sqlx::query(
        "SELECT seq, at, actor_account, actor_device, action, target, detail, hash FROM audit_log
         WHERE actor_account = $1
            OR target IN (SELECT 'room:' || room_id::text FROM room_members
                          WHERE account_id = $1 AND role IN ('owner','admin'))
            OR actor_device IN (SELECT id FROM devices WHERE owner_id = $1)
         ORDER BY seq DESC LIMIT 500",
    )
    .bind(user.account_id.0)
    .fetch_all(&s.pool)
    .await?;
    Ok(Json(
        rows.into_iter()
            .map(|r| AuditView {
                seq: r.get(0),
                at: r.get(1),
                actor_account: r.get::<Option<uuid::Uuid>, _>(2).map(AccountId),
                actor_device: r.get::<Option<uuid::Uuid>, _>(3).map(DeviceId),
                action: r.get(4),
                target: r.get(5),
                detail: r.get(6),
                hash_hex: hex::encode(r.get::<Vec<u8>, _>(7)),
            })
            .collect(),
    ))
}

pub async fn audit_verify(
    State(s): State<Arc<AppState>>,
    _user: UserAuth,
) -> ApiResult<serde_json::Value> {
    let broken = crate::audit::verify(&s.pool)
        .await
        .map_err(AppError::from)?;
    Ok(Json(
        serde_json::json!({ "intact": broken.is_none(), "first_broken_seq": broken }),
    ))
}
