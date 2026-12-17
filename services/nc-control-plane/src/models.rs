//! The AI models of a group (the app's AI menu).
//!
//! A shared model is made of ordinary jobs, as `ncompute model`, the app and the VS Code
//! extension submit them: `Model download: OWNER/NAME` fetches it once and publishes it as the
//! object `model`; the service job `Model: OWNER/NAME` takes that object and answers requests.
//! [`list`] puts the two together, so members see what they can use without looking through
//! the group's jobs, and [`remove`] lets go of a copy nobody needs.
//!
//! A taught model is the job `Teach: NAME` (`ncompute teach`, the app's Train page): it takes
//! the object `model` and publishes the object `adapter`, some megabytes that a server then uses
//! together with the model. Nobody could make it again without the examples, so it is kept until
//! someone removes it, on two computers when the group has them ([`keep_second_copies`]).
//!
//! A copy nobody used for [`KEEP_UNUSED_DAYS`] is released by the retention sweep; starting the
//! model again downloads it again.

use crate::AppState;
use crate::audit::{self, Event};
use crate::auth::UserAuth;
use crate::error::{ApiResult, AppError};
use axum::Json;
use axum::extract::{Path, State};
use chrono::{DateTime, Utc};
use nc_api::control::{
    DeviceCommand, GroupModels, JobProgress, ModelCopy, ModelDownload, ModelServer, RoomRole,
    TaughtModel,
};
use nc_core::job::{JobSpec, JobState, ServiceShare};
use nc_core::{DeviceId, JobId};
use sqlx::Row;
use std::sync::Arc;
use uuid::Uuid;

/// A downloaded model no job used for this long is released (with its object).
pub const KEEP_UNUSED_DAYS: i64 = 7;

/// How the jobs of a shared model are named.
const SERVER: &str = "Model: ";
pub(crate) const DOWNLOAD: &str = "Model download: ";
/// The object a download publishes.
pub(crate) const OBJECT: &str = "model";
/// The job that teaches a model, and the object with what it learned.
pub(crate) const TEACH: &str = "Teach: ";
pub(crate) const TAUGHT: &str = "adapter";

fn state(s: &str) -> JobState {
    JobState::parse(s).unwrap_or(JobState::Failed)
}

