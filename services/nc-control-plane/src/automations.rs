//! Persistent schedules and linear workflows. Each step uses the ordinary job submission path.

use crate::{
    AppState,
    auth::UserAuth,
    error::{ApiResult, AppError},
    routes::jobs::{room_role, submit_for, submit_with_workers},
};
use axum::{
    Json,
    extract::{Path, State},
    http::StatusCode,
};
use chrono::{DateTime, Duration, Utc};
use nc_api::{control::SubmitJobRequest, workspace::JobFiles};
use nc_core::{
    AccountId, DeviceId, JobId,
    job::{CheckpointAdapterKind, ExecutionMode, JobSpec, ObjectInput, PYTORCH_CUDA_IMAGE},
    workspace::Project,
};
use serde::{Deserialize, Serialize};
use sqlx::Row;
use std::sync::Arc;
use uuid::Uuid;

const MAX_PER_ROOM: i64 = 24;
const MAX_STEPS: usize = 6;
const MAX_ROUNDS: usize = 32;
const MAX_WORKERS: usize = 8;

#[derive(Deserialize)]
pub struct CreateTraining {
    id: Uuid,
    #[serde(default)]
    device_id: Option<Uuid>,
    #[serde(flatten)]
    training: Training,
}

#[derive(Deserialize, Serialize)]
struct Training {
    spec: JobSpec,
    workers: Vec<DeviceId>,
    rounds: usize,
}

#[derive(Deserialize)]
pub struct Create {
    id: Uuid,
    name: String,
    templates: Vec<Uuid>,
    next_at: DateTime<Utc>,
    repeat_minutes: Option<i32>,
    #[serde(default)]
    device_id: Option<Uuid>,
}

#[derive(Serialize, sqlx::FromRow)]
pub struct Automation {
    id: Uuid,
    owner_id: Uuid,
    name: String,
    templates: Vec<Uuid>,
    repeat_minutes: Option<i32>,
    next_at: Option<DateTime<Utc>>,
    status: String,
    step: i32,
    jobs: Vec<Uuid>,
    last_run_at: Option<DateTime<Utc>>,
    message: Option<String>,
    training_rounds: Option<i32>,
}

const SELECT: &str = "SELECT id,owner_id,name,templates,repeat_minutes,next_at,status,step,jobs,last_run_at,message,(training->>'rounds')::int AS training_rounds FROM automations";

pub async fn list(
    State(s): State<Arc<AppState>>,
    user: UserAuth,
    Path(room): Path<Uuid>,
) -> ApiResult<Vec<Automation>> {
    room_role(&s, room, &user).await?;
    let sql = format!("{SELECT} WHERE room_id=$1 ORDER BY name,id");
    Ok(Json(
        sqlx::query_as(sqlx::AssertSqlSafe(sql))
            .bind(room)
            .fetch_all(&s.pool)
            .await?,
    ))
}

pub async fn create(
    State(s): State<Arc<AppState>>,
    user: UserAuth,
    Path(room): Path<Uuid>,
    Json(req): Json<Create>,
) -> ApiResult<Automation> {
    if !room_role(&s, room, &user).await?.can_submit() {
        return Err(AppError::forbidden("Viewers cannot schedule jobs."));
    }
    let name = req.name.trim();
    if name.is_empty()
        || name.chars().count() > 80
        || !(1..=MAX_STEPS).contains(&req.templates.len())
        || req
            .repeat_minutes
            .is_some_and(|n| !(15..=10080).contains(&n))
        || (req.next_at - Utc::now()).num_days() > 366
        || req.next_at < Utc::now() - Duration::minutes(2)
    {
        return Err(AppError::invalid(
            "Check the name, steps, and scheduled time.",
        ));
    }
    if let Some(device) = req.device_id {
        let owned: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM devices WHERE id=$1 AND owner_id=$2 AND revoked_at IS NULL)")
            .bind(device).bind(user.account_id.0).fetch_one(&s.pool).await?;
        if !owned {
            return Err(AppError::forbidden(
                "Choose one of your registered computers.",
            ));
        }
    }
    for (i, &job) in req.templates.iter().enumerate() {
        let spec = template(&s, room, job, user.account_id.0).await?;
        if req.templates.len() > 1
            && (spec.plan.is_some()
                || spec.partitions.is_some_and(|n| n > 1)
                || (i > 0
                    && (spec.project.is_some() || !spec.inline_files.contains_key("main.py"))))
        {
            return Err(AppError::invalid(
                "Use single jobs in a workflow. Steps after the first need an inline Python script.",
            ));
        }
    }
    let mut tx = s.pool.begin().await?;
    sqlx::query("SELECT id FROM rooms WHERE id=$1 FOR UPDATE")
        .bind(room)
        .execute(&mut *tx)
        .await?;
    let current: i64 = sqlx::query_scalar("SELECT count(*) FROM automations WHERE room_id=$1")
        .bind(room)
        .fetch_one(&mut *tx)
        .await?;
    let existing: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM automations WHERE id=$1 AND room_id=$2 AND owner_id=$3)",
    )
    .bind(req.id)
    .bind(room)
    .bind(user.account_id.0)
    .fetch_one(&mut *tx)
    .await?;
    if !existing && current >= MAX_PER_ROOM {
        return Err(AppError::conflict(
            "This group can keep up to 24 schedules and workflows.",
        ));
    }
    sqlx::query("INSERT INTO automations(id,room_id,owner_id,device_id,name,templates,repeat_minutes,next_at)
                VALUES($1,$2,$3,$4,$5,$6,$7,$8) ON CONFLICT (id) DO NOTHING")
        .bind(req.id).bind(room).bind(user.account_id.0).bind(req.device_id)
        .bind(name).bind(req.templates).bind(req.repeat_minutes).bind(req.next_at)
        .execute(&mut *tx).await?;
    let sql = format!("{SELECT} WHERE id=$1 AND room_id=$2 AND owner_id=$3");
    let view = sqlx::query_as(sqlx::AssertSqlSafe(sql))
        .bind(req.id)
        .bind(room)
        .bind(user.account_id.0)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(|| AppError::conflict("This schedule ID is already in use."))?;
    tx.commit().await?;
    Ok(Json(view))
}

