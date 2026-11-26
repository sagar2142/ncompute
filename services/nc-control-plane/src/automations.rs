//! Persistent schedules and linear workflows. Each step uses the ordinary job submission path.

use crate::{
    AppState,
    auth::UserAuth,
    error::{ApiResult, AppError},
    routes::jobs::{room_role, submit_for},
};
use axum::{
    Json,
    extract::{Path, State},
    http::StatusCode,
};
use chrono::{DateTime, Duration, Utc};
use nc_api::{control::SubmitJobRequest, workspace::JobFiles};
use nc_core::{AccountId, DeviceId, JobId, job::JobSpec, workspace::Project};
use serde::{Deserialize, Serialize};
use sqlx::Row;
use std::sync::Arc;
use uuid::Uuid;

const MAX_PER_ROOM: i64 = 24;
const MAX_STEPS: usize = 6;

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
}

const SELECT: &str = "SELECT id,owner_id,name,templates,repeat_minutes,next_at,status,step,jobs,last_run_at,message FROM automations";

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
        let spec = template(&s, room, job).await?;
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

async fn template(s: &AppState, room: Uuid, job: Uuid) -> Result<JobSpec, AppError> {
    let data: serde_json::Value = sqlx::query_scalar(
        "SELECT spec FROM jobs WHERE id=$1 AND room_id=$2 AND parent_id IS NULL",
    )
    .bind(job)
    .bind(room)
    .fetch_optional(&s.pool)
    .await?
    .ok_or_else(|| AppError::not_found("A job template is unavailable in this group."))?;
    serde_json::from_value(data).map_err(|e| anyhow::Error::from(e).into())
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
        "SELECT id,room_id,owner_id,device_id,name,templates,repeat_minutes,next_at,status,step,jobs
         FROM automations WHERE next_at <= now() OR status IN ('starting','running')
         ORDER BY checked_at LIMIT 1 FOR UPDATE SKIP LOCKED",
    ).fetch_optional(&mut *tx).await?;
    let Some(row) = row else { return Ok(()) };
    let id: Uuid = row.get("id");
    let status: String = row.get("status");
    let mut step: i32 = row.get("step");
    let templates: Vec<Uuid> = row.get("templates");
    let jobs: Vec<Uuid> = row.get("jobs");
    let due: Option<DateTime<Utc>> = row.get("next_at");
    let repeat: Option<i32> = row.get("repeat_minutes");
    let now = Utc::now();
    let mut finished = None;
    let mut message = None;
    match status.as_str() {
        "starting" => {
            let outcome = start_step(s, &row, step as usize, &templates, &jobs).await;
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
                    message =
                        Some("Could not submit the job. Check group membership and saved inputs.");
                }
            }
        }
        "running" => {
            let state: Option<String> = sqlx::query_scalar("SELECT state FROM jobs WHERE id=$1")
                .bind(jobs[step as usize])
                .fetch_optional(&mut *tx)
                .await?;
            match state.as_deref() {
                Some("SUCCEEDED") if step as usize + 1 == templates.len() => {
                    finished = Some("succeeded")
                }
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
                    message = Some("A step failed or was cancelled.");
                }
                _ => {}
            }
        }
        _ if due.is_some_and(|at| now - at > Duration::minutes(2)) => {
            finished = Some("missed");
            message = Some("The host missed this time. Use Run now to catch up.");
        }
        _ => {
            let jobs: Vec<Uuid> = templates.iter().map(|_| JobId::new().0).collect();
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

async fn start_step(
    s: &AppState,
    row: &sqlx::postgres::PgRow,
    step: usize,
    templates: &[Uuid],
    jobs: &[Uuid],
) -> Result<(), AppError> {
    let room: Uuid = row.get("room_id");
    let mut spec = template(s, room, templates[step]).await?;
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
