//! Jobs (users) and executions (devices). Every device-side mutation is conditional on
//! `(job, epoch, lease_holder)`: a fenced worker gets `409 STALE_EPOCH` and must stop.

use crate::AppState;
use crate::audit::{self, Event};
use crate::auth::{DeviceAuth, UserAuth};
use crate::error::{ApiResult, AppError};
use crate::placement;
use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use chrono::{DateTime, Utc};
use nc_api::codes;
use nc_api::control::*;
use nc_core::job::{JobKind, JobSpec, JobState, Priority};
use nc_core::{AccountId, DeviceId, Epoch, JobId, RoomId};
use serde::Deserialize;
use sqlx::Row;
use std::sync::Arc;

const LOG_TAIL: usize = 200;

fn stale() -> AppError {
    AppError::new(
        StatusCode::CONFLICT,
        codes::STALE_EPOCH,
        "execution is no longer current (fenced)",
    )
}

pub(crate) async fn room_role(
    s: &AppState,
    room: uuid::Uuid,
    user: &UserAuth,
) -> Result<RoomRole, AppError> {
    room_role_for(s, room, user.account_id).await
}

pub(crate) async fn room_role_for(
    s: &AppState,
    room: uuid::Uuid,
    account: AccountId,
) -> Result<RoomRole, AppError> {
    sqlx::query("SELECT role FROM room_members WHERE room_id = $1 AND account_id = $2")
        .bind(room)
        .bind(account.0)
        .fetch_optional(&s.pool)
        .await?
        .and_then(|r| RoomRole::parse(&r.get::<String, _>(0)))
        .ok_or_else(|| AppError::not_found("room not found"))
}

/// Device credentials only grant input access for a live assignment or an active
/// migration to this device. Membership is required in either case.
pub(crate) async fn execution_inputs(
    s: &AppState,
    job: uuid::Uuid,
    device: DeviceId,
) -> Result<(uuid::Uuid, nc_core::job::JobSpec), AppError> {
    let r = sqlx::query(
        "SELECT j.room_id, j.spec FROM jobs j
         JOIN room_devices rd ON rd.room_id = j.room_id AND rd.device_id = $2
         WHERE j.id = $1 AND j.state IN ('SCHEDULED','RUNNING','CHECKPOINTING','MIGRATING')
           AND j.lease_expires_at > clock_timestamp() - $3::interval
           AND (j.lease_holder = $2 OR EXISTS (
               SELECT 1 FROM migrations m WHERE m.job_id = j.id AND m.dest_device = $2
               AND m.from_epoch = j.current_epoch
               AND m.state IN ('DEST_PREPARING','CHECKPOINTING','TRANSFERRING','VERIFYING','RESTORING','DEST_READY')
           ))",
    )
    .bind(job)
    .bind(device.0)
    .bind(lease_grace(s))
    .fetch_optional(&s.pool)
    .await?
    .ok_or_else(|| AppError::not_found("No current assignment for these job inputs."))?;
    Ok((
        r.get(0),
        serde_json::from_value(r.get(1)).map_err(anyhow::Error::from)?,
    ))
}

pub(crate) fn lease_grace(s: &AppState) -> String {
    format!("{} milliseconds", s.config.lease_grace.num_milliseconds())
}

pub async fn submit(
    State(s): State<Arc<AppState>>,
    user: UserAuth,
    Path(room): Path<uuid::Uuid>,
    Json(req): Json<SubmitJobRequest>,
) -> ApiResult<JobView> {
    submit_for(&s, user.account_id, room, req).await.map(Json)
}

/// Where a job would run and roughly how long it would take, without submitting it.
#[derive(Debug, serde::Serialize)]
pub struct EstimateResponse {
    /// The scheduler's decision for the job as it is now: chosen device, per-candidate
    /// estimated completion time (ECT) terms and rejections.
    pub decision: nc_scheduler::Decision,
    /// The submitter gave a reference runtime, so ECT includes compute time. Without it the
    /// ECT covers only queueing, transfer and startup.
    pub runtime_known: bool,
    /// Partitions, batch items or trials the job fans out to (0 = one task).
    pub tasks: u32,
    /// For an automatic split: how many partitions it would run as now, and why.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub split: Option<nc_scheduler::SplitChoice>,
    /// Its packages would have to be installed first and no computer can do that now: what it
    /// would say while it waits.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub packages_wait: Option<String>,
}

/// An automatic split (`max_partitions` without `partitions`): choose the number of
/// partitions from the room's computers as they are now. `None` for every other job.
async fn choose_split(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    s: &AppState,
    room: uuid::Uuid,
    spec: &nc_core::job::JobSpec,
    submitter: Option<DeviceId>,
) -> anyhow::Result<Option<nc_scheduler::SplitChoice>> {
    let Some(max) = spec.max_partitions.filter(|_| spec.partitions.is_none()) else {
        return Ok(None);
    };
    // One partition's resources and choice of computers, with the whole job's runtime.
    let one = spec.stage(JobKind::Partition, 0);
    let candidates = placement::load_candidates(tx, s, room, &one, None).await?;
    Ok(Some(nc_scheduler::choose_partitions(
        &nc_scheduler::JobRequest {
            spec: &one,
            excluded: &[],
            submitter_device: submitter,
            input_bytes: 0,
        },
        &candidates,
        max,
        spec.reduce,
    )))
}

