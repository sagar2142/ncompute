//! Service jobs (`JobSpec::service`): a workload that serves a TCP port until it is stopped.
//!
//! - Members reach the port through their own computer's agent, which forwards a local port
//!   over the peer fabric to the computer running the job. That computer asks [`access`]
//!   whether the requesting device may connect: a device of the account that started the
//!   job (`share: me`), or of any member who can run jobs in the group (`share: group`).
//! - [`stop`] asks a running service to stop and keep its files: its agent signals the
//!   workload, then reports the exit as a success, so outputs are collected and objects
//!   published (a notebook's files, a downloaded model). A service that has not started is
//!   cancelled. An agent that does not act on the request within [`STOP_GRACE`] (an older
//!   version, a computer that went away) has the job cancelled by [`sweep`].

use crate::AppState;
use crate::audit::{self, Event};
use crate::auth::{DeviceAuth, UserAuth};
use crate::error::{ApiResult, AppError};
use axum::Json;
use axum::extract::{Path, State};
use nc_api::control::{JobView, ServiceAccess};
use nc_core::job::{JobSpec, ServiceShare};
use nc_core::{AccountId, DeviceId};
use sqlx::Row;
use std::sync::Arc;
use uuid::Uuid;

/// How long a running service has to stop after [`stop`] before it is cancelled.
pub(crate) const STOP_GRACE: chrono::Duration = chrono::Duration::seconds(90);

/// `POST /v1/jobs/{id}/stop`: stop a service and keep its files.
pub async fn stop(
    State(s): State<Arc<AppState>>,
    user: UserAuth,
    Path(id): Path<Uuid>,
) -> ApiResult<JobView> {
    let row = sqlx::query(
        "SELECT room_id, submitter_id, lease_holder, state, spec ? 'service' FROM jobs WHERE id = $1",
    )
    .bind(id)
    .fetch_optional(&s.pool)
    .await?
    .ok_or_else(|| AppError::not_found("job not found"))?;
    let (room, submitter, holder, state, service): (Uuid, Uuid, Option<Uuid>, String, bool) =
        (row.get(0), row.get(1), row.get(2), row.get(3), row.get(4));
    if !service {
        return Err(AppError::invalid(
            "Only a service can be stopped and keep its files. Cancel other jobs.",
        ));
    }
    let role = crate::routes::jobs::room_role_for(&s, room, user.account_id).await?;
    if submitter != user.account_id.0 && !role.can_manage() {
        return Err(AppError::forbidden(
            "only the submitter or a room manager can stop a service",
        ));
    }
    // Not running yet (or already ending): nothing to keep.
    let Some(holder) = holder.filter(|_| matches!(state.as_str(), "RUNNING" | "CHECKPOINTING"))
    else {
        return crate::routes::jobs::cancel_for(&s, user.account_id, id)
            .await
            .map(Json);
    };
    let mut tx = s.pool.begin().await?;
    let n = sqlx::query(
        "UPDATE jobs SET stop_requested_at = COALESCE(stop_requested_at, now()), updated_at = now()
         WHERE id = $1 AND state IN ('RUNNING','CHECKPOINTING')",
    )
    .bind(id)
    .execute(&mut *tx)
    .await?
    .rows_affected();
    if n == 1 {
        audit::append_tx(
            &mut tx,
            Event {
                actor_account: Some(user.account_id),
                actor_device: None,
                action: "job.stop",
                target: Some(format!("job:{id}")),
                detail: serde_json::json!({ "holder": holder }),
            },
        )
        .await?;
    }
    tx.commit().await?;
    s.notifier.wake(DeviceId(holder));
    crate::routes::jobs::view_as(&s, id, user.account_id)
        .await
        .map(Json)
}

/// `GET /v1/jobs/{id}/service/peers/{device}`: may `device` connect to the service this
/// device runs? Asked by the job's current holder only.
pub async fn access(
    State(s): State<Arc<AppState>>,
    dev: DeviceAuth,
    Path((id, peer)): Path<(Uuid, Uuid)>,
) -> ApiResult<ServiceAccess> {
    let row = sqlx::query(
        "SELECT room_id, submitter_id, spec FROM jobs
         WHERE id = $1 AND lease_holder = $2 AND state IN ('RUNNING','CHECKPOINTING')",
    )
    .bind(id)
    .bind(dev.device_id.0)
    .fetch_optional(&s.pool)
    .await?
    .ok_or_else(|| AppError::not_found("this device does not run that job"))?;
    let (room, submitter): (Uuid, Uuid) = (row.get(0), row.get(1));
    let spec: JobSpec = serde_json::from_value(row.get(2)).map_err(anyhow::Error::from)?;
    // A training lets its helpers in, and nobody else.
    if let Some(team) = spec.team.filter(|t| t.helps.is_none()) {
        let allowed =
            crate::teams::helps(&s, room, id, AccountId(submitter), DeviceId(peer)).await?;
        return Ok(Json(ServiceAccess {
            allowed,
            port: allowed.then_some(team.port),
        }));
    }
    let Some(service) = spec.service else {
        return Err(AppError::invalid("that job is not a service"));
    };
    let allowed = allowed(
        &s,
        room,
        AccountId(submitter),
        service.share,
        DeviceId(peer),
    )
    .await?;
    Ok(Json(ServiceAccess {
        allowed,
        port: allowed.then_some(service.port),
    }))
}

/// A device of the group may connect: the starter's own (`me`), or a member's who can run
/// jobs (`group`). Viewers and devices that left the group may not.
async fn allowed(
    s: &AppState,
    room: Uuid,
    submitter: AccountId,
    share: ServiceShare,
    peer: DeviceId,
) -> Result<bool, AppError> {
    let row = sqlx::query(
        "SELECT d.owner_id, m.role FROM devices d
           JOIN room_devices rd ON rd.device_id = d.id AND rd.room_id = $1
           JOIN room_members m ON m.room_id = $1 AND m.account_id = d.owner_id
         WHERE d.id = $2 AND d.revoked_at IS NULL",
    )
    .bind(room)
    .bind(peer.0)
    .fetch_optional(&s.pool)
    .await?;
    let Some(row) = row else { return Ok(false) };
    let (owner, role): (Uuid, String) = (row.get(0), row.get(1));
    Ok(match share {
        ServiceShare::Me => owner == submitter.0,
        ServiceShare::Group => role != "viewer",
    })
}

/// Background: cancel services that were asked to stop and did not within [`STOP_GRACE`].
pub(crate) async fn sweep(s: &AppState) -> anyhow::Result<()> {
    let ids: Vec<Uuid> = sqlx::query_scalar(
        "SELECT id FROM jobs WHERE stop_requested_at < now() - $1::interval
           AND state NOT IN ('SUCCEEDED','FAILED','CANCELLED')",
    )
    .bind(format!("{} seconds", STOP_GRACE.num_seconds()))
    .fetch_all(&s.pool)
    .await?;
    for id in ids {
        let submitter: Uuid = sqlx::query_scalar("SELECT submitter_id FROM jobs WHERE id = $1")
            .bind(id)
            .fetch_one(&s.pool)
            .await?;
        if let Err(e) = crate::routes::jobs::cancel_for(s, AccountId(submitter), id).await {
            tracing::warn!(job = %id, error = ?e.body, "could not cancel a service that did not stop");
        } else {
            tracing::info!(job = %id, "service did not stop in time: cancelled");
        }
    }
    Ok(())
}
