//! Room-scoped snapshots and execution outputs for desktop job workspaces.

use crate::{
    AppState,
    auth::{DeviceAuth, UserAuth},
    error::{ApiResult, AppError},
    routes::jobs::{execution_inputs, room_role},
};
use axum::{
    Json,
    body::Body,
    extract::{Path, State},
    http::{StatusCode, header},
    response::{IntoResponse, Response},
};
use base64::{Engine, engine::general_purpose::STANDARD};
use futures::StreamExt;
use nc_api::workspace::{FileInfo, JobFileDownload, JobFiles, WorkspaceFiles};
use nc_core::{
    JobId,
    job::JobSpec,
    workspace::{BatchItem, JobPlan},
};
use serde_json::Value;
use sqlx::{Postgres, Row, Transaction};
use std::collections::BTreeSet;
use std::sync::Arc;
use uuid::Uuid;

/// Resolve an existing snapshot or associate new uploaded files with the new job.
pub async fn prepare(
    tx: &mut Transaction<'_, Postgres>,
    room: Uuid,
    id: JobId,
    spec: &mut JobSpec,
    files: &JobFiles,
) -> Result<(), AppError> {
    let source = match (&mut spec.project, files.is_empty()) {
        (None, true) => None,
        (Some(p), false) if p.snapshot.is_none() => {
            files.decode().map_err(AppError::invalid)?;
            p.snapshot = Some(id);
            Some(files.0.keys().cloned().collect::<BTreeSet<_>>())
        }
        (Some(p), true) if p.snapshot.is_some() => {
            let value: Value =
                sqlx::query_scalar("SELECT files FROM job_projects WHERE id = $1 AND room_id = $2")
                    .bind(p.snapshot.map(|id| id.0))
                    .bind(room)
                    .fetch_optional(&mut **tx)
                    .await?
                    .unwrap_or(Value::Null);
            let source = if value.is_null() {
                crate::datasets::manifest(tx, room, p.snapshot.expect("snapshot").0)
                    .await?
                    .ok_or_else(|| {
                        AppError::not_found("Project snapshot is unavailable in this group.")
                    })?
                    .into_iter()
                    .map(|file| file.path)
                    .collect()
            } else {
                decode::<JobFiles>(value)?.0.into_keys().collect()
            };
            Some(source)
        }
        _ => {
            return Err(AppError::invalid(
                "Provide reviewed files or an existing project snapshot.",
            ));
        }
    };
    let includes = |path: &str| source.as_ref().is_some_and(|s| s.contains(path));
    if let Some(entry) = spec.project.as_ref().and_then(|p| p.entry.as_deref())
        && !includes(entry)
    {
        return Err(AppError::invalid(
            "The entry script must be in the project snapshot.",
        ));
    }
    if let Some(JobPlan::Batch { items }) = &spec.plan {
        for item in items {
            if let BatchItem::File { path } = item
                && !includes(path)
            {
                return Err(AppError::invalid(format!(
                    "The batch file {path:?} must be in the project snapshot."
                )));
            }
        }
    }
    Ok(())
}

pub async fn save_project(
    tx: &mut Transaction<'_, Postgres>,
    room: Uuid,
    id: JobId,
    files: &JobFiles,
) -> Result<(), AppError> {
    if !files.is_empty() {
        sqlx::query("INSERT INTO job_projects(id,room_id,files) VALUES ($1,$2,$3)")
            .bind(id.0)
            .bind(room)
            .bind(serde_json::to_value(files).map_err(anyhow::Error::from)?)
            .execute(&mut **tx)
            .await?;
    }
    Ok(())
}

pub async fn save_outputs(
    tx: &mut Transaction<'_, Postgres>,
    id: Uuid,
    files: &JobFiles,
    warning: Option<&str>,
) -> Result<(), AppError> {
    if !files.is_empty() || warning.is_some() {
        files.decode().map_err(AppError::invalid)?;
        sqlx::query("INSERT INTO job_output_files(job_id,files,warning) VALUES ($1,$2,$3)")
            .bind(id)
            .bind(serde_json::to_value(files).map_err(anyhow::Error::from)?)
            .bind(warning.map(|s| s.chars().take(1000).collect::<String>()))
            .execute(&mut **tx)
            .await?;
    }
    Ok(())
}

/// Serve reviewed inputs to the device executing or preparing this job.
pub async fn project(
    State(s): State<Arc<AppState>>,
    dev: DeviceAuth,
    Path(id): Path<Uuid>,
) -> ApiResult<JobFiles> {
    let (room, spec) = execution_inputs(&s, id, dev.device_id).await?;
    if spec.project.as_ref().and_then(|p| p.snapshot).is_none() {
        return Err(AppError::not_found("Project snapshot is unavailable."));
    }
    Ok(Json(project_files(&s, room, &spec).await?))
}

pub async fn project_manifest(
    State(s): State<Arc<AppState>>,
    dev: DeviceAuth,
    Path(id): Path<Uuid>,
) -> Result<Response, AppError> {
    let (room, spec) = execution_inputs(&s, id, dev.device_id).await?;
    let Some(snapshot) = spec.project.and_then(|p| p.snapshot) else {
        return Ok(StatusCode::NO_CONTENT.into_response());
    };
    let manifests = crate::datasets::files(&mut *s.pool.acquire().await?, room, snapshot.0).await?;
    Ok(match manifests {
        Some(files) => Json(files).into_response(),
        None => StatusCode::NO_CONTENT.into_response(),
    })
}