/// Dry-run placement for the job composer. Read-only: it writes nothing, reserves nothing
/// and is not audited. Only members who may submit to the room can ask.
pub async fn estimate(
    State(s): State<Arc<AppState>>,
    user: UserAuth,
    Path(room): Path<uuid::Uuid>,
    Json(req): Json<SubmitJobRequest>,
) -> ApiResult<EstimateResponse> {
    if !room_role_for(&s, room, user.account_id).await?.can_submit() {
        return Err(AppError::forbidden("viewers cannot submit jobs"));
    }
    req.spec.validate().map_err(AppError::invalid)?;
    // Only the caller's own device counts as the submitter (LOCAL/REMOTE semantics).
    let submitter = match req.submitter_device {
        Some(d) => sqlx::query("SELECT 1 FROM devices WHERE id = $1 AND owner_id = $2")
            .bind(d.0)
            .bind(user.account_id.0)
            .fetch_optional(&s.pool)
            .await?
            .map(|_| d),
        None => None,
    };
    // A split job is never placed itself: estimate one of its pieces, which carry its
    // resources and its choice of computers.
    let spec = if req.spec.partitions.is_some() || req.spec.max_partitions.is_some() {
        req.spec.stage(JobKind::Partition, 0)
    } else {
        req.spec.clone()
    };
    let mut tx = s.pool.begin().await?;
    let candidates = placement::load_candidates(&mut tx, &s, room, &spec, None).await?;
    let split = choose_split(&mut tx, &s, room, &req.spec, submitter).await?;
    let request = nc_scheduler::JobRequest {
        spec: &spec,
        excluded: &[],
        submitter_device: submitter,
        input_bytes: 0,
    };
    let packages_wait =
        crate::environments::blocked(&s, &mut tx, room, &request, &candidates).await?;
    tx.rollback().await?;
    let decision = nc_scheduler::place(&request, &candidates);
    Ok(Json(EstimateResponse {
        decision,
        runtime_known: req.spec.estimate.reference_runtime_s.is_some(),
        tasks: split
            .as_ref()
            .map_or(req.spec.partitions.unwrap_or(0), |c| c.partitions),
        split,
        packages_wait,
    }))
}

pub(crate) async fn submit_for(
    s: &AppState,
    owner: AccountId,
    room: uuid::Uuid,
    req: SubmitJobRequest,
) -> Result<JobView, AppError> {
    submit_with_workers(s, owner, room, req, &[]).await
}

pub(crate) async fn submit_with_workers(
    s: &AppState,
    owner: AccountId,
    room: uuid::Uuid,
    mut req: SubmitJobRequest,
    workers: &[DeviceId],
) -> Result<JobView, AppError> {
    let role = room_role_for(s, room, owner).await?;
    if !role.can_submit() {
        return Err(AppError::forbidden("viewers cannot submit jobs"));
    }
    // High priority goes ahead of everyone's work, so the group's managers decide it.
    if req.spec.priority == Priority::High && !role.can_manage() {
        return Err(AppError::forbidden(
            "Only the group's owner and admins can submit high-priority jobs.",
        ));
    }
    req.spec.validate().map_err(AppError::invalid)?;
    if let Some((name, _)) = req.spec.env.iter().find(|(_, v)| *v == HIDDEN) {
        return Err(AppError::invalid(format!(
            "{name} of that job is hidden from you: give your own value, or ask who started the job to run it again."
        )));
    }
    if req.spec.installs.is_some() {
        return Err(AppError::invalid(
            "List the job's packages in `packages`; the group installs them.",
        ));
    }
    if let Some(d) = req.submitter_device {
        let owned = sqlx::query("SELECT 1 FROM devices WHERE id = $1 AND owner_id = $2")
            .bind(d.0)
            .bind(owner.0)
            .fetch_optional(&s.pool)
            .await?
            .is_some();
        if !owned {
            return Err(AppError::forbidden(
                "submitter_device must be one of your devices",
            ));
        }
    }
    let id = req.request_id.unwrap_or_default();
    if req.request_id.is_some()
        && let Some(existing) = submitted_job(s, id, room, owner.0).await?
    {
        return Ok(existing);
    }
    let mut tx = s.pool.begin().await?;
    crate::objects::validate_scopes(&mut tx, room, &req.spec).await?;
    crate::pipelines::validate(&mut tx, room, &req.spec).await?;
    crate::teams::validate(&mut tx, room, owner, &req.spec).await?;
    crate::workspaces::prepare(&mut tx, room, id, &mut req.spec, &req.files).await?;
    // An automatic split is decided now; the stored job carries the chosen `partitions`.
    let split = choose_split(&mut tx, s, room, &req.spec, req.submitter_device).await?;
    if let Some(c) = &split {
        req.spec.partitions = Some(c.partitions);
    }
    // A DISTRIBUTED job becomes a group (never placed) and one ordinary job per partition.
    let partitions = req.spec.partitions.unwrap_or(0);
    let group = partitions >= 2 || req.spec.plan.is_some() || req.spec.max_partitions.is_some();
    let inserted = sqlx::query(
        "INSERT INTO jobs(id, room_id, submitter_id, submitter_device, name, spec, state, max_retries, kind, started_at)
         VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9, CASE WHEN $9 = 'group' THEN now() END)
         ON CONFLICT (id) DO NOTHING",
    )
    .bind(id.0)
    .bind(room)
    .bind(owner.0)
    .bind(req.submitter_device.map(|d| d.0))
    .bind(req.spec.name.trim())
    .bind(serde_json::to_value(&req.spec).map_err(anyhow::Error::from)?)
    .bind(if group { "RUNNING" } else { "PENDING" })
    .bind(req.spec.max_retries as i32)
    .bind(if group { "group" } else { "single" })
    .execute(&mut *tx)
    .await?
    .rows_affected();
    if inserted == 0 {
        tx.rollback().await?;
        return submitted_job(s, id, room, owner.0)
            .await?
            .ok_or_else(|| AppError::conflict("The submission ID is already in use."));
    }
    crate::workspaces::save_project(&mut tx, room, id, &req.files).await?;
    // Its packages (ADR-0029): installed once for the group, before it (or its stages) run.
    let install =
        crate::environments::submitted(&mut tx, room, owner, req.submitter_device, &req.spec)
            .await?;
    if let Some(c) = &split {
        // Shown as the group's decision: how many partitions, and why.
        let decision = nc_scheduler::Decision {
            chosen: None,
            gpu_index: None,
            mode: nc_core::job::ExecutionMode::Distributed,
            summary: c.summary.clone(),
            candidates: Vec::new(),
        };
        sqlx::query("INSERT INTO scheduler_decisions(job_id, chosen_device, decision, latency_us) VALUES($1, NULL, $2, 0)")
            .bind(id.0)
            .bind(serde_json::to_value(&decision).map_err(anyhow::Error::from)?)
            .execute(&mut *tx)
            .await?;
    }
    let mut stages = Vec::new();
    for i in 0..if group { partitions } else { 0 } {
        stages.push(
            crate::groups::insert_stage(
                &mut tx,
                id.0,
                room,
                owner,
                req.submitter_device,
                &req.spec,
                nc_core::job::JobKind::Partition,
                i,
                workers.get(i as usize).copied(),
            )
            .await?,
        );
    }
    audit::append_tx(
        &mut tx,
        Event {
            actor_account: Some(owner),
            actor_device: req.submitter_device,
            action: "job.submit",
            target: Some(format!("room:{room}")),
            detail: serde_json::json!({ "job": id, "image": req.spec.image, "partitions": req.spec.partitions }),
        },
    )
    .await?;
    tx.commit().await?;
    if let Some(j) = install
        && let Err(e) = placement::try_place(s, j).await
    {
        tracing::warn!(job = %j, error = ?e, "initial install placement deferred");
    }
    // Place immediately (the background loop retries if nothing is eligible yet).
    if stages.is_empty()
        && let Err(e) = placement::try_place(s, id).await
    {
        tracing::warn!(job = %id, error = ?e, "initial job placement deferred");
    }
    for st in stages {
        if let Err(e) = placement::try_place(s, JobId(st)).await {
            tracing::warn!(job = %st, error = ?e, "initial partition placement deferred");
        }
    }
    view(s, id.0).await
}

