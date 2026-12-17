//! Distributed object memory (Phase 12, `docs/architecture/07-storage-and-checkpoints.md` §2).
//!
//! A deliberately **explicit, slower tier**, not transparent remote RAM:
//! - a workload leaves files in `/nc/out/objects/<name>/`; when it exits successfully its
//!   agent stores them in the content-addressed store and publishes the object here, fenced by
//!   the execution epoch. Objects belong to the job, or to the DISTRIBUTED group a partition
//!   or reduce stage is part of;
//! - a job lists objects in `spec.objects`; it is placed only once all of them exist, with
//!   placement preferring devices that already hold the bytes; its agent fetches them
//!   peer-to-peer from the holders (multi-source, verified) and mounts them read-only at
//!   `/nc/in/objects/<name>`. A group's reduce stage gets every object its partitions published;
//! - `pin` keeps a copy near a chosen device (replication);
//! - objects follow checkpoint retention: they live while their job does, plus the linger.

use crate::AppState;
use crate::auth::{DeviceAuth, UserAuth};
use crate::error::{ApiResult, AppError};
use crate::placement::DataSource;
use axum::Json;
use axum::extract::{Path, State};
use nc_api::control::{DeviceCommand, ObjectRegistration, ObjectView};
use nc_core::job::{JobSpec, ObjectInput, valid_object_name};
use nc_core::{DeviceId, JobId};
use serde::Deserialize;
use sqlx::{Postgres, Row, Transaction};
use std::sync::Arc;

#[derive(Deserialize)]
pub struct ExecPath {
    job: uuid::Uuid,
    epoch: i64,
}

/// The device publishes an object its workload produced. Fenced: only the current execution
/// of a running job may publish.
pub async fn register(
    State(s): State<Arc<AppState>>,
    dev: DeviceAuth,
    Path(p): Path<ExecPath>,
    Json(req): Json<ObjectRegistration>,
) -> ApiResult<ObjectView> {
    if !valid_object_name(&req.name) {
        return Err(AppError::invalid(
            "object name must be 1–64 of a-z 0-9 . _ -",
        ));
    }
    let hash = hex::decode(&req.manifest_hash)
        .ok()
        .filter(|h| h.len() == 32)
        .ok_or_else(|| AppError::invalid("manifest_hash must be 32 bytes of hex"))?;
    let mut tx = s.pool.begin().await?;
    let Some(row) = sqlx::query(
        "SELECT kind, parent_id, partition, spec #>> '{env,NC_TRAINING_ROUND}' FROM jobs WHERE id = $1 AND current_epoch = $2 AND lease_holder = $3
           AND lease_expires_at > clock_timestamp() - $4::interval
           AND state IN ('SCHEDULED','RUNNING','CHECKPOINTING','MIGRATING') AND EXISTS (SELECT 1 FROM room_devices rd WHERE rd.room_id = jobs.room_id AND rd.device_id = $3) FOR UPDATE",
    )
    .bind(p.job)
    .bind(p.epoch)
    .bind(dev.device_id.0)
    .bind(crate::routes::jobs::lease_grace(&s))
    .fetch_optional(&mut *tx)
    .await?
    else {
        return Err(AppError::new(
            axum::http::StatusCode::CONFLICT,
            nc_api::codes::STALE_EPOCH,
            "execution is no longer current (fenced)",
        ));
    };
    if row.get::<Option<String>, _>(3).is_some() && row.get::<Option<uuid::Uuid>, _>(1).is_some() {
        let kind: String = row.get(0);
        let expected = match kind.as_str() {
            "partition" => format!("gradient-{}", row.get::<i32, _>(2)),
            "reduce" => "training-state".into(),
            _ => return Err(AppError::invalid("Invalid training stage.")),
        };
        if req.name != expected {
            return Err(AppError::invalid(format!(
                "This training stage can publish only {expected}."
            )));
        }
    }
    // Stages publish into their group, so siblings and the reduce stage find them.
    let scope: uuid::Uuid = row.get::<Option<uuid::Uuid>, _>(1).unwrap_or(p.job);
    // A retried execution may publish different bytes under the same name: latest wins, and
    // holders of the old bytes no longer count.
    let id: uuid::Uuid = sqlx::query(
        "INSERT INTO objects(id, scope_job, name, manifest_hash, size_bytes, producer_job, producer_epoch)
         VALUES($1,$2,$3,$4,$5,$6,$7)
         ON CONFLICT (scope_job, name) DO UPDATE SET manifest_hash = excluded.manifest_hash,
           size_bytes = excluded.size_bytes, producer_job = excluded.producer_job,
           producer_epoch = excluded.producer_epoch, created_at = now()
         RETURNING id",
    )
    .bind(uuid::Uuid::now_v7())
    .bind(scope)
    .bind(&req.name)
    .bind(&hash)
    .bind(req.size_bytes as i64)
    .bind(p.job)
    .bind(p.epoch)
    .fetch_one(&mut *tx)
    .await?
    .get(0);
    sqlx::query("DELETE FROM object_replicas WHERE object_id = $1 AND manifest_hash <> $2")
        .bind(id)
        .bind(&hash)
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "INSERT INTO object_replicas(object_id, device_id, manifest_hash) VALUES($1,$2,$3) ON CONFLICT DO NOTHING",
    )
    .bind(id)
    .bind(dev.device_id.0)
    .bind(&hash)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    tracing::info!(object = %req.name, scope = %scope, bytes = req.size_bytes, "object published");
    let v = view(&s, id).await?;
    Ok(Json(v))
}