pub async fn create_training(
    State(s): State<Arc<AppState>>,
    user: UserAuth,
    Path(room): Path<Uuid>,
    Json(mut request): Json<CreateTraining>,
) -> ApiResult<Automation> {
    if !room_role(&s, room, &user).await?.can_submit() {
        return Err(AppError::forbidden("Viewers cannot start training."));
    }
    let training = &mut request.training;
    if let Some(device) = request.device_id {
        let owned: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM devices WHERE id=$1 AND owner_id=$2 AND revoked_at IS NULL)")
            .bind(device).bind(user.account_id.0).fetch_one(&s.pool).await?;
        if !owned {
            return Err(AppError::forbidden(
                "Choose one of your registered computers.",
            ));
        }
    }
    let mut unique = training.workers.clone();
    unique.sort_unstable();
    unique.dedup();
    if unique.len() != training.workers.len()
        || !(2..=MAX_WORKERS).contains(&unique.len())
        || !(1..=MAX_ROUNDS).contains(&training.rounds)
    {
        return Err(AppError::invalid(
            "Choose 2–8 different workers and 1–32 training rounds.",
        ));
    }
    let spec = &mut training.spec;
    if spec.objects.len() + training.workers.len() + 1 > nc_core::job::MAX_OBJECT_INPUTS {
        return Err(AppError::invalid(
            "Reduce the model inputs to leave space for all gradients and the previous checkpoint.",
        ));
    }
    if spec.image != PYTORCH_CUDA_IMAGE
        || !spec.requires_gpu()
        || spec.plan.is_some()
        || spec.network
        || spec.project.as_ref().is_some_and(|p| p.snapshot.is_none())
        || spec
            .objects
            .iter()
            .any(|o| o.name == "training-state" || o.name.starts_with("gradient-"))
    {
        return Err(AppError::invalid(
            "Training rounds require the NVIDIA PyTorch environment, saved inputs and no external job network.",
        ));
    }
    spec.partitions = Some(training.workers.len() as u32);
    spec.reduce = true;
    spec.mode = ExecutionMode::Distributed;
    spec.placement.pin_device = training.workers.first().copied();
    spec.checkpoint.adapter = CheckpointAdapterKind::None;
    spec.checkpoint.interval_seconds = None;
    spec.validate().map_err(AppError::invalid)?;
    let name = spec.name.trim().to_owned();
    let mut tx = s.pool.begin().await?;
    sqlx::query("SELECT id FROM rooms WHERE id=$1 FOR UPDATE")
        .bind(room)
        .execute(&mut *tx)
        .await?;
    let worker_ids: Vec<_> = unique.into_iter().map(|d| d.0).collect();
    let valid: i64 = sqlx::query_scalar("SELECT count(*) FROM room_devices rd JOIN devices d ON d.id=rd.device_id WHERE rd.room_id=$1 AND d.id=ANY($2) AND d.revoked_at IS NULL")
        .bind(room).bind(worker_ids).fetch_one(&mut *tx).await?;
    if valid as usize != training.workers.len() {
        return Err(AppError::invalid(
            "All training computers must belong to this group.",
        ));
    }
    // Use the same validation path as ordinary jobs, including room-scoped inputs.
    crate::objects::validate_scopes(&mut tx, room, spec).await?;
    crate::workspaces::prepare(&mut tx, room, JobId(request.id), spec, &JobFiles::default())
        .await?;
    let config = serde_json::to_value(training).map_err(anyhow::Error::from)?;
    let current: i64 = sqlx::query_scalar("SELECT count(*) FROM automations WHERE room_id=$1")
        .bind(room)
        .fetch_one(&mut *tx)
        .await?;
    let existing: Option<serde_json::Value> = sqlx::query_scalar(
        "SELECT training FROM automations WHERE id=$1 AND room_id=$2 AND owner_id=$3 AND training IS NOT NULL")
        .bind(request.id).bind(room).bind(user.account_id.0).fetch_optional(&mut *tx).await?;
    if let Some(existing) = existing {
        if existing != config {
            return Err(AppError::conflict("This training ID is already in use."));
        }
    } else {
        if current >= MAX_PER_ROOM {
            return Err(AppError::conflict(
                "This group can keep up to 24 schedules, workflows and training runs.",
            ));
        }
        sqlx::query(
            "INSERT INTO automations(id,room_id,owner_id,device_id,name,templates,next_at,training)
                     VALUES($1,$2,$3,$4,$5,'{}',now(),$6) ON CONFLICT (id) DO NOTHING",
        )
        .bind(request.id)
        .bind(room)
        .bind(user.account_id.0)
        .bind(request.device_id)
        .bind(name)
        .bind(config)
        .execute(&mut *tx)
        .await?;
    }
    let sql =
        format!("{SELECT} WHERE id=$1 AND room_id=$2 AND owner_id=$3 AND training IS NOT NULL");
    let view = sqlx::query_as(sqlx::AssertSqlSafe(sql))
        .bind(request.id)
        .bind(room)
        .bind(user.account_id.0)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(|| AppError::conflict("This training ID is already in use."))?;
    tx.commit().await?;
    Ok(Json(view))
}