async fn submitted_job(
    s: &AppState,
    id: JobId,
    room: uuid::Uuid,
    owner: uuid::Uuid,
) -> Result<Option<JobView>, AppError> {
    let scope: Option<(uuid::Uuid, uuid::Uuid)> =
        sqlx::query_as("SELECT room_id,submitter_id FROM jobs WHERE id=$1")
            .bind(id.0)
            .fetch_optional(&s.pool)
            .await?;
    match scope {
        Some(found) if found == (room, owner) => view(s, id.0).await.map(Some),
        Some(_) => Err(AppError::conflict("The submission ID is already in use.")),
        None => Ok(None),
    }
}

pub async fn history(
    State(s): State<Arc<AppState>>,
    user: UserAuth,
    Path(room): Path<uuid::Uuid>,
    Query(q): Query<JobListQuery>,
) -> ApiResult<Vec<JobHistoryItem>> {
    room_role(&s, room, &user).await?;
    let rows = sqlx::query(
        "SELECT j.id,j.name,j.state,j.current_epoch,j.progress,j.created_at,a.email,j.waiting_reason,
                (j.spec->>'partitions')::int, j.spec #>> '{plan,kind}',
                COALESCE(d.name,(SELECT wd.name FROM job_executions e JOIN devices wd ON wd.id=e.device_id
                                 WHERE e.job_id=j.id ORDER BY e.epoch DESC LIMIT 1)),
                j.spec->>'image'
         FROM jobs j JOIN accounts a ON a.id=j.submitter_id LEFT JOIN devices d ON d.id=j.lease_holder
         WHERE j.room_id=$1 AND j.parent_id IS NULL
           AND ($2::uuid IS NULL OR (j.created_at,j.id) < (SELECT created_at,id FROM jobs WHERE id=$2 AND room_id=$1))
           AND (NOT $4 OR (j.spec->>'image' LIKE '%/worker-pytorch%' AND NOT j.spec ? 'service' AND j.spec->'estimate'->>'class' <> 'install'))
         ORDER BY j.created_at DESC,j.id DESC LIMIT $3",
    ).bind(room).bind(q.before.map(|i| i.0)).bind(q.limit.unwrap_or(30).clamp(1,100)).bind(q.pytorch.unwrap_or(false))
        .fetch_all(&s.pool).await?;
    Ok(Json(
        rows.into_iter()
            .map(|r| JobHistoryItem {
                id: JobId(r.get(0)),
                name: r.get(1),
                state: JobState::parse(&r.get::<String, _>(2)).unwrap_or(JobState::Failed),
                epoch: Epoch(r.get::<i64, _>(3) as u64),
                progress: r
                    .get::<Option<serde_json::Value>, _>(4)
                    .and_then(|v| serde_json::from_value(v).ok()),
                created_at: r.get(5),
                submitter_email: r.get(6),
                waiting_reason: r.get(7),
                partitions: r.get::<Option<i32>, _>(8).map(|n| n as u32),
                plan_kind: r.get(9),
                device_name: r.get(10),
                image: r.get(11),
            })
            .collect(),
    ))
}

