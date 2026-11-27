//! Immutable, group-scoped dataset versions backed by deduplicated chunks.

use crate::{
    AppState,
    auth::UserAuth,
    error::{ApiResult, AppError},
    routes::jobs::room_role,
};
use axum::{
    Json,
    extract::{Path, State},
    http::StatusCode,
};
use base64::{Engine, engine::general_purpose::STANDARD};
use nc_api::workspace::{
    DATASET_CHUNK_BYTES, DatasetFile, FileInfo, JobFileDownload, JobFiles, LEGACY_DATASET_BYTES,
    MAX_DATASET_BYTES,
};
use nc_core::workspace::{MAX_FILES, validate_paths};
use serde::{Deserialize, Serialize};
use sqlx::{PgConnection, Row};
use std::{
    collections::{BTreeMap, HashMap},
    sync::Arc,
};
use uuid::Uuid;

#[derive(Deserialize)]
pub struct Manifest {
    id: Uuid,
    name: String,
    files: Vec<DatasetFile>,
}

#[derive(Serialize)]
pub struct Dataset {
    id: Uuid,
    name: String,
    files: Vec<FileInfo>,
    published: bool,
    can_remove: bool,
    can_resume: bool,
}

fn chunks(files: &[DatasetFile]) -> Result<BTreeMap<&str, usize>, AppError> {
    if !(1..=MAX_FILES).contains(&files.len()) {
        return Err(AppError::invalid("A dataset needs 1–512 files."));
    }
    validate_paths(files.iter().map(|f| f.path.as_str())).map_err(AppError::invalid)?;
    let mut remaining = MAX_DATASET_BYTES;
    let mut result = BTreeMap::new();
    for file in files {
        remaining = remaining
            .checked_sub(file.bytes)
            .ok_or_else(|| AppError::invalid("A dataset can contain at most 2 GiB."))?;
        if file.chunks.len() != file.bytes.div_ceil(DATASET_CHUNK_BYTES) {
            return Err(AppError::invalid(
                "The dataset chunk counts do not match the files.",
            ));
        }
        for (index, digest) in file.chunks.iter().enumerate() {
            if digest.len() != 64
                || !digest
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
            {
                return Err(AppError::invalid("Invalid dataset chunk fingerprint."));
            }
            let size = (file.bytes - index * DATASET_CHUNK_BYTES).min(DATASET_CHUNK_BYTES);
            if result
                .insert(digest.as_str(), size)
                .is_some_and(|previous| previous != size)
            {
                return Err(AppError::invalid("Conflicting dataset chunk sizes."));
            }
        }
    }
    Ok(result)
}

pub async fn files(
    db: &mut PgConnection,
    room: Uuid,
    dataset: Uuid,
) -> Result<Option<Vec<DatasetFile>>, AppError> {
    let value: Option<serde_json::Value> = sqlx::query_scalar(
        "SELECT files FROM datasets WHERE room_id=$1 AND id=$2 AND published FOR KEY SHARE",
    )
    .bind(room)
    .bind(dataset)
    .fetch_optional(db)
    .await?;
    value.map(parse).transpose()
}

fn parse(value: serde_json::Value) -> Result<Vec<DatasetFile>, AppError> {
    serde_json::from_value(value).map_err(|e| anyhow::Error::from(e).into())
}

pub async fn manifest(
    db: &mut PgConnection,
    room: Uuid,
    dataset: Uuid,
) -> Result<Option<Vec<FileInfo>>, AppError> {
    Ok(files(db, room, dataset).await?.map(summary))
}

fn summary(files: Vec<DatasetFile>) -> Vec<FileInfo> {
    files
        .into_iter()
        .map(|f| FileInfo {
            path: f.path,
            bytes: f.bytes,
        })
        .collect()
}

