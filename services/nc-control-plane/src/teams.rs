//! Several computers on one training (`JobSpec::team`, ADR-0037).
//!
//! The training is an ordinary job that needs nobody. Helper jobs of the same member name it
//! (`helps`) and run on other computers of the group:
//! - A helper waits until the training runs, and is never placed on a computer that works on it
//!   already ([`busy`]).
//! - The agent running a helper asks [`view`] where the training runs now, and connects the two
//!   workloads over the peer fabric. The training's computer asks [`helps`] whether to let it in.
//! - Helpers end with the training. While it waits for a computer itself (its laptop was closed),
//!   they give theirs back, or the last free card could be held by a helper of a training that
//!   waits for a card ([`sweep`]).

use crate::AppState;
use crate::audit::{self, Event};
use crate::auth::DeviceAuth;
use crate::error::{ApiResult, AppError};
use axum::Json;
use axum::extract::{Path, State};
use nc_api::control::TeamView;
use nc_core::job::JobSpec;
use nc_core::{AccountId, DeviceId, JobId};
use sqlx::{Postgres, Row, Transaction};
use std::sync::Arc;
use uuid::Uuid;

/// SQL: the job is under way on the computer that holds it.
const ACTIVE: &str = "('RUNNING','CHECKPOINTING','MIGRATING')";
/// Helpers finish by themselves once the training tells them that it is done. After this, the
/// host ends them.
const FINISH_WITHIN: &str = "60 seconds";
/// How long a training may be without a computer before its helpers give theirs back.
const WAIT_FOR_TRAINING: &str = "15 seconds";

/// A helper may only name a running or waiting training of the same member in the same group: it
/// gets the training's data and its work goes into the result.
pub(crate) async fn validate(
    tx: &mut Transaction<'_, Postgres>,
    room: Uuid,
    owner: AccountId,
    spec: &JobSpec,
) -> Result<(), AppError> {
    let Some(helped) = spec.team.and_then(|t| t.helps) else {
        return Ok(());
    };
    let ok: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM jobs WHERE id = $1 AND room_id = $2 AND submitter_id = $3
           AND jsonb_typeof(spec->'team') = 'object' AND spec #> '{team,helps}' IS NULL
           AND state NOT IN ('SUCCEEDED','FAILED','CANCELLED'))",
    )
    .bind(helped.0)
    .bind(room)
    .bind(owner.0)
    .fetch_one(&mut **tx)
    .await?;
    if !ok {
        return Err(AppError::invalid(
            "A job can only help a training of yours in the same group that has not ended and takes helpers.",
        ));
    }
    Ok(())
}

/// Why a helper cannot start yet, if so; else the computers that work on its training already.
pub(crate) async fn busy(
    tx: &mut Transaction<'_, Postgres>,
    job: JobId,
    helped: JobId,
) -> Result<Result<Vec<DeviceId>, String>, AppError> {
    let row = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT name, state IN {ACTIVE} FROM jobs WHERE id = $1"
    )))
    .bind(helped.0)
    .fetch_optional(&mut **tx)
    .await?;
    match row {
        Some(r) if r.get::<bool, _>(1) => {}
        Some(r) => {
            return Ok(Err(format!(
                "Waiting for “{}” to start",
                r.get::<String, _>(0)
            )));
        }
        None => return Ok(Err("The training it helps is gone".into())),
    }
    let at: Vec<Uuid> = sqlx::query_scalar(
        "SELECT lease_holder FROM jobs WHERE lease_holder IS NOT NULL AND id <> $1
           AND (id = $2 OR spec #>> '{team,helps}' = $3)",
    )
    .bind(job.0)
    .bind(helped.0)
    .bind(helped.to_string())
    .fetch_all(&mut **tx)
    .await?;
    Ok(Ok(at.into_iter().map(DeviceId).collect()))
}

/// `GET /v1/jobs/{id}/team`: where the training runs that the job `id` helps. Asked by the
/// computer that runs the helper.
pub async fn view(
    State(s): State<Arc<AppState>>,
    dev: DeviceAuth,
    Path(id): Path<Uuid>,
) -> ApiResult<TeamView> {
    let (_, spec) = crate::routes::jobs::execution_inputs(&s, id, dev.device_id).await?;
    let Some(helps) = spec.team.and_then(|t| t.helps) else {
        return Err(AppError::invalid("that job helps no other"));
    };
    let holder: Option<Uuid> = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT lease_holder FROM jobs WHERE id = $1 AND state IN {ACTIVE}"
    )))
    .bind(helps.0)
    .fetch_optional(&s.pool)
    .await?
    .flatten();
    Ok(Json(TeamView {
        helps,
        holder: holder.map(DeviceId),
    }))
}