pub async fn run_now(
    State(s): State<Arc<AppState>>,
    user: UserAuth,
    Path((room, id)): Path<(Uuid, Uuid)>,
) -> Result<StatusCode, AppError> {
    if !room_role(&s, room, &user).await?.can_submit() {
        return Err(AppError::forbidden("Viewers cannot run schedules."));
    }
    let result = sqlx::query(
        "UPDATE automations SET status='waiting',next_at=now(),message=NULL
         WHERE id=$1 AND room_id=$2 AND owner_id=$3 AND status NOT IN ('starting','running')",
    )
    .bind(id)
    .bind(room)
    .bind(user.account_id.0)
    .execute(&s.pool)
    .await?;
    if result.rows_affected() == 0 {
        return Err(AppError::conflict(
            "Only the schedule owner can run an idle schedule.",
        ));
    }
    Ok(StatusCode::NO_CONTENT)
}

pub async fn resume_training(
    State(s): State<Arc<AppState>>,
    user: UserAuth,
    Path((room, id)): Path<(Uuid, Uuid)>,
) -> Result<StatusCode, AppError> {
    if !room_role(&s, room, &user).await?.can_submit() {
        return Err(AppError::forbidden("Viewers cannot resume training."));
    }
    let changed = sqlx::query(
        "UPDATE automations SET status='starting',next_at=NULL,message=NULL,jobs[step+1]=$4
         WHERE id=$1 AND room_id=$2 AND owner_id=$3 AND status='failed' AND training IS NOT NULL
           AND step >= 0 AND step < cardinality(jobs)",
    )
    .bind(id)
    .bind(room)
    .bind(user.account_id.0)
    .bind(JobId::new().0)
    .execute(&s.pool)
    .await?;
    if changed.rows_affected() != 1 {
        return Err(AppError::conflict(
            "Only the owner can retry a failed training round.",
        ));
    }
    Ok(StatusCode::NO_CONTENT)
}

pub async fn remove(
    State(s): State<Arc<AppState>>,
    user: UserAuth,
    Path((room, id)): Path<(Uuid, Uuid)>,
) -> Result<StatusCode, AppError> {
    let manage = room_role(&s, room, &user).await?.can_manage();
    let result = sqlx::query(
        "DELETE FROM automations WHERE id=$1 AND room_id=$2 AND (owner_id=$3 OR $4)
         AND status NOT IN ('starting','running')",
    )
    .bind(id)
    .bind(room)
    .bind(user.account_id.0)
    .bind(manage)
    .execute(&s.pool)
    .await?;
    if result.rows_affected() == 0 {
        return Err(AppError::conflict(
            "Only the owner or a group manager can remove an idle schedule.",
        ));
    }
    Ok(StatusCode::NO_CONTENT)
}