pub async fn list(
    State(s): State<Arc<AppState>>,
    user: UserAuth,
    Path(room): Path<Uuid>,
) -> ApiResult<Vec<Dataset>> {
    let manage = room_role(&s, room, &user).await?.can_manage();
    let rows = sqlx::query("SELECT id,name,files,published,owner_id FROM datasets WHERE room_id=$1 AND (published OR owner_id=$2 OR $3) ORDER BY created_at DESC")
        .bind(room).bind(user.account_id.0).bind(manage).fetch_all(&s.pool).await?;
    let datasets = rows
        .into_iter()
        .map(|row| {
            Ok(Dataset {
                id: row.get(0),
                name: row.get(1),
                files: summary(parse(row.get(2))?),
                published: row.get(3),
                can_remove: manage || row.get::<Uuid, _>(4) == user.account_id.0,
                can_resume: row.get::<Uuid, _>(4) == user.account_id.0,
            })
        })
        .collect::<Result<_, AppError>>()?;
    Ok(Json(datasets))
}

pub async fn remove(
    State(s): State<Arc<AppState>>,
    user: UserAuth,
    Path((room, id)): Path<(Uuid, Uuid)>,
) -> Result<StatusCode, AppError> {
    let manage = room_role(&s, room, &user).await?.can_manage();
    let mut tx = s.pool.begin().await?;
    sqlx::query("SELECT id FROM rooms WHERE id=$1 FOR UPDATE")
        .bind(room)
        .execute(&mut *tx)
        .await?;
    let owner: Option<Uuid> =
        sqlx::query_scalar("SELECT owner_id FROM datasets WHERE room_id=$1 AND id=$2 FOR UPDATE")
            .bind(room)
            .bind(id)
            .fetch_optional(&mut *tx)
            .await?;
    if !owner.is_some_and(|owner| manage || owner == user.account_id.0) {
        return Err(AppError::not_found("This dataset is unavailable."));
    }
    let linked: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM jobs WHERE room_id=$1 AND spec #>> '{project,snapshot}'=$2)
          OR EXISTS(SELECT 1 FROM automations WHERE room_id=$1 AND training #>> '{spec,project,snapshot}'=$2)",
    )
    .bind(room)
    .bind(id.to_string())
    .fetch_one(&mut *tx)
    .await?;
    if linked {
        return Err(AppError::conflict(
            "This dataset is attached to job history or a training run.",
        ));
    }
    sqlx::query("DELETE FROM datasets WHERE id=$1")
        .bind(id)
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "DELETE FROM dataset_chunks c WHERE room_id=$1 AND NOT EXISTS (
                    SELECT 1 FROM datasets d, jsonb_array_elements(d.files) f,
                        jsonb_array_elements_text(f->'chunks') digest
                    WHERE d.room_id=c.room_id AND digest=c.hash)",
    )
    .bind(room)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn missing(
    db: &mut PgConnection,
    room: Uuid,
    files: &[DatasetFile],
) -> Result<Vec<String>, AppError> {
    let wanted = chunks(files)?;
    let mut hashes: Vec<String> = wanted.keys().map(ToString::to_string).collect();
    let present: HashMap<String, i32> = sqlx::query_as::<_, (String, i32)>(
        "SELECT hash,octet_length(data) FROM dataset_chunks WHERE room_id=$1 AND hash=ANY($2)",
    )
    .bind(room)
    .bind(&hashes)
    .fetch_all(db)
    .await?
    .into_iter()
    .collect();
    for (hash, &size) in &wanted {
        if present
            .get(*hash)
            .is_some_and(|&stored| stored as usize != size)
        {
            return Err(AppError::invalid("A known chunk has a different length."));
        }
    }
    hashes.retain(|hash| !present.contains_key(hash));
    Ok(hashes)
}