/// Objects of one job or group.
pub(crate) async fn for_scope(
    s: &AppState,
    scope: uuid::Uuid,
) -> Result<Vec<ObjectView>, AppError> {
    let ids: Vec<uuid::Uuid> =
        sqlx::query("SELECT id FROM objects WHERE scope_job = $1 ORDER BY name")
            .bind(scope)
            .fetch_all(&s.pool)
            .await?
            .into_iter()
            .map(|r| r.get(0))
            .collect();
    let mut out = Vec::with_capacity(ids.len());
    for id in ids {
        out.push(view(s, id).await?);
    }
    Ok(out)
}

pub(crate) async fn view_of(s: &AppState, id: uuid::Uuid) -> Result<ObjectView, AppError> {
    view(s, id).await
}

async fn view(s: &AppState, id: uuid::Uuid) -> Result<ObjectView, AppError> {
    let r = sqlx::query(
        "SELECT o.scope_job, o.name, o.manifest_hash, o.size_bytes, o.created_at,
                COALESCE(array_agg(orp.device_id ORDER BY d.last_seen_at DESC NULLS LAST)
                         FILTER (WHERE orp.device_id IS NOT NULL AND d.revoked_at IS NULL), '{}')
         FROM objects o
         LEFT JOIN object_replicas orp ON orp.object_id = o.id AND orp.manifest_hash = o.manifest_hash
         LEFT JOIN devices d ON d.id = orp.device_id
         WHERE o.id = $1 GROUP BY o.id",
    )
    .bind(id)
    .fetch_one(&s.pool)
    .await?;
    Ok(ObjectView {
        id,
        scope: JobId(r.get(0)),
        name: r.get(1),
        manifest_hash: hex::encode(r.get::<Vec<u8>, _>(2)),
        size_bytes: r.get::<i64, _>(3).max(0) as u64,
        holders: r
            .get::<Vec<uuid::Uuid>, _>(5)
            .into_iter()
            .map(DeviceId)
            .collect(),
        created_at: r.get(4),
        mount: None,
    })
}

pub(crate) async fn validate_scopes(
    tx: &mut Transaction<'_, Postgres>,
    room: uuid::Uuid,
    spec: &JobSpec,
) -> Result<(), AppError> {
    let mut scopes: Vec<_> = spec.objects.iter().map(|o| o.scope.0).collect();
    if scopes.is_empty() {
        return Ok(());
    }
    scopes.sort_unstable();
    scopes.dedup();
    let count: i64 =
        sqlx::query_scalar("SELECT count(*) FROM jobs WHERE room_id = $1 AND id = ANY($2)")
            .bind(room)
            .bind(&scopes)
            .fetch_one(&mut **tx)
            .await?;
    if count as usize != scopes.len() {
        return Err(AppError::invalid(
            "Object inputs must come from jobs in this group.",
        ));
    }
    Ok(())
}

/// Resolve a job's object inputs: `Err` names the first one that does not exist yet or has
/// no holder left.
pub(crate) async fn resolve(
    s: &AppState,
    room: uuid::Uuid,
    spec: &JobSpec,
) -> Result<Result<Vec<ObjectView>, String>, AppError> {
    let mut out = Vec::with_capacity(spec.objects.len());
    for o in &spec.objects {
        let id: Option<uuid::Uuid> =
            sqlx::query("SELECT o.id FROM objects o JOIN jobs j ON j.id = o.scope_job WHERE o.scope_job = $1 AND o.name = $2 AND j.room_id = $3")
                .bind(o.scope.0)
                .bind(&o.name)
                .bind(room)
                .fetch_optional(&s.pool)
                .await?
                .map(|r| r.get(0));
        let Some(id) = id else {
            return Ok(Err(format!(
                "waiting for object {}/{} to be published",
                o.scope, o.name
            )));
        };
        let v = view(s, id).await?;
        if v.holders.is_empty() {
            return Ok(Err(format!(
                "object {}/{} has no holder left",
                o.scope, o.name
            )));
        }
        out.push(v);
    }
    Ok(Ok(out))
}