#[derive(Deserialize)]
pub struct ListQuery {
    limit: Option<i64>,
}

pub async fn list(
    State(s): State<Arc<AppState>>,
    user: UserAuth,
    Path(room): Path<uuid::Uuid>,
    Query(q): Query<ListQuery>,
) -> ApiResult<Vec<JobView>> {
    let role = room_role(&s, room, &user).await?;
    let jobs: Vec<(uuid::Uuid, uuid::Uuid)> = sqlx::query_as(
        "SELECT id, submitter_id FROM jobs WHERE room_id = $1 ORDER BY created_at DESC LIMIT $2",
    )
    .bind(room)
    .bind(q.limit.unwrap_or(50).clamp(1, 200))
    .fetch_all(&s.pool)
    .await?;
    let mut out = Vec::with_capacity(jobs.len());
    for (id, submitter) in jobs {
        let mut v = view(&s, id).await?;
        if submitter != user.account_id.0 {
            hide_secrets(&mut v.spec, role);
        }
        out.push(v);
    }
    Ok(Json(out))
}

pub async fn get(
    State(s): State<Arc<AppState>>,
    user: UserAuth,
    Path(id): Path<uuid::Uuid>,
) -> ApiResult<JobView> {
    view_as(&s, id, user.account_id).await.map(Json)
}

pub async fn cancel(
    State(s): State<Arc<AppState>>,
    user: UserAuth,
    Path(id): Path<uuid::Uuid>,
) -> ApiResult<JobView> {
    cancel_for(&s, user.account_id, id).await.map(Json)
}

/// Cancel a job (and the stages of a DISTRIBUTED one) for its submitter or a group manager.
pub(crate) async fn cancel_for(
    s: &AppState,
    account: AccountId,
    id: uuid::Uuid,
) -> Result<JobView, AppError> {
    cancel_because(s, account, id, None).await
}

/// Cancel a job and say why, where it was not a person who did.
pub(crate) async fn cancel_because(
    s: &AppState,
    account: AccountId,
    id: uuid::Uuid,
    why: Option<&str>,
) -> Result<JobView, AppError> {
    let row = sqlx::query(
        "SELECT room_id, submitter_id, lease_holder, current_epoch FROM jobs WHERE id = $1",
    )
    .bind(id)
    .fetch_optional(&s.pool)
    .await?
    .ok_or_else(|| AppError::not_found("job not found"))?;
    let (room, submitter, holder, epoch): (uuid::Uuid, uuid::Uuid, Option<uuid::Uuid>, i64) =
        (row.get(0), row.get(1), row.get(2), row.get(3));
    let mut holders = Vec::new();
    let role = room_role_for(s, room, account).await?;
    if submitter != account.0 && !role.can_manage() {
        return Err(AppError::forbidden(
            "only the submitter or a room manager can cancel",
        ));
    }
    let mut tx = s.pool.begin().await?;
    let n = sqlx::query(
        "UPDATE jobs SET state = 'CANCELLED', lease_holder = NULL, lease_expires_at = NULL,
                finished_at = now(), updated_at = now(), error = COALESCE($2, error)
         WHERE id = $1 AND state NOT IN ('SUCCEEDED','FAILED','CANCELLED')",
    )
    .bind(id)
    .bind(why)
    .execute(&mut *tx)
    .await?
    .rows_affected();
    let mut wake = Vec::new();
    if n == 1 {
        sqlx::query("UPDATE job_executions SET state = 'CANCELLED', ended_at = now(), reason = 'cancelled by user' WHERE job_id = $1 AND epoch = $2 AND state IN ('GRANTED','RUNNING')")
            .bind(id)
            .bind(epoch)
            .execute(&mut *tx)
            .await?;
        wake = crate::routes::migration::abandon_for_job(&mut tx, id, "job cancelled").await?;
        // A DISTRIBUTED job: cancel its stages too.
        holders = crate::groups::cancel_stages(&mut tx, id, "group cancelled by user").await?;
        audit::append_tx(
            &mut tx,
            Event {
                actor_account: Some(account),
                actor_device: None,
                action: "job.cancel",
                target: Some(format!("job:{id}")),
                detail: serde_json::json!({ "epoch": epoch }),
            },
        )
        .await?;
    }
    tx.commit().await?;
    if let Some(h) = holder {
        s.notifier.wake(DeviceId(h)); // fast fencing via the long-poll `valid` set
    }
    for d in wake.into_iter().chain(holders) {
        s.notifier.wake(d);
    }
    view_as(s, id, account).await
}

// ---------------------------------------------------------------- device side

#[derive(Deserialize)]
pub struct PollQuery {
    wait: Option<u64>,
}