/// The job an automation of `owner` repeats. Somebody else's secrets do not go with it: the
/// jobs it starts are `owner`'s, who would see them.
async fn template(s: &AppState, room: Uuid, job: Uuid, owner: Uuid) -> Result<JobSpec, AppError> {
    let (data, submitter): (serde_json::Value, Uuid) = sqlx::query_as(
        "SELECT spec,submitter_id FROM jobs WHERE id=$1 AND room_id=$2 AND parent_id IS NULL",
    )
    .bind(job)
    .bind(room)
    .fetch_optional(&s.pool)
    .await?
    .ok_or_else(|| AppError::not_found("A job template is unavailable in this group."))?;
    let spec: JobSpec = serde_json::from_value(data).map_err(anyhow::Error::from)?;
    if submitter != owner
        && let Some((name, _)) = spec
            .env
            .iter()
            .find(|(k, v)| crate::routes::jobs::is_secret(k, v))
    {
        return Err(AppError::forbidden(format!(
            "That job has a secret ({name}): only who started it can schedule it."
        )));
    }
    Ok(spec)
}

pub async fn run(s: Arc<AppState>) {
    let mut clock = tokio::time::interval(std::time::Duration::from_secs(2));
    clock.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        clock.tick().await;
        if let Err(error) = tick(&s).await {
            tracing::warn!(?error, "could not advance a scheduled job");
        }
    }
}