/// Locality for placement: the bytes a job needs, and the devices that hold all of its
/// inputs (or, if none does, the holders of the largest one).
pub(crate) fn data_source(objects: &[ObjectView]) -> Option<DataSource> {
    if objects.is_empty() {
        return None;
    }
    let bytes = objects.iter().map(|o| o.size_bytes).sum();
    let mut all: Vec<DeviceId> = objects[0].holders.clone();
    for o in &objects[1..] {
        all.retain(|d| o.holders.contains(d));
    }
    let holders = if all.is_empty() {
        objects
            .iter()
            .max_by_key(|o| o.size_bytes)
            .map(|o| o.holders.clone())
            .unwrap_or_default()
    } else {
        all
    };
    Some(DataSource { holders, bytes })
}

/// Everything a group's stages published, as inputs for its reduce stage.
pub(crate) async fn of_group(
    tx: &mut Transaction<'_, Postgres>,
    group: uuid::Uuid,
) -> Result<Vec<ObjectInput>, AppError> {
    Ok(
        sqlx::query("SELECT o.name FROM objects o JOIN jobs j ON j.id=o.producer_job
                     WHERE o.scope_job=$1 AND j.state='SUCCEEDED' AND j.current_epoch=o.producer_epoch ORDER BY o.name")
            .bind(group)
            .fetch_all(&mut **tx)
            .await?
            .into_iter()
            .map(|r| ObjectInput {
                scope: JobId(group),
                name: r.get(0),
            })
            .collect(),
    )
}

/// An assigned device asks where to fetch the job's inputs (at execution start, for
/// granted, held and pre-warmed executions alike).
pub async fn inputs(
    State(s): State<Arc<AppState>>,
    dev: DeviceAuth,
    Path(job): Path<uuid::Uuid>,
) -> ApiResult<Vec<ObjectView>> {
    let (room, spec) = crate::routes::jobs::execution_inputs(&s, job, dev.device_id).await?;
    let mut objects = match resolve(&s, room, &spec).await? {
        Ok(v) => v,
        Err(why) => return Err(AppError::conflict(why)),
    };
    // The job's packages (ADR-0029), mounted where the job looks for them.
    if spec.packages.is_some() {
        match crate::environments::for_device(&s, room, &spec, dev.device_id).await? {
            Some(env) => objects.push(env),
            None => {
                return Err(AppError::conflict(
                    "the job's packages are not installed (any more)",
                ));
            }
        }
    }
    Ok(Json(objects))
}

#[derive(Deserialize)]
pub struct PinRequest {
    pub device_id: DeviceId,
}

/// Keep a copy of an object on a device of the room (pin it near its consumer).
pub async fn pin(
    State(s): State<Arc<AppState>>,
    user: UserAuth,
    Path((job, name)): Path<(uuid::Uuid, String)>,
    Json(req): Json<PinRequest>,
) -> ApiResult<ObjectView> {
    let r = sqlx::query(
        "SELECT o.id, m.role FROM objects o JOIN jobs j ON j.id = o.scope_job
         JOIN room_members m ON m.room_id = j.room_id AND m.account_id = $3
         JOIN room_devices rd ON rd.room_id = j.room_id AND rd.device_id = $4
         WHERE o.scope_job = $1 AND o.name = $2",
    )
    .bind(job)
    .bind(&name)
    .bind(user.account_id.0)
    .bind(req.device_id.0)
    .fetch_optional(&s.pool)
    .await?
    .ok_or_else(|| AppError::not_found("object not found, or the device is not in its room"))?;
    let id: uuid::Uuid = r.get(0);
    if !nc_api::control::RoomRole::parse(&r.get::<String, _>(1)).is_some_and(|r| r.can_submit()) {
        return Err(AppError::forbidden(
            "viewers cannot place data on the group's computers",
        ));
    }
    let v = view(&s, id).await?;
    if !v.holders.contains(&req.device_id) {
        let mut tx = s.pool.begin().await?;
        crate::routes::migration::enqueue(
            &mut tx,
            req.device_id,
            &DeviceCommand::ReplicateObject {
                object_id: id,
                manifest_hash: v.manifest_hash.clone(),
                holders: v.holders.clone(),
            },
        )
        .await?;
        tx.commit().await?;
        s.notifier.wake(req.device_id);
    }
    Ok(Json(v))
}

/// A device acknowledged `ReplicateObject`: it now holds the object.
pub(crate) async fn add_replica(
    tx: &mut Transaction<'_, Postgres>,
    object: uuid::Uuid,
    device: DeviceId,
    manifest_hex: &str,
) -> Result<(), AppError> {
    let hash = hex::decode(manifest_hex).map_err(anyhow::Error::from)?;
    sqlx::query(
        "INSERT INTO object_replicas(object_id, device_id, manifest_hash)
         SELECT $1, $2, $3 WHERE EXISTS (SELECT 1 FROM objects WHERE id = $1 AND manifest_hash = $3)
         ON CONFLICT DO NOTHING",
    )
    .bind(object)
    .bind(device.0)
    .bind(&hash)
    .execute(&mut **tx)
    .await?;
    Ok(())
}