async fn assignments_now(
    s: &AppState,
    device: uuid::Uuid,
) -> Result<AssignmentsResponse, AppError> {
    let rows = sqlx::query(
        "SELECT j.id, j.current_epoch, j.spec, e.gpu_index, e.state, j.lease_expires_at
         FROM jobs j JOIN job_executions e ON e.job_id = j.id AND e.epoch = j.current_epoch
         WHERE j.lease_holder = $1 AND j.state IN ('SCHEDULED','RUNNING','CHECKPOINTING','MIGRATING')",
    )
    .bind(device)
    .fetch_all(&s.pool)
    .await?;
    let mut out = AssignmentsResponse {
        assignments: Vec::new(),
        commands: crate::routes::migration::pending_commands(s, device).await?,
        valid: Vec::new(),
    };
    for r in rows {
        let job = JobId(r.get(0));
        let epoch = Epoch(r.get::<i64, _>(1) as u64);
        out.valid.push(ExecutionRef { job_id: job, epoch });
        if r.get::<String, _>(4) == "GRANTED" {
            let expires: DateTime<Utc> = r.get(5);
            let spec: nc_core::job::JobSpec =
                serde_json::from_value(r.get(2)).map_err(anyhow::Error::from)?;
            let restore = if spec.checkpoint.adapter.is_migratable() {
                crate::routes::migration::latest_restore_source(s, job.0).await?
            } else {
                None
            };
            out.assignments.push(Assignment {
                job_id: job,
                epoch,
                spec,
                gpu_index: r.get::<Option<i32>, _>(3).map(|g| g as u32),
                lease_ttl_ms: (expires - Utc::now()).num_milliseconds().max(0) as u64,
                restore,
            });
        }
    }
    Ok(out)
}

/// Long-poll: returns immediately if there are new grants, otherwise waits up to `wait`
/// seconds (capped) for a wake-up. Always returns the current `valid` set.
pub async fn assignments(
    State(s): State<Arc<AppState>>,
    dev: DeviceAuth,
    Path(id): Path<uuid::Uuid>,
    Query(q): Query<PollQuery>,
) -> ApiResult<AssignmentsResponse> {
    if dev.device_id.0 != id {
        return Err(AppError::forbidden("token does not belong to this device"));
    }
    let wait = std::time::Duration::from_secs(q.wait.unwrap_or(0)).min(s.config.long_poll);
    let notify = s.notifier.handle(dev.device_id);
    let first = assignments_now(&s, id).await?;
    if !first.assignments.is_empty() || wait.is_zero() {
        return Ok(Json(first));
    }
    let _ = tokio::time::timeout(wait, notify.notified()).await;
    assignments_now(&s, id).await.map(Json)
}

#[derive(Deserialize)]
pub struct ExecPath {
    job: uuid::Uuid,
    epoch: i64,
}

fn merge_tail(existing: serde_json::Value, add: &[String]) -> serde_json::Value {
    let mut v: Vec<String> = serde_json::from_value(existing).unwrap_or_default();
    v.extend(add.iter().map(|l| l.chars().take(2000).collect::<String>()));
    let skip = v.len().saturating_sub(LOG_TAIL);
    serde_json::json!(v[skip..])
}