async fn tick(s: &AppState) -> Result<(), AppError> {
    let mut tx = s.pool.begin().await?;
    let row = sqlx::query(
        "SELECT id,room_id,owner_id,device_id,name,templates,repeat_minutes,next_at,status,step,jobs,training
         FROM automations WHERE next_at <= now() OR status IN ('starting','running')
         ORDER BY checked_at LIMIT 1 FOR UPDATE SKIP LOCKED",
    ).fetch_optional(&mut *tx).await?;
    let Some(row) = row else { return Ok(()) };
    let id: Uuid = row.get("id");
    let status: String = row.get("status");
    let mut step: i32 = row.get("step");
    let templates: Vec<Uuid> = row.get("templates");
    let training: Option<Training> = row
        .get::<Option<sqlx::types::Json<Training>>, _>("training")
        .map(|v| v.0);
    let steps = training.as_ref().map_or(templates.len(), |run| run.rounds);
    let jobs: Vec<Uuid> = row.get("jobs");
    let due: Option<DateTime<Utc>> = row.get("next_at");
    let repeat: Option<i32> = row.get("repeat_minutes");
    let now = Utc::now();
    let mut finished = None;
    let mut message = None;
    match status.as_str() {
        "starting" => {
            let outcome = if let Some(training) = training.as_ref() {
                start_round(s, &row, step as usize, training, &jobs).await
            } else {
                start_step(s, &row, step as usize, &templates, &jobs).await
            };
            match outcome {
                Ok(()) => {
                    sqlx::query("UPDATE automations SET status='running' WHERE id=$1")
                        .bind(id)
                        .execute(&mut *tx)
                        .await?;
                }
                Err(err) => {
                    tracing::warn!(%id, ?err, "scheduled job submission failed");
                    finished = Some("failed");
                    message = Some(if training.is_some() {
                        "Could not start the round. Check the workers, inputs and previous checkpoint."
                    } else {
                        "Could not submit the job. Check group membership and saved inputs."
                    });
                }
            }
        }
        "running" => {
            let state: Option<String> = sqlx::query_scalar("SELECT state FROM jobs WHERE id=$1")
                .bind(jobs[step as usize])
                .fetch_optional(&mut *tx)
                .await?;
            match state.as_deref() {
                Some("SUCCEEDED") if step as usize + 1 == steps => finished = Some("succeeded"),
                Some("SUCCEEDED") => {
                    step += 1;
                    sqlx::query("UPDATE automations SET status='starting',step=$2 WHERE id=$1")
                        .bind(id)
                        .bind(step)
                        .execute(&mut *tx)
                        .await?;
                }
                None | Some("FAILED" | "CANCELLED") => {
                    finished = Some("failed");
                    message = Some(if training.is_some() {
                        "A round failed or was cancelled. Retry it to keep the previous model."
                    } else {
                        "A step failed or was cancelled."
                    });
                }
                _ => {}
            }
        }
        _ if training.is_none() && due.is_some_and(|at| now - at > Duration::minutes(2)) => {
            finished = Some("missed");
            message = Some("The host missed this time. Use Run now to catch up.");
        }
        _ => {
            let jobs: Vec<Uuid> = (0..steps).map(|_| JobId::new().0).collect();
            sqlx::query("UPDATE automations SET status='starting',step=0,jobs=$2,last_run_at=now(),message=NULL WHERE id=$1")
                .bind(id).bind(jobs).execute(&mut *tx).await?;
        }
    }
    if let Some(status) = finished {
        let next = due.zip(repeat).map(|(at, mins)| {
            let seconds = i64::from(mins) * 60;
            at + Duration::seconds(seconds * ((now - at).num_seconds().max(0) / seconds + 1))
        });
        sqlx::query("UPDATE automations SET status=$2,next_at=$3,message=$4 WHERE id=$1")
            .bind(id)
            .bind(status)
            .bind(next)
            .bind(message)
            .execute(&mut *tx)
            .await?;
    }
    sqlx::query("UPDATE automations SET checked_at=clock_timestamp() WHERE id=$1")
        .bind(id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(())
}

async fn start_round(
    s: &AppState,
    row: &sqlx::postgres::PgRow,
    step: usize,
    training: &Training,
    jobs: &[Uuid],
) -> Result<(), AppError> {
    let room: Uuid = row.get("room_id");
    let mut spec = training.spec.clone();
    let suffix = format!(" · round {}/{}", step + 1, training.rounds);
    let mut end = spec.name.len().min(120 - suffix.len());
    while !spec.name.is_char_boundary(end) {
        end -= 1;
    }
    spec.name.truncate(end);
    spec.name.push_str(&suffix);
    spec.env
        .insert("NC_TRAINING_ROUND".into(), (step + 1).to_string());
    if step > 0 {
        let previous = jobs[step - 1];
        let available: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM objects o JOIN jobs j ON j.id=o.producer_job
             WHERE o.scope_job=$1 AND o.name='training-state' AND j.parent_id=$1
               AND j.kind='reduce' AND j.state='SUCCEEDED' AND j.current_epoch=o.producer_epoch)",
        )
        .bind(previous)
        .fetch_one(&s.pool)
        .await?;
        if !available {
            return Err(AppError::invalid(
                "The previous round did not publish its training state.",
            ));
        }
        spec.objects.push(ObjectInput {
            scope: JobId(previous),
            name: "training-state".into(),
        });
    }
    submit_with_workers(
        s,
        AccountId(row.get("owner_id")),
        room,
        SubmitJobRequest {
            spec,
            files: JobFiles::default(),
            submitter_device: row.get::<Option<Uuid>, _>("device_id").map(DeviceId),
            request_id: Some(JobId(jobs[step])),
        },
        &training.workers,
    )
    .await?;
    Ok(())
}

async fn start_step(
    s: &AppState,
    row: &sqlx::postgres::PgRow,
    step: usize,
    templates: &[Uuid],
    jobs: &[Uuid],
) -> Result<(), AppError> {
    let room: Uuid = row.get("room_id");
    let mut spec = template(s, room, templates[step], row.get("owner_id")).await?;
    let name: String = row.get("name");
    spec.name = format!("{name} · {}", spec.name)
        .chars()
        .scan(0, |len, ch| {
            *len += ch.len_utf8();
            (*len <= 120).then_some(ch)
        })
        .collect();
    let mut files = JobFiles::default();
    if step > 0 {
        let data: Option<serde_json::Value> =
            sqlx::query_scalar("SELECT files FROM job_output_files WHERE job_id=$1")
                .bind(jobs[step - 1])
                .fetch_optional(&s.pool)
                .await?;
        let previous: JobFiles = data
            .map(serde_json::from_value)
            .transpose()
            .map_err(anyhow::Error::from)?
            .ok_or_else(|| AppError::invalid("The previous step saved no files."))?;
        files = JobFiles(
            previous
                .0
                .into_iter()
                .map(|(path, contents)| (format!("previous/{path}"), contents))
                .collect(),
        );
        spec.project = Some(Project {
            snapshot: None,
            entry: None,
        });
    }
    spec.collect_outputs = true;
    submit_for(
        s,
        AccountId(row.get("owner_id")),
        room,
        SubmitJobRequest {
            spec,
            files,
            submitter_device: row.get::<Option<Uuid>, _>("device_id").map(DeviceId),
            request_id: Some(JobId(jobs[step])),
        },
    )
    .await?;
    Ok(())
}