pub async fn project_chunk(
    State(s): State<Arc<AppState>>,
    dev: DeviceAuth,
    Path((id, file, at)): Path<(Uuid, i32, i32)>,
) -> Result<Vec<u8>, AppError> {
    let (room, spec) = execution_inputs(&s, id, dev.device_id).await?;
    let snapshot = spec
        .project
        .and_then(|p| p.snapshot)
        .ok_or_else(|| AppError::not_found("Dataset not found."))?;
    crate::datasets::read_chunk(&mut *s.pool.acquire().await?, room, snapshot.0, file, at).await
}

pub async fn project_download(
    State(s): State<Arc<AppState>>,
    user: UserAuth,
    Path((id, index)): Path<(Uuid, i32)>,
) -> Result<Response, AppError> {
    let (room, spec) = room_spec(&s, &user, id).await?;
    let snapshot = spec
        .project
        .and_then(|p| p.snapshot)
        .ok_or_else(|| AppError::not_found("Dataset file not found."))?;
    let file = crate::datasets::files(&mut *s.pool.acquire().await?, room, snapshot.0)
        .await?
        .and_then(|files| files.into_iter().nth(index as usize))
        .ok_or_else(|| AppError::not_found("Dataset file not found."))?;
    let size = file.bytes;
    let stream = futures::stream::iter(0..file.chunks.len()).then(move |at| {
        let s = s.clone();
        async move {
            let mut db = s.pool.acquire().await.map_err(std::io::Error::other)?;
            crate::datasets::read_chunk(&mut db, room, snapshot.0, index, at as i32)
                .await
                .map_err(|_| std::io::Error::other("Dataset chunk is unavailable."))
        }
    });
    Ok((
        [
            (header::CONTENT_TYPE, "application/octet-stream".to_owned()),
            (header::CONTENT_LENGTH, size.to_string()),
        ],
        Body::from_stream(stream),
    )
        .into_response())
}

async fn room_spec(s: &AppState, user: &UserAuth, id: Uuid) -> Result<(Uuid, JobSpec), AppError> {
    let row = sqlx::query("SELECT room_id,spec FROM jobs WHERE id=$1")
        .bind(id)
        .fetch_optional(&s.pool)
        .await?
        .ok_or_else(|| AppError::not_found("job not found"))?;
    let room: Uuid = row.get(0);
    room_role(s, room, user).await?;
    Ok((room, decode(row.get(1))?))
}

async fn project_files(s: &AppState, room: Uuid, spec: &JobSpec) -> Result<JobFiles, AppError> {
    let Some(id) = spec.project.as_ref().and_then(|p| p.snapshot) else {
        return Ok(JobFiles::default());
    };
    let value: Option<Value> =
        sqlx::query_scalar("SELECT files FROM job_projects WHERE id=$1 AND room_id=$2")
            .bind(id.0)
            .bind(room)
            .fetch_optional(&s.pool)
            .await?;
    if let Some(value) = value {
        return decode(value);
    }
    crate::datasets::project(&mut *s.pool.acquire().await?, room, id.0)
        .await?
        .ok_or_else(|| AppError::not_found("Project snapshot is unavailable in this group."))
}

async fn outputs(s: &AppState, id: Uuid) -> Result<(JobFiles, Option<String>), AppError> {
    let Some(row) = sqlx::query("SELECT files,warning FROM job_output_files WHERE job_id=$1")
        .bind(id)
        .fetch_optional(&s.pool)
        .await?
    else {
        return Ok(Default::default());
    };
    Ok((decode(row.get(0))?, row.get(1)))
}

pub async fn files(
    State(s): State<Arc<AppState>>,
    user: UserAuth,
    Path(id): Path<Uuid>,
) -> ApiResult<WorkspaceFiles> {
    let (room, spec) = room_spec(&s, &user, id).await?;
    let (outputs, output_warning) = outputs(&s, id).await?;
    let dataset = match spec.project.as_ref().and_then(|p| p.snapshot) {
        Some(id) => crate::datasets::manifest(&mut *s.pool.acquire().await?, room, id.0).await?,
        None => None,
    };
    Ok(Json(WorkspaceFiles {
        project: match dataset {
            Some(files) => files,
            None => project_files(&s, room, &spec).await?.summary(),
        },
        inline: spec
            .inline_files
            .into_iter()
            .map(|(path, text)| FileInfo {
                path,
                bytes: text.len(),
            })
            .collect(),
        outputs: outputs.summary(),
        output_warning,
    }))
}

pub async fn download(
    State(s): State<Arc<AppState>>,
    user: UserAuth,
    Path((id, kind, at)): Path<(Uuid, String, usize)>,
) -> ApiResult<JobFileDownload> {
    let (room, spec) = room_spec(&s, &user, id).await?;
    if kind == "project"
        && let Some(snapshot) = spec.project.as_ref().and_then(|p| p.snapshot)
        && let Some(file) =
            crate::datasets::download(&mut *s.pool.acquire().await?, room, snapshot.0, at).await?
    {
        return Ok(Json(file));
    }
    let file = match kind.as_str() {
        "project" => project_files(&s, room, &spec).await?.0.into_iter().nth(at),
        "inline" => spec
            .inline_files
            .into_iter()
            .nth(at)
            .map(|(key, text)| (key, STANDARD.encode(text))),
        "output" => {
            let (files, _) = outputs(&s, id).await?;
            files.0.into_iter().nth(at)
        }
        _ => None,
    };
    let (path, data) = file.ok_or_else(|| AppError::not_found("File not found."))?;
    Ok(Json(JobFileDownload { path, data }))
}

fn decode<T: serde::de::DeserializeOwned>(value: Value) -> Result<T, AppError> {
    serde_json::from_value(value).map_err(|e| anyhow::Error::from(e).into())
}