/// CAS-renew the lease; optionally mark the execution RUNNING.
async fn renew_inner(
    s: &AppState,
    dev: &DeviceAuth,
    p: &ExecPath,
    req: &RenewRequest,
    starting: bool,
) -> Result<RenewResponse, AppError> {
    let mut tx = s.pool.begin().await?;
    let Some(row) = sqlx::query(
        "SELECT log_tail, stop_requested_at IS NOT NULL FROM jobs WHERE id = $1 AND current_epoch = $2 AND lease_holder = $3
           AND lease_expires_at > clock_timestamp() - $4::interval
           AND state IN ('SCHEDULED','RUNNING','CHECKPOINTING','MIGRATING') AND EXISTS (SELECT 1 FROM room_devices rd WHERE rd.room_id = jobs.room_id AND rd.device_id = $3) FOR UPDATE",
    )
    .bind(p.job)
    .bind(p.epoch)
    .bind(dev.device_id.0)
    .bind(lease_grace(s))
    .fetch_optional(&mut *tx)
    .await?
    else {
        return Err(stale());
    };
    let tail = merge_tail(row.get(0), &req.log_lines);
    let stop: bool = row.get(1);
    sqlx::query(
        "UPDATE jobs SET lease_expires_at = now() + $2::interval,
                state = CASE WHEN state = 'SCHEDULED' THEN 'RUNNING' ELSE state END,
                started_at = COALESCE(started_at, CASE WHEN $5 THEN now() END),
                progress = COALESCE($3, progress), log_tail = $4, waiting_reason = $6,
                updated_at = now()
         WHERE id = $1",
    )
    .bind(p.job)
    .bind(format!("{} seconds", s.config.lease_ttl.num_seconds()))
    .bind(
        req.progress
            .as_ref()
            .map(serde_json::to_value)
            .transpose()
            .map_err(anyhow::Error::from)?,
    )
    .bind(tail)
    .bind(starting)
    .bind(
        req.preparing
            .as_deref()
            .map(|p| p.chars().take(200).collect::<String>()),
    )
    .execute(&mut *tx)
    .await?;
    crate::experiments::record(&mut tx, p.job, &req.metrics).await?;
    if starting {
        sqlx::query("UPDATE job_executions SET state = 'RUNNING', started_at = now() WHERE job_id = $1 AND epoch = $2 AND state = 'GRANTED'")
            .bind(p.job)
            .bind(p.epoch)
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;
    Ok(RenewResponse {
        lease_ttl_ms: s.config.lease_ttl.num_milliseconds() as u64,
        stop,
    })
}

pub async fn start(
    State(s): State<Arc<AppState>>,
    dev: DeviceAuth,
    Path(p): Path<ExecPath>,
) -> ApiResult<RenewResponse> {
    renew_inner(&s, &dev, &p, &RenewRequest::default(), true)
        .await
        .map(Json)
}

pub async fn renew(
    State(s): State<Arc<AppState>>,
    dev: DeviceAuth,
    Path(p): Path<ExecPath>,
    Json(req): Json<RenewRequest>,
) -> ApiResult<RenewResponse> {
    renew_inner(&s, &dev, &p, &req, false).await.map(Json)
}

pub async fn complete(
    State(s): State<Arc<AppState>>,
    dev: DeviceAuth,
    Path(p): Path<ExecPath>,
    Json(req): Json<CompleteRequest>,
) -> ApiResult<JobView> {
    let mut tx = s.pool.begin().await?;
    let Some(row) = sqlx::query(
        "SELECT attempts, max_retries, log_tail, COALESCE((spec->>'collect_outputs')::boolean, false)
         FROM jobs WHERE id = $1 AND current_epoch = $2 AND lease_holder = $3
           AND lease_expires_at > clock_timestamp() - $4::interval
           AND state IN ('SCHEDULED','RUNNING','CHECKPOINTING','MIGRATING') AND EXISTS (SELECT 1 FROM room_devices rd WHERE rd.room_id = jobs.room_id AND rd.device_id = $3) FOR UPDATE",
    )
    .bind(p.job)
    .bind(p.epoch)
    .bind(dev.device_id.0)
    .bind(lease_grace(&s))
    .fetch_optional(&mut *tx)
    .await?
    else {
        return Err(stale());
    };
    let (attempts, max_retries): (i32, i32) = (row.get(0), row.get(1));
    let tail = merge_tail(row.get(2), &req.log_lines);
    crate::experiments::record(&mut tx, p.job, &req.metrics).await?;
    let ok = req.exit_code == 0 && !req.oom_killed;
    let exit = serde_json::json!({
        "exit_code": req.exit_code, "oom_killed": req.oom_killed, "error": req.error, "duration_ms": req.duration_ms
    });
    sqlx::query("UPDATE job_executions SET state = $3, ended_at = now(), exit = $4 WHERE job_id = $1 AND epoch = $2")
        .bind(p.job)
        .bind(p.epoch)
        .bind(if ok { "SUCCEEDED" } else { "FAILED" })
        .bind(&exit)
        .execute(&mut *tx)
        .await?;
    let error = (!ok).then(|| {
        if req.oom_killed {
            "out of memory (container exceeded its memory limit)".to_string()
        } else {
            req.error
                .clone()
                .unwrap_or_else(|| format!("exited with code {}", req.exit_code))
        }
    });
    // Out of memory is not tried again on the same device. Without another one that the job may
    // use, it would wait for ever.
    let elsewhere = !req.oom_killed
        || sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM jobs j JOIN room_devices rd ON rd.room_id = j.room_id
               WHERE j.id = $1 AND rd.device_id <> $2 AND rd.device_id <> ALL(j.excluded_devices)
                 AND j.spec->>'mode' IS DISTINCT FROM 'LOCAL'
                 AND COALESCE(j.spec->'placement'->>'pin_device', rd.device_id::text) = rd.device_id::text
                 AND (jsonb_array_length(COALESCE(j.spec->'placement'->'only_devices', '[]'::jsonb)) = 0
                      OR j.spec->'placement'->'only_devices' ? rd.device_id::text))",
        )
        .bind(p.job)
        .bind(dev.device_id.0)
        .fetch_one(&mut *tx)
        .await?;
    let (state, retry) = if ok {
        (JobState::Succeeded, false)
    } else if attempts <= max_retries && elsewhere {
        (JobState::Pending, true)
    } else {
        (JobState::Failed, false)
    };
    if !retry && row.get::<bool, _>(3) {
        crate::workspaces::save_outputs(
            &mut tx,
            p.job,
            &req.outputs,
            req.output_warning.as_deref(),
        )
        .await?;
    }
    sqlx::query(
        "UPDATE jobs SET state = $2, lease_holder = NULL, lease_expires_at = NULL, result = $3, error = $4,
                log_tail = $5, updated_at = now(),
                finished_at = CASE WHEN $6 THEN NULL ELSE now() END,
                excluded_devices = CASE WHEN $7 THEN array_append(excluded_devices, $8) ELSE excluded_devices END,
                waiting_reason = CASE WHEN $6 THEN 'retrying after failure' ELSE NULL END
         WHERE id = $1",
    )
    .bind(p.job)
    .bind(state.as_str())
    .bind(&req.result)
    .bind(&error)
    .bind(tail)
    .bind(retry)
    .bind(req.oom_killed) // don't retry an OOM on the same device
    .bind(dev.device_id.0)
    .execute(&mut *tx)
    .await?;
    audit::append_tx(
        &mut tx,
        Event {
            actor_account: None,
            actor_device: Some(dev.device_id),
            action: "job.complete",
            target: Some(format!("job:{}", p.job)),
            detail: serde_json::json!({ "epoch": p.epoch, "state": state.as_str(), "exit": exit }),
        },
    )
    .await?;
    // The source finished before a pending migration paused it (e.g. while the destination
    // was still pre-warming): nothing left to move.
    let wake = crate::routes::migration::abandon_for_job(
        &mut tx,
        p.job,
        "the job's execution ended before the migration checkpoint",
    )
    .await?;
    tx.commit().await?;
    for d in wake {
        s.notifier.wake(d);
    }
    view(&s, p.job).await.map(Json)
}