/// Whether `peer` runs a helper of `job` now (a computer that left the group runs none).
pub(crate) async fn helps(
    s: &AppState,
    room: Uuid,
    job: Uuid,
    submitter: AccountId,
    peer: DeviceId,
) -> Result<bool, AppError> {
    Ok(sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT EXISTS (SELECT 1 FROM jobs h
           JOIN room_devices rd ON rd.room_id = h.room_id AND rd.device_id = h.lease_holder
           JOIN devices d ON d.id = h.lease_holder AND d.revoked_at IS NULL
         WHERE h.room_id = $1 AND h.lease_holder = $2 AND h.submitter_id = $3
           AND h.spec #>> '{{team,helps}}' = $4 AND h.state IN {ACTIVE})"
    )))
    .bind(room)
    .bind(peer.0)
    .bind(submitter.0)
    .bind(job.to_string())
    .fetch_one(&s.pool)
    .await?)
}

/// Background: end the helpers of trainings that ended, and put those of a training that has no
/// computer back in the queue.
pub(crate) async fn sweep(s: &AppState) -> anyhow::Result<()> {
    let over = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT h.id, h.submitter_id, l.name, l.state FROM jobs h
           JOIN jobs l ON l.id = (h.spec #>> '{{team,helps}}')::uuid
         WHERE h.state NOT IN ('SUCCEEDED','FAILED','CANCELLED')
           AND l.state IN ('SUCCEEDED','FAILED','CANCELLED')
           AND (l.state <> 'SUCCEEDED' OR h.state NOT IN {ACTIVE}
                OR l.finished_at < now() - interval '{FINISH_WITHIN}')
         LIMIT 100"
    )))
    .fetch_all(&s.pool)
    .await?;
    for r in over {
        let (id, submitter, training, state): (Uuid, Uuid, String, String) =
            (r.get(0), r.get(1), r.get(2), r.get(3));
        let why = format!(
            "“{training}” {}.",
            match state.as_str() {
                "SUCCEEDED" => "is done",
                "CANCELLED" => "was cancelled",
                _ => "failed",
            }
        );
        let ended =
            crate::routes::jobs::cancel_because(s, AccountId(submitter), id, Some(&why)).await;
        if let Err(e) = ended {
            tracing::warn!(job = %id, error = ?e.body, "could not end a helper");
            continue;
        }
        tracing::info!(job = %id, "helper ended: {why}");
    }
    let mut tx = s.pool.begin().await?;
    let idle = sqlx::query(sqlx::AssertSqlSafe(format!(
        "UPDATE jobs h SET state = 'PENDING', lease_holder = NULL, lease_expires_at = NULL,
                attempts = greatest(h.attempts - 1, 0), updated_at = now(),
                waiting_reason = 'Waiting for “' || l.name || '” to start'
         FROM jobs l, jobs old
         WHERE old.id = h.id AND l.id = (h.spec #>> '{{team,helps}}')::uuid
           AND h.state IN ('SCHEDULED','RUNNING','CHECKPOINTING') AND l.state IN ('PENDING','LOST')
           AND NOT EXISTS (SELECT 1 FROM job_executions e WHERE e.job_id = l.id
                           AND COALESCE(e.ended_at, now()) > now() - interval '{WAIT_FOR_TRAINING}')
         RETURNING h.id, h.current_epoch, old.lease_holder"
    )))
    .fetch_all(&mut *tx)
    .await?;
    for r in &idle {
        let (id, epoch): (Uuid, i64) = (r.get(0), r.get(1));
        sqlx::query(
            "UPDATE job_executions SET state = 'FENCED', ended_at = now(), reason = 'the training it helps has no computer'
             WHERE job_id = $1 AND epoch = $2 AND state IN ('GRANTED','RUNNING')",
        )
        .bind(id)
        .bind(epoch)
        .execute(&mut *tx)
        .await?;
        audit::append_tx(
            &mut tx,
            Event {
                actor_account: None,
                actor_device: r.get::<Option<Uuid>, _>(2).map(DeviceId),
                action: "job.helper_released",
                target: Some(format!("job:{id}")),
                detail: serde_json::json!({ "epoch": epoch }),
            },
        )
        .await?;
        tracing::info!(job = %id, "helper back in the queue: its training has no computer");
    }
    tx.commit().await?;
    for holder in idle.iter().filter_map(|r| r.get::<Option<Uuid>, _>(2)) {
        s.notifier.wake(DeviceId(holder));
    }
    Ok(())
}