/// `GET /v1/rooms/{id}/models`: the models that run (or wait, or just failed to start), and the
/// copies the group keeps. A model shared with its starter's own computers only is left out
/// for the others.
pub async fn list(
    State(s): State<Arc<AppState>>,
    user: UserAuth,
    Path(room): Path<Uuid>,
) -> ApiResult<GroupModels> {
    let role = crate::routes::jobs::room_role(&s, room, &user).await?;
    let rows = sqlx::query(
        r#"SELECT j.id, j.name, j.state, j.stop_requested_at IS NOT NULL, j.spec, j.submitter_id,
                a.display_name, d.name, j.created_at, j.started_at, j.waiting_reason, j.error,
                dl.id, dl.state, dl.progress, dl.waiting_reason, m.value, m.step
         FROM jobs j
           JOIN accounts a ON a.id = j.submitter_id
           LEFT JOIN devices d ON d.id = j.lease_holder
           LEFT JOIN jobs dl ON dl.room_id = j.room_id AND dl.id::text =
             jsonb_path_query_first(j.spec, '$.objects[*] ? (@.name == "model").scope') #>> '{}'
           LEFT JOIN LATERAL (SELECT value, step FROM job_metrics
                              WHERE job_id = j.id AND name = 'tokens_per_second'
                              ORDER BY step DESC LIMIT 1) m ON true
         WHERE j.room_id = $1 AND j.parent_id IS NULL AND starts_with(j.name, $3)
           AND jsonb_typeof(j.spec->'service') = 'object'
           AND (j.submitter_id = $2 OR j.spec #>> '{service,share}' = 'group')
           AND (j.state NOT IN ('SUCCEEDED','FAILED','CANCELLED')
                OR (j.state = 'FAILED' AND j.finished_at > now() - interval '1 hour'
                    AND NOT EXISTS (SELECT 1 FROM jobs n WHERE n.room_id = j.room_id
                                    AND n.name = j.name AND n.created_at > j.created_at)))
         ORDER BY j.created_at DESC LIMIT 50"#,
    )
    .bind(room)
    .bind(user.account_id.0)
    .bind(SERVER)
    .fetch_all(&s.pool)
    .await?;
    let mut servers = Vec::with_capacity(rows.len());
    for r in rows {
        let spec: JobSpec = serde_json::from_value(r.get(4)).map_err(anyhow::Error::from)?;
        let mine = r.get::<Uuid, _>(5) == user.account_id.0;
        let share = spec.service.map(|s| s.share).unwrap_or_default();
        let download = r
            .get::<Option<Uuid>, _>(12)
            .zip(r.get::<Option<String>, _>(13))
            .map(|(id, st)| ModelDownload {
                id: JobId(id),
                state: state(&st),
                progress: r
                    .get::<Option<serde_json::Value>, _>(14)
                    .and_then(|v| serde_json::from_value::<JobProgress>(v).ok()),
                waiting_reason: r.get(15),
            });
        servers.push(ModelServer {
            id: JobId(r.get(0)),
            model: r.get::<String, _>(1)[SERVER.len()..].to_string(),
            state: state(&r.get::<String, _>(2)),
            stopping: r.get(3),
            share,
            started_by: r.get(6),
            mine,
            can_use: mine || (share == ServiceShare::Group && role != RoomRole::Viewer),
            can_stop: mine || role.can_manage(),
            device_name: r.get(7),
            created_at: r.get(8),
            started_at: r.get(9),
            waiting_reason: r.get(10),
            error: r.get(11),
            download,
            cpu_millicores: spec.resources.cpu_millicores,
            memory_bytes: spec.resources.memory_bytes,
            vram_bytes: spec.resources.gpu.as_ref().map(|g| g.vram_bytes),
            tokens_per_second: r.get(16),
            answers: r.get::<Option<i64>, _>(17).map(|n| n.max(0) as u64),
        });
    }

    // The newest copy of each model that a computer of the group still holds.
    let rows = sqlx::query(
        "SELECT DISTINCT ON (j.name) j.id, j.name, j.result, o.size_bytes, j.submitter_id,
                array(SELECT d.name FROM object_replicas r JOIN devices d ON d.id = r.device_id
                      WHERE r.object_id = o.id AND r.manifest_hash = o.manifest_hash
                        AND d.revoked_at IS NULL ORDER BY d.name),
                GREATEST(j.finished_at, u.last), COALESCE(u.active, false)
         FROM objects o
           JOIN jobs j ON j.id = o.scope_job
           LEFT JOIN LATERAL (
             SELECT max(k.finished_at) AS last,
                    bool_or(k.state NOT IN ('SUCCEEDED','FAILED','CANCELLED')) AS active
             FROM jobs k WHERE k.room_id = j.room_id
               AND k.spec->'objects' @> jsonb_build_array(jsonb_build_object('scope', j.id, 'name', o.name))
           ) u ON true
         WHERE j.room_id = $1 AND j.state = 'SUCCEEDED' AND starts_with(j.name, $2) AND o.name = $3
           AND EXISTS (SELECT 1 FROM object_replicas r WHERE r.object_id = o.id
                       AND r.manifest_hash = o.manifest_hash)
         ORDER BY j.name, j.created_at DESC",
    )
    .bind(room)
    .bind(DOWNLOAD)
    .bind(OBJECT)
    .fetch_all(&s.pool)
    .await?;
    let copies = rows
        .into_iter()
        .map(|r| {
            let result: Option<serde_json::Value> = r.get(2);
            let in_use: bool = r.get(7);
            let last_used_at: Option<DateTime<Utc>> = r.get(6);
            ModelCopy {
                model: r.get::<String, _>(1)[DOWNLOAD.len()..].to_string(),
                download: JobId(r.get(0)),
                revision: result
                    .as_ref()
                    .and_then(|v| v.get("revision")?.as_str())
                    .map(str::to_string),
                size_bytes: r.get::<i64, _>(3).max(0) as u64,
                computers: r.get(5),
                in_use,
                last_used_at,
                kept_until: last_used_at
                    .filter(|_| !in_use)
                    .map(|at| at + chrono::Duration::days(KEEP_UNUSED_DAYS)),
                can_remove: role.can_manage() || r.get::<Uuid, _>(4) == user.account_id.0,
            }
        })
        .collect();
    let taught = Some(taught(&s, room, user.account_id.0, role).await?);
    Ok(Json(GroupModels {
        servers,
        copies,
        taught,
    }))
}

/// The models being taught, the ones the group keeps, and those that failed within a day.
async fn taught(
    s: &AppState,
    room: Uuid,
    account: Uuid,
    role: RoomRole,
) -> Result<Vec<TaughtModel>, AppError> {
    let rows = sqlx::query(
        r#"SELECT j.id, j.name, j.state, j.progress, j.waiting_reason, j.error, j.submitter_id,
                a.display_name, d.name, j.created_at, j.started_at, j.finished_at, j.result,
                j.spec->'command', dl.id, dl.state, dl.progress, dl.waiting_reason, o.size_bytes,
                array(SELECT h.name FROM object_replicas r JOIN devices h ON h.id = r.device_id
                      WHERE r.object_id = o.id AND r.manifest_hash = o.manifest_hash
                        AND h.revoked_at IS NULL ORDER BY h.name),
                EXISTS (SELECT 1 FROM jobs k WHERE k.room_id = j.room_id
                          AND k.state NOT IN ('SUCCEEDED','FAILED','CANCELLED')
                          AND k.spec->'objects' @> jsonb_build_array(jsonb_build_object('scope', j.id, 'name', $3::text))),
                array(SELECT d2.name FROM jobs h JOIN devices d2 ON d2.id = h.lease_holder
                      WHERE h.room_id = j.room_id AND h.state IN ('RUNNING','CHECKPOINTING','MIGRATING')
                        AND h.spec #>> '{team,helps}' = j.id::text ORDER BY d2.name)
         FROM jobs j
           JOIN accounts a ON a.id = j.submitter_id
           LEFT JOIN devices d ON d.id = j.lease_holder
           LEFT JOIN jobs dl ON dl.room_id = j.room_id AND dl.id::text =
             jsonb_path_query_first(j.spec, '$.objects[*] ? (@.name == "model").scope') #>> '{}'
           LEFT JOIN objects o ON o.scope_job = j.id AND o.name = $3
         WHERE j.room_id = $1 AND j.parent_id IS NULL AND starts_with(j.name, $2)
           AND CASE j.state WHEN 'SUCCEEDED' THEN o.id IS NOT NULL WHEN 'CANCELLED' THEN false
                 WHEN 'FAILED' THEN j.finished_at > now() - interval '1 day'
                   AND NOT EXISTS (SELECT 1 FROM jobs n WHERE n.room_id = j.room_id
                                   AND n.name = j.name AND n.created_at > j.created_at)
                 ELSE true END
         ORDER BY j.created_at DESC LIMIT 100"#,
    )
    .bind(room)
    .bind(TEACH)
    .bind(TAUGHT)
    .fetch_all(&s.pool)
    .await?;
    let progress = |v: Option<serde_json::Value>| {
        v.and_then(|v| serde_json::from_value::<JobProgress>(v).ok())
    };
    Ok(rows
        .into_iter()
        .map(|r| {
            let mine = r.get::<Uuid, _>(6) == account;
            let command: Vec<String> = r
                .get::<Option<serde_json::Value>, _>(13)
                .and_then(|v| serde_json::from_value(v).ok())
                .unwrap_or_default();
            TaughtModel {
                name: r.get::<String, _>(1)[TEACH.len()..].to_string(),
                base: command
                    .iter()
                    .skip_while(|a| *a != "--base")
                    .nth(1)
                    .cloned()
                    .unwrap_or_default(),
                job: JobId(r.get(0)),
                state: state(&r.get::<String, _>(2)),
                progress: progress(r.get(3)),
                waiting_reason: r.get(4),
                error: r.get(5),
                download: r
                    .get::<Option<Uuid>, _>(14)
                    .zip(r.get::<Option<String>, _>(15))
                    .map(|(id, st)| ModelDownload {
                        id: JobId(id),
                        state: state(&st),
                        progress: progress(r.get(16)),
                        waiting_reason: r.get(17),
                    }),
                taught_by: r.get(7),
                mine,
                can_remove: mine || role.can_manage(),
                device_name: r.get(8),
                helpers: r.get(21),
                created_at: r.get(9),
                started_at: r.get(10),
                finished_at: r.get(11),
                size_bytes: r.get::<Option<i64>, _>(18).map(|n| n.max(0) as u64),
                computers: r.get(19),
                in_use: r.get(20),
                result: r.get(12),
            }
        })
        .collect())
}

/// Ask for a second copy of every taught model that only one computer holds: what a laptop
/// learned must not be gone with the laptop. Asked again after an hour if nothing came of it.
pub(crate) async fn keep_second_copies(s: &AppState) -> Result<usize, AppError> {
    let mut tx = s.pool.begin().await?;
    let rows = sqlx::query(
        "SELECT o.id, encode(o.manifest_hash, 'hex'), h.id, t.id
         FROM objects o JOIN jobs j ON j.id = o.scope_job
           JOIN object_replicas r ON r.object_id = o.id AND r.manifest_hash = o.manifest_hash
           JOIN devices h ON h.id = r.device_id AND h.revoked_at IS NULL AND h.last_seen_at > $3
           CROSS JOIN LATERAL (
             SELECT d.id FROM room_devices rd JOIN devices d ON d.id = rd.device_id
               JOIN sharing_policies sp ON sp.device_id = d.id
             WHERE rd.room_id = j.room_id AND d.id <> h.id AND d.revoked_at IS NULL
               AND d.last_seen_at > $3 AND COALESCE((sp.policy->>'enabled')::boolean, false)
             ORDER BY d.id LIMIT 1) t
         WHERE o.name = $2 AND starts_with(j.name, $1) AND j.state = 'SUCCEEDED'
           AND NOT EXISTS (SELECT 1 FROM object_replicas x JOIN devices d ON d.id = x.device_id
                           WHERE x.object_id = o.id AND x.manifest_hash = o.manifest_hash
                             AND x.device_id <> h.id AND d.revoked_at IS NULL)
           AND NOT EXISTS (SELECT 1 FROM device_commands c
                           WHERE c.command->>'type' = 'replicate_object'
                             AND c.command->>'object_id' = o.id::text
                             AND c.created_at > now() - interval '1 hour')
         LIMIT 20",
    )
    .bind(TEACH)
    .bind(TAUGHT)
    .bind(Utc::now() - s.config.online_window)
    .fetch_all(&mut *tx)
    .await?;
    let mut asked = Vec::with_capacity(rows.len());
    for r in rows {
        let target = DeviceId(r.get(3));
        crate::routes::migration::enqueue(
            &mut tx,
            target,
            &DeviceCommand::ReplicateObject {
                object_id: r.get(0),
                manifest_hash: r.get(1),
                holders: vec![DeviceId(r.get(2))],
            },
        )
        .await?;
        asked.push(target);
    }
    tx.commit().await?;
    for d in &asked {
        s.notifier.wake(*d);
    }
    Ok(asked.len())
}

/// `DELETE /v1/rooms/{id}/models/{job}`: let go of the group's copy of a model, by the job that
/// downloaded it, or of a taught model, by the job that taught it. Its computers delete the
/// files with their next collection pass.
pub async fn remove(
    State(s): State<Arc<AppState>>,
    user: UserAuth,
    Path((room, download)): Path<(Uuid, Uuid)>,
) -> ApiResult<serde_json::Value> {
    let role = crate::routes::jobs::room_role(&s, room, &user).await?;
    let mut tx = s.pool.begin().await?;
    let row: Option<(String, Uuid, String)> = sqlx::query_as(
        "SELECT j.name, j.submitter_id, o.name FROM jobs j JOIN objects o ON o.scope_job = j.id
         WHERE j.id = $1 AND j.room_id = $2 AND ((starts_with(j.name, $3) AND o.name = $4)
           OR (starts_with(j.name, $5) AND o.name = $6)) FOR UPDATE OF o",
    )
    .bind(download)
    .bind(room)
    .bind(DOWNLOAD)
    .bind(OBJECT)
    .bind(TEACH)
    .bind(TAUGHT)
    .fetch_optional(&mut *tx)
    .await?;
    let Some((name, submitter, object)) = row else {
        return Err(AppError::not_found("the group has no such model"));
    };
    let taught = object == TAUGHT;
    if submitter != user.account_id.0 && !role.can_manage() {
        return Err(AppError::forbidden(if taught {
            "only the person who taught a model or a group manager can remove it"
        } else {
            "only the person who downloaded a model or a group manager can remove it"
        }));
    }
    let used: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM jobs k WHERE k.room_id = $2
           AND k.state NOT IN ('SUCCEEDED','FAILED','CANCELLED')
           AND k.spec->'objects' @> jsonb_build_array(jsonb_build_object('scope', $1::uuid, 'name', $3::text)))",
    )
    .bind(download)
    .bind(room)
    .bind(&object)
    .fetch_one(&mut *tx)
    .await?;
    if used {
        return Err(AppError::conflict(
            "That model is in use. Stop it first, then remove it.",
        ));
    }
    // Every copy of a downloaded model, also one an earlier download left behind. Of taught ones
    // only this: another may have the same name, and cannot be made again.
    sqlx::query(
        "DELETE FROM objects o USING jobs j WHERE j.id = o.scope_job AND j.room_id = $1
           AND j.name = $2 AND o.name = $3 AND (NOT $4 OR j.id = $5)
           AND NOT EXISTS (SELECT 1 FROM jobs k WHERE k.room_id = j.room_id
                           AND k.state NOT IN ('SUCCEEDED','FAILED','CANCELLED')
                           AND k.spec->'objects' @> jsonb_build_array(jsonb_build_object('scope', j.id, 'name', o.name)))",
    )
    .bind(room)
    .bind(&name)
    .bind(&object)
    .bind(taught)
    .bind(download)
    .execute(&mut *tx)
    .await?;
    audit::append_tx(
        &mut tx,
        Event {
            actor_account: Some(user.account_id),
            actor_device: None,
            action: "model.remove",
            target: Some(format!("job:{download}")),
            detail: serde_json::json!({ "model": &name[if taught { TEACH } else { DOWNLOAD }.len()..] }),
        },
    )
    .await?;
    tx.commit().await?;
    Ok(Json(serde_json::json!({ "removed": true })))
}