/// The device refuses a grant (its owner's local policy or health disallows it).
pub async fn reject(
    State(s): State<Arc<AppState>>,
    dev: DeviceAuth,
    Path(p): Path<ExecPath>,
    Json(req): Json<RejectRequest>,
) -> ApiResult<JobView> {
    let mut tx = s.pool.begin().await?;
    // A passing refusal (no room right now, owner busy, sharing paused) only holds the device
    // back for a while; any other refusal excludes it from this job for good.
    let n = sqlx::query(
        "UPDATE jobs SET state = 'PENDING', lease_holder = NULL, lease_expires_at = NULL,
                attempts = greatest(attempts - 1, 0),
                excluded_devices = CASE WHEN $6 THEN excluded_devices ELSE array_append(excluded_devices, $3) END,
                waiting_reason = $4, updated_at = now()
         WHERE id = $1 AND current_epoch = $2 AND lease_holder = $3 AND state IN ('SCHEDULED','RUNNING')
           AND lease_expires_at > clock_timestamp() - $5::interval
           AND EXISTS (SELECT 1 FROM room_devices rd WHERE rd.room_id = jobs.room_id AND rd.device_id = $3)",
    )
    .bind(p.job)
    .bind(p.epoch)
    .bind(dev.device_id.0)
    .bind(format!("rejected by device: {}", req.reason))
    .bind(lease_grace(&s))
    .bind(req.retry_later)
    .execute(&mut *tx)
    .await?
    .rows_affected();
    if n == 0 {
        return Err(stale());
    }
    if req.retry_later {
        sqlx::query(
            "INSERT INTO job_declines(job_id, device_id, until, reason) VALUES($1, $2, now() + $3::interval, $4)
             ON CONFLICT (job_id, device_id) DO UPDATE SET until = excluded.until, reason = excluded.reason",
        )
        .bind(p.job)
        .bind(dev.device_id.0)
        .bind(format!("{} seconds", s.config.decline_backoff.num_seconds().max(1)))
        .bind(req.reason.chars().take(200).collect::<String>())
        .execute(&mut *tx)
        .await?;
    }
    sqlx::query("UPDATE job_executions SET state = 'REJECTED', ended_at = now(), reason = $3 WHERE job_id = $1 AND epoch = $2")
        .bind(p.job)
        .bind(p.epoch)
        .bind(req.reason.chars().take(500).collect::<String>())
        .execute(&mut *tx)
        .await?;
    let wake = crate::routes::migration::abandon_for_job(
        &mut tx,
        p.job,
        "the source device gave the job back",
    )
    .await?;
    tx.commit().await?;
    for d in wake {
        s.notifier.wake(d);
    }
    view(&s, p.job).await.map(Json)
}

// ---------------------------------------------------------------- views

/// What members see in place of a secret of somebody else's job.
pub(crate) const HIDDEN: &str = "(hidden)";

/// Whether an environment variable looks like a secret: one of the words of its name says so
/// (`HF_TOKEN`, `DB_PASSWORD`, `WANDB_API_KEY`), or its value is an address with a password.
pub(crate) fn is_secret(name: &str, value: &str) -> bool {
    const WORDS: [&str; 14] = [
        "TOKEN",
        "TOKENS",
        "SECRET",
        "SECRETS",
        "PASSWORD",
        "PASSWD",
        "PASSPHRASE",
        "PASS",
        "PWD",
        "CREDENTIAL",
        "CREDENTIALS",
        "KEY",
        "KEYS",
        "AUTH",
    ];
    name.to_ascii_uppercase()
        .split(|c: char| !c.is_ascii_alphanumeric())
        .any(|part| WORDS.iter().any(|w| part.ends_with(w)))
        || value
            .split_once("://")
            .and_then(|(_, rest)| rest.split(['/', '?', '#']).next())
            .and_then(|authority| authority.rsplit_once('@'))
            .is_some_and(|(user, _)| user.contains(':'))
}

/// Hide the secrets of a job from a member who did not start it. The address of a notebook
/// shared with the group carries its token: who may open it sees that one.
pub(crate) fn hide_secrets(spec: &mut JobSpec, role: RoomRole) {
    let opens = role.can_submit()
        && spec
            .service
            .as_ref()
            .is_some_and(|s| s.share == nc_core::job::ServiceShare::Group);
    for (name, value) in &mut spec.env {
        if is_secret(name, value) && !(opens && name == "NC_NOTEBOOK_TOKEN") {
            *value = HIDDEN.into();
        }
    }
}

/// The job as a member of its group may see it.
pub(crate) async fn view_as(
    s: &AppState,
    id: uuid::Uuid,
    viewer: AccountId,
) -> Result<JobView, AppError> {
    let (room, submitter): (uuid::Uuid, uuid::Uuid) =
        sqlx::query_as("SELECT room_id, submitter_id FROM jobs WHERE id = $1")
            .bind(id)
            .fetch_optional(&s.pool)
            .await?
            .ok_or_else(|| AppError::not_found("job not found"))?;
    let role = room_role_for(s, room, viewer).await?;
    let mut v = view(s, id).await?;
    if submitter != viewer.0 {
        hide_secrets(&mut v.spec, role);
    }
    Ok(v)
}