pub async fn create(
    State(s): State<Arc<AppState>>,
    user: UserAuth,
    Path(room): Path<Uuid>,
    Json(mut input): Json<Manifest>,
) -> ApiResult<Vec<String>> {
    if !room_role(&s, room, &user).await?.can_submit() {
        return Err(AppError::forbidden("Viewers cannot upload datasets."));
    }
    if input.name.trim().is_empty() || input.name.chars().count() > 80 {
        return Err(AppError::invalid(
            "Enter a dataset name of up to 80 characters.",
        ));
    }
    input.files.sort_by(|a, b| a.path.cmp(&b.path));
    let mut tx = s.pool.begin().await?;
    sqlx::query("SELECT id FROM rooms WHERE id=$1 FOR UPDATE")
        .bind(room)
        .execute(&mut *tx)
        .await?;
    let remaining = missing(&mut tx, room, &input.files).await?;
    let json = serde_json::to_value(&input.files).map_err(anyhow::Error::from)?;
    let previous: Option<(Uuid, Uuid, String, serde_json::Value)> =
        sqlx::query_as("SELECT room_id,owner_id,name,files FROM datasets WHERE id=$1")
            .bind(input.id)
            .fetch_optional(&mut *tx)
            .await?;
    if let Some(old) = previous {
        if old != (room, user.account_id.0, input.name.trim().to_owned(), json) {
            return Err(AppError::conflict(
                "The dataset upload ID is already in use.",
            ));
        }
    } else {
        let count: i64 = sqlx::query_scalar("SELECT count(*) FROM datasets WHERE room_id=$1")
            .bind(room)
            .fetch_one(&mut *tx)
            .await?;
        if count >= 8 {
            return Err(AppError::conflict(
                "A group can keep up to eight dataset versions.",
            ));
        }
        let used: i64 = sqlx::query_scalar(
            "SELECT COALESCE(sum((f->>'bytes')::bigint), 0)::bigint
             FROM datasets d, jsonb_array_elements(d.files) f WHERE room_id=$1",
        )
        .bind(room)
        .fetch_one(&mut *tx)
        .await?;
        let added = input
            .files
            .iter()
            .map(|file| file.bytes as u64)
            .sum::<u64>();
        if used as u64 + added > 8 * 1024 * 1024 * 1024 {
            return Err(AppError::conflict(
                "This group can keep up to 8 GiB of dataset versions.",
            ));
        }
        sqlx::query("INSERT INTO datasets(id,room_id,owner_id,name,files) VALUES($1,$2,$3,$4,$5)")
            .bind(input.id)
            .bind(room)
            .bind(user.account_id.0)
            .bind(input.name.trim())
            .bind(json)
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;
    Ok(Json(remaining))
}

async fn draft(
    db: &mut PgConnection,
    room: Uuid,
    id: Uuid,
    owner: Uuid,
) -> Result<Vec<DatasetFile>, AppError> {
    let record: Option<serde_json::Value> = sqlx::query_scalar(
        "SELECT files FROM datasets WHERE room_id=$1 AND id=$2 AND owner_id=$3 FOR UPDATE",
    )
    .bind(room)
    .bind(id)
    .bind(owner)
    .fetch_optional(db)
    .await?;
    parse(record.ok_or_else(|| AppError::not_found("Dataset upload not found."))?)
}

#[derive(Deserialize)]
pub struct Chunk {
    data: String,
}

pub async fn upload(
    State(s): State<Arc<AppState>>,
    user: UserAuth,
    Path((room, id, hash)): Path<(Uuid, Uuid, String)>,
    Json(body): Json<Chunk>,
) -> Result<StatusCode, AppError> {
    if !room_role(&s, room, &user).await?.can_submit() {
        return Err(AppError::forbidden("Viewers cannot upload chunks."));
    }
    let mut tx = s.pool.begin().await?;
    let manifest = draft(&mut tx, room, id, user.account_id.0).await?;
    let expected = chunks(&manifest)?
        .get(hash.as_str())
        .copied()
        .ok_or_else(|| AppError::invalid("This chunk is not part of the dataset."))?;
    if body.data.len() != expected.div_ceil(3) * 4 {
        return Err(AppError::invalid("The dataset chunk has the wrong length."));
    }
    let data = STANDARD
        .decode(body.data)
        .map_err(|_| AppError::invalid("Invalid dataset chunk encoding."))?;
    if data.len() != expected
        || hex::encode(ring::digest::digest(&ring::digest::SHA256, &data)) != hash
    {
        return Err(AppError::invalid(
            "The dataset chunk does not match its fingerprint.",
        ));
    }
    sqlx::query(
        "INSERT INTO dataset_chunks(room_id,hash,data) VALUES($1,$2,$3) ON CONFLICT DO NOTHING",
    )
    .bind(room)
    .bind(hash)
    .bind(data)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn publish(
    State(s): State<Arc<AppState>>,
    user: UserAuth,
    Path((room, id)): Path<(Uuid, Uuid)>,
) -> Result<StatusCode, AppError> {
    if !room_role(&s, room, &user).await?.can_submit() {
        return Err(AppError::forbidden("Viewers cannot publish datasets."));
    }
    let mut tx = s.pool.begin().await?;
    let manifest = draft(&mut tx, room, id, user.account_id.0).await?;
    if !missing(&mut tx, room, &manifest).await?.is_empty() {
        return Err(AppError::conflict(
            "Some dataset chunks still need to be uploaded.",
        ));
    }
    sqlx::query("UPDATE datasets SET published=true WHERE id=$1")
        .bind(id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn read_file(
    db: &mut PgConnection,
    room: Uuid,
    file: DatasetFile,
) -> Result<String, AppError> {
    if file.bytes > LEGACY_DATASET_BYTES {
        return Err(AppError::invalid("This file requires chunked download."));
    }
    let mut bytes = Vec::with_capacity(file.bytes);
    for hash in file.chunks {
        let data: Vec<u8> =
            sqlx::query_scalar("SELECT data FROM dataset_chunks WHERE room_id=$1 AND hash=$2")
                .bind(room)
                .bind(hash)
                .fetch_one(&mut *db)
                .await?;
        bytes.extend(data);
    }
    Ok(STANDARD.encode(bytes))
}

pub async fn project(
    db: &mut PgConnection,
    room: Uuid,
    id: Uuid,
) -> Result<Option<JobFiles>, AppError> {
    let Some(files) = files(db, room, id).await? else {
        return Ok(None);
    };
    if files.iter().map(|file| file.bytes as u64).sum::<u64>() > LEGACY_DATASET_BYTES as u64 {
        return Err(AppError::invalid(
            "Update the worker to use datasets larger than 64 MiB.",
        ));
    }
    let mut output = JobFiles::default();
    for file in files {
        let path = file.path.clone();
        output.0.insert(path, read_file(db, room, file).await?);
    }
    Ok(Some(output))
}

pub async fn read_chunk(
    db: &mut PgConnection,
    room: Uuid,
    id: Uuid,
    file: i32,
    at: i32,
) -> Result<Vec<u8>, AppError> {
    if file < 0 || at < 0 {
        return Err(AppError::not_found("Dataset chunk not found."));
    }
    sqlx::query_scalar(
        "SELECT c.data FROM datasets d JOIN dataset_chunks c ON c.room_id=d.room_id
         AND c.hash=(d.files->$3->'chunks'->>$4) WHERE d.room_id=$1 AND d.id=$2 AND d.published",
    )
    .bind(room)
    .bind(id)
    .bind(file)
    .bind(at)
    .fetch_optional(db)
    .await?
    .ok_or_else(|| AppError::not_found("Dataset chunk not found."))
}

pub async fn download(
    db: &mut PgConnection,
    room: Uuid,
    id: Uuid,
    index: usize,
) -> Result<Option<JobFileDownload>, AppError> {
    let Some(file) = files(db, room, id)
        .await?
        .and_then(|f| f.into_iter().nth(index))
    else {
        return Ok(None);
    };
    let path = file.path.clone();
    Ok(Some(JobFileDownload {
        path,
        data: read_file(db, room, file).await?,
    }))
}