/// The whole job, secrets included: for the account that started it and the device running it.
pub(crate) async fn view(s: &AppState, id: uuid::Uuid) -> Result<JobView, AppError> {
    let r = sqlx::query(
        "SELECT j.room_id, a.email, j.name, j.state, j.current_epoch, j.lease_holder, d.name, j.attempts,
                j.max_retries, j.progress, j.result, j.error, j.waiting_reason, j.log_tail, j.created_at,
                j.started_at, j.finished_at, j.spec, j.kind, j.parent_id, j.partition,
                j.stop_requested_at IS NOT NULL
         FROM jobs j JOIN accounts a ON a.id = j.submitter_id LEFT JOIN devices d ON d.id = j.lease_holder
         WHERE j.id = $1",
    )
    .bind(id)
    .fetch_optional(&s.pool)
    .await?
    .ok_or_else(|| AppError::not_found("job not found"))?;
    let executions = sqlx::query(
        "SELECT e.epoch, e.device_id, d.name, e.state, e.gpu_index, e.granted_at, e.started_at, e.ended_at, e.exit, e.reason
         FROM job_executions e JOIN devices d ON d.id = e.device_id WHERE e.job_id = $1 ORDER BY e.epoch",
    )
    .bind(id)
    .fetch_all(&s.pool)
    .await?
    .into_iter()
    .map(|e| ExecutionView {
        epoch: Epoch(e.get::<i64, _>(0) as u64),
        device_id: DeviceId(e.get(1)),
        device_name: e.get(2),
        state: e.get(3),
        gpu_index: e.get::<Option<i32>, _>(4).map(|g| g as u32),
        granted_at: e.get(5),
        started_at: e.get(6),
        ended_at: e.get(7),
        exit: e.get(8),
        reason: e.get(9),
    })
    .collect();
    let decision: Option<serde_json::Value> = sqlx::query(
        "SELECT decision FROM scheduler_decisions WHERE job_id = $1 ORDER BY id DESC LIMIT 1",
    )
    .bind(id)
    .fetch_optional(&s.pool)
    .await?
    .map(|d| d.get(0));
    let checkpoints = sqlx::query(
        "SELECT c.id, c.epoch, c.seq, c.manifest_hash, c.size_bytes, c.new_bytes, c.step, c.state_digest,
                c.created_at, COALESCE(array_agg(d.name) FILTER (WHERE d.name IS NOT NULL), '{}')
         FROM checkpoints c LEFT JOIN checkpoint_replicas cr ON cr.checkpoint_id = c.id
         LEFT JOIN devices d ON d.id = cr.device_id
         WHERE c.job_id = $1 GROUP BY c.id ORDER BY c.created_at DESC LIMIT 10",
    )
    .bind(id)
    .fetch_all(&s.pool)
    .await?
    .into_iter()
    .map(|c| CheckpointView {
        id: c.get(0),
        epoch: Epoch(c.get::<i64, _>(1) as u64),
        seq: c.get::<i64, _>(2) as u64,
        manifest_hash: hex::encode(c.get::<Vec<u8>, _>(3)),
        size_bytes: c.get::<i64, _>(4) as u64,
        new_bytes: c.get::<i64, _>(5) as u64,
        step: c.get::<Option<i64>, _>(6).map(|x| x as u64),
        state_digest: c.get(7),
        created_at: c.get(8),
        holders: c.get(9),
    })
    .collect();
    let mut migrations = Vec::new();
    for m in
        sqlx::query("SELECT id FROM migrations WHERE job_id = $1 ORDER BY created_at DESC LIMIT 5")
            .bind(id)
            .fetch_all(&s.pool)
            .await?
    {
        migrations.push(crate::routes::migration::migration_view(s, m.get(0)).await?);
    }
    let kind = nc_core::job::JobKind::parse(&r.get::<String, _>(18)).unwrap_or_default();
    let children = if kind == nc_core::job::JobKind::Group {
        crate::groups::children(s, id).await?
    } else {
        Vec::new()
    };
    let objects = crate::objects::for_scope(s, id).await?;
    let spec: JobSpec = serde_json::from_value(r.get(17)).map_err(anyhow::Error::from)?;
    let environment = crate::environments::view(s, r.get(0), id, &spec).await?;
    let (after_steps, next_steps) = crate::pipelines::steps(s, id, &spec).await?;
    Ok(JobView {
        id: JobId(id),
        room_id: RoomId(r.get(0)),
        submitter_email: r.get(1),
        name: r.get(2),
        state: JobState::parse(&r.get::<String, _>(3)).unwrap_or(JobState::Failed),
        epoch: Epoch(r.get::<i64, _>(4) as u64),
        lease_holder: r.get::<Option<uuid::Uuid>, _>(5).map(DeviceId),
        lease_holder_name: r.get(6),
        attempts: r.get::<i32, _>(7) as u32,
        max_retries: r.get::<i32, _>(8) as u32,
        progress: r
            .get::<Option<serde_json::Value>, _>(9)
            .and_then(|v| serde_json::from_value(v).ok()),
        result: r.get(10),
        error: r.get(11),
        waiting_reason: r.get(12),
        log_tail: serde_json::from_value(r.get(13)).unwrap_or_default(),
        created_at: r.get(14),
        started_at: r.get(15),
        finished_at: r.get(16),
        spec,
        decision,
        executions,
        checkpoints,
        migrations,
        kind,
        parent_id: r.get::<Option<uuid::Uuid>, _>(19).map(JobId),
        partition: r.get::<Option<i32>, _>(20).map(|p| p as u32),
        children,
        objects,
        environment,
        after_steps,
        next_steps,
        stopping: r.get::<bool, _>(21)
            && !matches!(
                JobState::parse(&r.get::<String, _>(3)),
                Some(JobState::Succeeded | JobState::Failed | JobState::Cancelled)
            ),
    })
}
