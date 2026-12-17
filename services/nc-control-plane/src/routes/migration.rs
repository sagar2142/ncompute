//! Checkpoint registration, device commands, and the migration coordinator.
//!
//! Flow (state names from `nc-migration`):
//! REQUESTED → AUTHORIZED → DEST_VALIDATED → DEST_RESERVED → DEST_PREPARING (destination
//! starts its sandbox while the source keeps running) → CHECKPOINTING (source saves
//! and pauses) → TRANSFERRING → VERIFYING → RESTORING (destination pulls missing chunks
//! peer-to-peer, verifies, restores into a held sandbox) → DEST_READY → OWNERSHIP_TRANSFERRED
//! (epoch CAS: source fenced) → RESUMED → SOURCE_STOPPED → COMPLETED.
//! Any failure before ownership moves rolls back by resuming the paused source.

use crate::AppState;
use crate::audit::{self, Event};
use crate::auth::{DeviceAuth, UserAuth};
use crate::error::{ApiResult, AppError};
use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use chrono::{DateTime, Utc};
use nc_api::codes;
use nc_api::control::*;
use nc_core::job::JobSpec;
use nc_core::{DeviceId, Epoch, JobId};
use nc_migration::State as M;
use serde::Deserialize;
use sqlx::{Postgres, Row, Transaction};
use std::sync::Arc;

/// Pre-ownership migrations stuck longer than this are failed and rolled back.
const MIGRATION_TIMEOUT_S: i64 = 180;
/// Pre-warming may include pulling the image; the source keeps running meanwhile.
const PREWARM_TIMEOUT_S: i64 = 600;

pub(crate) async fn enqueue(
    tx: &mut Transaction<'_, Postgres>,
    device: DeviceId,
    cmd: &DeviceCommand,
) -> Result<(), AppError> {
    sqlx::query("INSERT INTO device_commands(device_id, command) VALUES($1,$2)")
        .bind(device.0)
        .bind(serde_json::to_value(cmd).map_err(anyhow::Error::from)?)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

/// Validated state change + durable event.
async fn advance(
    tx: &mut Transaction<'_, Postgres>,
    id: uuid::Uuid,
    to: M,
    detail: serde_json::Value,
) -> Result<(), AppError> {
    let from: String = sqlx::query("SELECT state FROM migrations WHERE id = $1 FOR UPDATE")
        .bind(id)
        .fetch_one(&mut **tx)
        .await?
        .get(0);
    let from_s = M::parse(&from).ok_or_else(|| anyhow::anyhow!("bad migration state {from}"))?;
    nc_migration::transition(from_s, to).map_err(|e| AppError::conflict(e.to_string()))?;
    sqlx::query(
        "UPDATE migrations SET state = $2, updated_at = now(),
                finished_at = CASE WHEN $3 THEN now() ELSE finished_at END WHERE id = $1",
    )
    .bind(id)
    .bind(to.as_str())
    .bind(to.is_terminal())
    .execute(&mut **tx)
    .await?;
    sqlx::query("INSERT INTO migration_events(migration_id, from_state, to_state, detail) VALUES($1,$2,$3,$4)")
        .bind(id)
        .bind(&from)
        .bind(to.as_str())
        .bind(detail)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

async fn merge_metrics(
    tx: &mut Transaction<'_, Postgres>,
    id: uuid::Uuid,
    add: serde_json::Value,
) -> Result<(), AppError> {
    sqlx::query("UPDATE migrations SET metrics = metrics || $2 WHERE id = $1")
        .bind(id)
        .bind(add)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

/// Fail a pre-ownership migration and resume the source (no progress lost).
async fn fail_and_roll_back(
    tx: &mut Transaction<'_, Postgres>,
    id: uuid::Uuid,
    error: &str,
) -> Result<Vec<DeviceId>, AppError> {
    let r = sqlx::query("SELECT job_id, source_device, dest_device, from_epoch, state FROM migrations WHERE id = $1 FOR UPDATE")
        .bind(id)
        .fetch_one(&mut **tx)
        .await?;
    let (job, src, dst, from, state): (uuid::Uuid, uuid::Uuid, uuid::Uuid, i64, String) =
        (r.get(0), r.get(1), r.get(2), r.get(3), r.get(4));
    let st = M::parse(&state).unwrap_or(M::Failed);
    if st.is_terminal() || st == M::Failed {
        return Ok(vec![]);
    }
    sqlx::query("UPDATE migrations SET error = $2 WHERE id = $1")
        .bind(id)
        .bind(error)
        .execute(&mut **tx)
        .await?;
    advance(tx, id, M::Failed, serde_json::json!({ "error": error })).await?;
    let mut woke = vec![DeviceId(dst)];
    if nc_migration::recovery_for(st) == nc_migration::Recovery::ResumeSource {
        enqueue(
            tx,
            DeviceId(dst),
            &DeviceCommand::AbortPrepare {
                job_id: JobId(job),
                migration_id: id,
            },
        )
        .await?;
        // Before CHECKPOINTING (pre-warming) the source was never paused: nothing to resume.
        if st.source_paused() {
            enqueue(
                tx,
                DeviceId(src),
                &DeviceCommand::Resume {
                    job_id: JobId(job),
                    epoch: Epoch(from as u64),
                    migration_id: None,
                },
            )
            .await?;
        }
        sqlx::query("UPDATE jobs SET state = 'RUNNING', updated_at = now() WHERE id = $1 AND state = 'MIGRATING' AND current_epoch = $2")
            .bind(job)
            .bind(from)
            .execute(&mut **tx)
            .await?;
        advance(
            tx,
            id,
            M::RolledBack,
            serde_json::json!({ "recovery": "source resumed from where it paused" }),
        )
        .await?;
        woke.push(DeviceId(src));
    }
    Ok(woke)
}

/// The source execution ended (completed, failed, cancelled, rejected, or lost its lease)
/// while a migration of the job was in flight: fail it without resuming anything, and
/// release a destination that never took ownership (a pre-warmed or held sandbox).
pub(crate) async fn abandon_for_job(
    tx: &mut Transaction<'_, Postgres>,
    job: uuid::Uuid,
    why: &str,
) -> Result<Vec<DeviceId>, AppError> {
    let rows = sqlx::query(
        "SELECT id, dest_device, state FROM migrations
         WHERE job_id = $1 AND state NOT IN ('COMPLETED','FAILED','ROLLED_BACK') FOR UPDATE",
    )
    .bind(job)
    .fetch_all(&mut **tx)
    .await?;
    let mut woke = Vec::new();
    for r in rows {
        let (id, dst, state): (uuid::Uuid, uuid::Uuid, String) = (r.get(0), r.get(1), r.get(2));
        let st = M::parse(&state).unwrap_or(M::Failed);
        if st.ownership_moved() {
            continue; // the destination already owns the job; this is its own execution
        }
        sqlx::query("UPDATE migrations SET error = $2 WHERE id = $1")
            .bind(id)
            .bind(why)
            .execute(&mut **tx)
            .await?;
        advance(tx, id, M::Failed, serde_json::json!({ "error": why })).await?;
        enqueue(
            tx,
            DeviceId(dst),
            &DeviceCommand::AbortPrepare {
                job_id: JobId(job),
                migration_id: id,
            },
        )
        .await?;
        woke.push(DeviceId(dst));
    }
    Ok(woke)
}

// ---------------------------------------------------------------- checkpoints

#[derive(Deserialize)]
pub struct ExecPath {
    job: uuid::Uuid,
    epoch: i64,
}

/// Register a checkpoint. Conditional on the epoch still being current (fencing).
pub async fn register_checkpoint(
    State(s): State<Arc<AppState>>,
    dev: DeviceAuth,
    Path(p): Path<ExecPath>,
    Json(req): Json<CheckpointRegistration>,
) -> ApiResult<CheckpointView> {
    let hash = nc_core::Hash32::from_hex(&req.manifest_hash)
        .map_err(|e| AppError::invalid(e.to_string()))?;
    let mut tx = s.pool.begin().await?;
    let Some(job) = sqlx::query(
        "SELECT room_id, spec FROM jobs WHERE id = $1 AND current_epoch = $2 AND lease_holder = $3
           AND lease_expires_at > clock_timestamp() - $4::interval
           AND state IN ('RUNNING','CHECKPOINTING','MIGRATING') AND EXISTS (SELECT 1 FROM room_devices rd WHERE rd.room_id = jobs.room_id AND rd.device_id = $3) FOR UPDATE",
    )
    .bind(p.job)
    .bind(p.epoch)
    .bind(dev.device_id.0)
    .bind(crate::routes::jobs::lease_grace(&s))
    .fetch_optional(&mut *tx)
    .await?
    else {
        return Err(AppError::new(
            StatusCode::CONFLICT,
            codes::STALE_EPOCH,
            "execution is no longer current (fenced)",
        ));
    };
    let room: uuid::Uuid = job.get(0);
    let spec: JobSpec = serde_json::from_value(job.get(1)).map_err(anyhow::Error::from)?;
    // Idempotent: a device that retries after a lost reply gets the checkpoint it already
    // registered (same id), not a second one.
    let id: uuid::Uuid = sqlx::query(
        "INSERT INTO checkpoints(id, job_id, epoch, seq, manifest_hash, size_bytes, new_bytes, step, state_digest, meta)
         VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10)
         ON CONFLICT (job_id, epoch, seq) DO UPDATE SET seq = checkpoints.seq
         RETURNING id",
    )
    .bind(uuid::Uuid::now_v7())
    .bind(p.job)
    .bind(p.epoch)
    .bind(req.seq as i64)
    .bind(&hash.0[..])
    .bind(req.size_bytes as i64)
    .bind(req.new_bytes as i64)
    .bind(req.step.map(|x| x as i64))
    .bind(&req.state_digest)
    .bind(serde_json::json!({ "create_ms": req.create_ms, "ingest_ms": req.ingest_ms }))
    .fetch_one(&mut *tx)
    .await?
    .get(0);
    sqlx::query("INSERT INTO checkpoint_replicas(checkpoint_id, device_id) VALUES($1,$2) ON CONFLICT DO NOTHING")
        .bind(id)
        .bind(dev.device_id.0)
        .execute(&mut *tx)
        .await?;
    // Replication: ask other online room devices to keep a copy (spec.checkpoint.replicas).
    let wanted = i64::from(spec.checkpoint.replicas.saturating_sub(1));
    let mut woke = Vec::new();
    if wanted > 0 {
        let targets: Vec<uuid::Uuid> = sqlx::query(
            "SELECT d.id FROM room_devices rd JOIN devices d ON d.id = rd.device_id
             LEFT JOIN sharing_policies sp ON sp.device_id = d.id
             WHERE rd.room_id = $1 AND d.id <> $2 AND d.revoked_at IS NULL AND d.last_seen_at > $3
               AND COALESCE((sp.policy->>'enabled')::boolean, false)
             ORDER BY d.id LIMIT $4",
        )
        .bind(room)
        .bind(dev.device_id.0)
        .bind(Utc::now() - s.config.online_window)
        .bind(wanted)
        .fetch_all(&mut *tx)
        .await?
        .into_iter()
        .map(|r| r.get(0))
        .collect();
        for t in targets {
            enqueue(
                &mut tx,
                DeviceId(t),
                &DeviceCommand::Replicate {
                    manifest_hash: req.manifest_hash.clone(),
                    from: dev.device_id,
                    checkpoint_id: id,
                },
            )
            .await?;
            woke.push(DeviceId(t));
        }
    }
    audit::append_tx(
        &mut tx,
        Event {
            actor_account: None,
            actor_device: Some(dev.device_id),
            action: "checkpoint.register",
            target: Some(format!("job:{}", p.job)),
            detail: serde_json::json!({ "epoch": p.epoch, "seq": req.seq, "manifest": req.manifest_hash, "bytes": req.size_bytes }),
        },
    )
    .await?;
    tx.commit().await?;
    for d in woke {
        s.notifier.wake(d);
    }
    Ok(Json(CheckpointView {
        id,
        epoch: Epoch(p.epoch as u64),
        seq: req.seq,
        manifest_hash: req.manifest_hash,
        size_bytes: req.size_bytes,
        new_bytes: req.new_bytes,
        step: req.step,
        state_digest: req.state_digest,
        created_at: Utc::now(),
        holders: vec![dev.device_id.to_string()],
    }))
}

/// Newest registered checkpoint that a live device can serve (online holders first).
/// Falls back to the newest checkpoint if none has an online holder (the holder may return).
pub(crate) async fn latest_restore_source(
    s: &AppState,
    job: uuid::Uuid,
) -> Result<Option<RestoreSource>, AppError> {
    let Some(r) = sqlx::query(
        "SELECT c.id, c.seq, c.manifest_hash, c.state_digest FROM checkpoints c WHERE c.job_id = $1
         ORDER BY EXISTS (SELECT 1 FROM checkpoint_replicas cr JOIN devices d ON d.id = cr.device_id
                          WHERE cr.checkpoint_id = c.id AND d.revoked_at IS NULL AND d.last_seen_at > $2) DESC,
                  c.created_at DESC
         LIMIT 1",
    )
    .bind(job)
    .bind(Utc::now() - s.config.online_window)
    .fetch_optional(&s.pool)
    .await?
    else {
        return Ok(None);
    };
    let id: uuid::Uuid = r.get(0);
    let holders: Vec<DeviceId> = sqlx::query(
        "SELECT cr.device_id FROM checkpoint_replicas cr JOIN devices d ON d.id = cr.device_id
         WHERE cr.checkpoint_id = $1 AND d.revoked_at IS NULL
         ORDER BY (d.last_seen_at > $2) DESC, cr.at",
    )
    .bind(id)
    .bind(Utc::now() - s.config.online_window)
    .fetch_all(&s.pool)
    .await?
    .into_iter()
    .map(|r| DeviceId(r.get(0)))
    .collect();
    Ok(Some(RestoreSource {
        checkpoint_id: id,
        seq: r.get::<i64, _>(1) as u64,
        manifest_hash: hex::encode(r.get::<Vec<u8>, _>(2)),
        holders,
        state_digest: r.get(3),
    }))
}

// ---------------------------------------------------------------- commands

pub(crate) async fn pending_commands(
    s: &AppState,
    device: uuid::Uuid,
) -> Result<Vec<CommandEnvelope>, AppError> {
    let rows = sqlx::query(
        "SELECT c.id, c.command FROM device_commands c
         LEFT JOIN checkpoints p ON p.id = (c.command->>'checkpoint_id')::uuid
         LEFT JOIN objects o ON o.id = (c.command->>'object_id')::uuid
         LEFT JOIN jobs j ON j.id = COALESCE((c.command->>'job_id')::uuid, p.job_id, o.scope_job)
         LEFT JOIN migrations m ON m.id = (c.command->>'migration_id')::uuid
         WHERE c.device_id = $1 AND c.acked_at IS NULL
           AND (c.command->>'type' = 'abort_prepare' OR EXISTS (
               SELECT 1 FROM room_devices rd WHERE rd.device_id = $1 AND rd.room_id = j.room_id
           ))
           AND CASE c.command->>'type'
             WHEN 'prewarm' THEN m.dest_device = $1 AND m.state = 'DEST_PREPARING'
             WHEN 'prepare_restore' THEN m.dest_device = $1 AND m.state = 'TRANSFERRING'
             ELSE true
           END
         ORDER BY c.id LIMIT 50",
    )
    .bind(device)
    .fetch_all(&s.pool)
    .await?;
    Ok(rows
        .into_iter()
        .filter_map(|r| {
            Some(CommandEnvelope {
                id: r.get(0),
                command: serde_json::from_value(r.get(1)).ok()?,
            })
        })
        .collect())
}

#[derive(Deserialize)]
pub struct CmdPath {
    id: uuid::Uuid,
    cmd: i64,
}

/// Device reports the outcome of a command; drives the migration state machine.
pub async fn ack_command(
    State(s): State<Arc<AppState>>,
    dev: DeviceAuth,
    Path(p): Path<CmdPath>,
    Json(ack): Json<CommandAck>,
) -> ApiResult<serde_json::Value> {
    if dev.device_id.0 != p.id {
        return Err(AppError::forbidden("token does not belong to this device"));
    }
    let mut tx = s.pool.begin().await?;
    let Some(row) = sqlx::query(
        "UPDATE device_commands SET acked_at = now(), result = $3 WHERE id = $1 AND device_id = $2 AND acked_at IS NULL RETURNING command",
    )
    .bind(p.cmd)
    .bind(p.id)
    .bind(serde_json::to_value(&ack).map_err(anyhow::Error::from)?)
    .fetch_optional(&mut *tx)
    .await?
    else {
        return Ok(Json(serde_json::json!({ "duplicate": true })));
    };
    let cmd: DeviceCommand = serde_json::from_value(row.get(0)).map_err(anyhow::Error::from)?;
    let mut wake: Vec<DeviceId> = Vec::new();
    match cmd {
        DeviceCommand::Prewarm {
            migration_id: m,
            job_id,
            ..
        } => {
            let r = sqlx::query(
                "SELECT source_device, from_epoch, state FROM migrations WHERE id = $1 FOR UPDATE",
            )
            .bind(m)
            .fetch_one(&mut *tx)
            .await?;
            let (src, from, state): (uuid::Uuid, i64, String) = (r.get(0), r.get(1), r.get(2));
            if state != M::DestPreparing.as_str() {
                // Rolled back or timed out meanwhile; the abort reaches the destination.
            } else if !ack.ok {
                wake.extend(
                    fail_and_roll_back(
                        &mut tx,
                        m,
                        ack.error
                            .as_deref()
                            .unwrap_or("destination could not start"),
                    )
                    .await?,
                );
            } else {
                merge_metrics(&mut tx, m, serde_json::json!({ "prewarm": ack.data })).await?;
                // The source kept running while the destination warmed up; it may have
                // finished or lost its lease since.
                let moved = sqlx::query(
                    "UPDATE jobs SET state = 'MIGRATING', updated_at = now()
                     WHERE id = $1 AND current_epoch = $2 AND lease_holder = $3 AND state = 'RUNNING'
                       AND lease_expires_at > clock_timestamp() - $5::interval
                       AND EXISTS (SELECT 1 FROM room_devices rd WHERE rd.room_id = jobs.room_id AND rd.device_id = $3)
                       AND EXISTS (SELECT 1 FROM room_devices rd WHERE rd.room_id = jobs.room_id AND rd.device_id = $4)",
                )
                .bind(job_id.0)
                .bind(from)
                .bind(src)
                .bind(dev.device_id.0)
                .bind(crate::routes::jobs::lease_grace(&s))
                .execute(&mut *tx)
                .await?
                .rows_affected();
                if moved != 1 {
                    wake.extend(
                        fail_and_roll_back(
                            &mut tx,
                            m,
                            "job finished or changed state before the checkpoint",
                        )
                        .await?,
                    );
                } else {
                    enqueue(
                        &mut tx,
                        DeviceId(src),
                        &DeviceCommand::Checkpoint {
                            job_id,
                            epoch: Epoch(from as u64),
                            pause: true,
                            migration_id: Some(m),
                        },
                    )
                    .await?;
                    advance(
                        &mut tx,
                        m,
                        M::Checkpointing,
                        serde_json::json!({ "source": src, "prewarm_ms": ack.data.get("warm_ms") }),
                    )
                    .await?;
                    wake.push(DeviceId(src));
                }
            }
        }
        DeviceCommand::Checkpoint {
            migration_id: Some(m),
            job_id,
            epoch,
            ..
        } => {
            if !ack.ok {
                wake.extend(
                    fail_and_roll_back(
                        &mut tx,
                        m,
                        ack.error.as_deref().unwrap_or("checkpoint failed"),
                    )
                    .await?,
                );
            } else {
                let ck: uuid::Uuid = ack
                    .data
                    .get("checkpoint_id")
                    .and_then(|v| v.as_str())
                    .and_then(|v| v.parse().ok())
                    .ok_or_else(|| AppError::invalid("ack data.checkpoint_id missing"))?;
                let r = sqlx::query(
                    "SELECT dest_device, state, dest_gpu_index FROM migrations WHERE id = $1",
                )
                .bind(m)
                .fetch_one(&mut *tx)
                .await?;
                let (dest, state): (uuid::Uuid, String) = (r.get(0), r.get(1));
                let dest_gpu: Option<u32> = r.get::<Option<i32>, _>(2).map(|g| g as u32);
                if state == M::Checkpointing.as_str() {
                    sqlx::query("UPDATE migrations SET checkpoint_id = $2 WHERE id = $1")
                        .bind(m)
                        .bind(ck)
                        .execute(&mut *tx)
                        .await?;
                    merge_metrics(&mut tx, m, serde_json::json!({ "checkpoint": ack.data }))
                        .await?;
                    advance(
                        &mut tx,
                        m,
                        M::Transferring,
                        serde_json::json!({ "checkpoint_id": ck }),
                    )
                    .await?;
                    let spec: JobSpec = serde_json::from_value(
                        sqlx::query("SELECT spec FROM jobs WHERE id = $1")
                            .bind(job_id.0)
                            .fetch_one(&mut *tx)
                            .await?
                            .get(0),
                    )
                    .map_err(anyhow::Error::from)?;
                    tx.commit().await?;
                    let source = latest_restore_source(&s, job_id.0)
                        .await?
                        .filter(|r| r.checkpoint_id == ck);
                    let Some(source) = source else {
                        return Err(AppError::invalid("checkpoint not registered"));
                    };
                    let mut tx = s.pool.begin().await?;
                    enqueue(
                        &mut tx,
                        DeviceId(dest),
                        &DeviceCommand::PrepareRestore {
                            migration_id: m,
                            job_id,
                            target_epoch: Epoch(epoch.0 + 1),
                            spec: Box::new(spec),
                            source,
                            gpu_index: dest_gpu,
                        },
                    )
                    .await?;
                    tx.commit().await?;
                    s.notifier.wake(DeviceId(dest));
                    return Ok(Json(serde_json::json!({ "ok": true })));
                }
            }
        }
        DeviceCommand::PrepareRestore {
            migration_id: m,
            job_id,
            target_epoch,
            ..
        } => {
            if !ack.ok {
                wake.extend(
                    fail_and_roll_back(
                        &mut tx,
                        m,
                        ack.error.as_deref().unwrap_or("restore failed"),
                    )
                    .await?,
                );
            } else {
                merge_metrics(&mut tx, m, serde_json::json!({ "restore": ack.data })).await?;
                advance(
                    &mut tx,
                    m,
                    M::Verifying,
                    serde_json::json!({ "transfer": ack.data.get("transfer") }),
                )
                .await?;
                advance(
                    &mut tx,
                    m,
                    M::Restoring,
                    serde_json::json!({ "verified": true }),
                )
                .await?;
                advance(
                    &mut tx,
                    m,
                    M::DestReady,
                    serde_json::json!({ "state_digest": ack.data.get("state_digest") }),
                )
                .await?;
                // Ownership transfer: epoch CAS from the paused source to the ready destination.
                let r =
                    sqlx::query("SELECT source_device, from_epoch FROM migrations WHERE id = $1")
                        .bind(m)
                        .fetch_one(&mut *tx)
                        .await?;
                let (src, from): (uuid::Uuid, i64) = (r.get(0), r.get(1));
                let moved = sqlx::query(
                    "UPDATE jobs SET current_epoch = $2, lease_holder = $3, lease_expires_at = now() + $4::interval,
                            state = 'RUNNING', updated_at = now()
                     WHERE id = $1 AND current_epoch = $5 AND lease_holder = $6 AND state = 'MIGRATING'
                       AND lease_expires_at > clock_timestamp() - $7::interval
                       AND EXISTS (SELECT 1 FROM room_devices rd WHERE rd.room_id = jobs.room_id AND rd.device_id = $6)
                       AND EXISTS (SELECT 1 FROM room_devices rd WHERE rd.room_id = jobs.room_id AND rd.device_id = $3)",
                )
                .bind(job_id.0)
                .bind(target_epoch.0 as i64)
                .bind(dev.device_id.0)
                .bind(format!("{} seconds", s.config.lease_ttl.num_seconds()))
                .bind(from)
                .bind(src)
                .bind(crate::routes::jobs::lease_grace(&s))
                .execute(&mut *tx)
                .await?
                .rows_affected();
                if moved != 1 {
                    wake.extend(
                        fail_and_roll_back(
                            &mut tx,
                            m,
                            "ownership transfer lost the epoch compare-and-set",
                        )
                        .await?,
                    );
                } else {
                    sqlx::query("UPDATE job_executions SET state = 'FENCED', ended_at = now(), reason = 'migrated' WHERE job_id = $1 AND epoch = $2")
                        .bind(job_id.0)
                        .bind(from)
                        .execute(&mut *tx)
                        .await?;
                    sqlx::query("INSERT INTO job_executions(job_id, epoch, device_id, state, started_at, reason, gpu_index)
                                 SELECT $1,$2,$3,'RUNNING',now(),'migration destination', dest_gpu_index FROM migrations WHERE id = $4")
                        .bind(job_id.0)
                        .bind(target_epoch.0 as i64)
                        .bind(dev.device_id.0)
                        .bind(m)
                        .execute(&mut *tx)
                        .await?;
                    sqlx::query("UPDATE migrations SET to_epoch = $2 WHERE id = $1")
                        .bind(m)
                        .bind(target_epoch.0 as i64)
                        .execute(&mut *tx)
                        .await?;
                    advance(
                        &mut tx,
                        m,
                        M::OwnershipTransferred,
                        serde_json::json!({ "from_epoch": from, "to_epoch": target_epoch.0 }),
                    )
                    .await?;
                    enqueue(
                        &mut tx,
                        dev.device_id,
                        &DeviceCommand::Resume {
                            job_id,
                            epoch: target_epoch,
                            migration_id: Some(m),
                        },
                    )
                    .await?;
                    audit::append_tx(
                        &mut tx,
                        Event {
                            actor_account: None,
                            actor_device: Some(dev.device_id),
                            action: "job.ownership_transferred",
                            target: Some(format!("job:{job_id}")),
                            detail: serde_json::json!({ "migration": m, "from_epoch": from, "to_epoch": target_epoch.0, "from_device": src }),
                        },
                    )
                    .await?;
                    wake.push(dev.device_id);
                    wake.push(DeviceId(src)); // source sees its epoch leave the valid set → stops
                }
            }
        }
        DeviceCommand::Resume {
            migration_id: Some(m),
            ..
        } => {
            if ack.ok {
                let started: DateTime<Utc> = sqlx::query("SELECT at FROM migration_events WHERE migration_id = $1 AND to_state = 'CHECKPOINTING'")
                    .bind(m)
                    .fetch_one(&mut *tx)
                    .await?
                    .get(0);
                let interruption_ms = (Utc::now() - started).num_milliseconds();
                merge_metrics(&mut tx, m, serde_json::json!({ "interruption_upper_bound_ms": interruption_ms, "resume": ack.data })).await?;
                advance(&mut tx, m, M::Resumed, serde_json::json!({})).await?;
                advance(&mut tx, m, M::SourceStopped, serde_json::json!({ "how": "source fenced by epoch; agent stops its paused sandbox on next poll" })).await?;
                advance(
                    &mut tx,
                    m,
                    M::Completed,
                    serde_json::json!({ "interruption_upper_bound_ms": interruption_ms }),
                )
                .await?;
            }
        }
        DeviceCommand::ReplicateObject {
            object_id,
            manifest_hash,
            ..
        } if ack.ok => {
            crate::objects::add_replica(&mut tx, object_id, dev.device_id, &manifest_hash).await?;
        }
        DeviceCommand::Replicate { checkpoint_id, .. } if ack.ok => {
            sqlx::query("INSERT INTO checkpoint_replicas(checkpoint_id, device_id) VALUES($1,$2) ON CONFLICT DO NOTHING")
                .bind(checkpoint_id)
                .bind(dev.device_id.0)
                .execute(&mut *tx)
                .await?;
        }
        // A job making room for a higher-priority one saved its checkpoint (or could not).
        DeviceCommand::Checkpoint {
            migration_id: None,
            job_id,
            epoch,
            ..
        } => {
            wake.extend(crate::fairshare::checkpoint_done(&mut tx, job_id, epoch, ack.ok).await?);
        }
        _ => {}
    }
    tx.commit().await?;
    for d in wake {
        s.notifier.wake(d);
    }
    Ok(Json(serde_json::json!({ "ok": true })))
}

// ---------------------------------------------------------------- migration request

/// Who asked for a migration, and why it is allowed.
pub(crate) struct Requester {
    /// `None` = the rebalancer.
    pub account: Option<nc_core::AccountId>,
    /// Detail for the REQUESTED event.
    pub requested: serde_json::Value,
    /// Detail for the AUTHORIZED event.
    pub authorized: serde_json::Value,
}

pub(crate) struct Started {
    pub id: uuid::Uuid,
    pub dest: DeviceId,
}

/// Validate and start a migration: REQUESTED → … → CHECKPOINTING. Shared by manual
/// requests and the rebalancer, so both pass the same checks: migratable adapter, RUNNING
/// job, destination through the scheduler's hard filters, one active migration per job.
pub(crate) async fn start_migration(
    s: &AppState,
    job: uuid::Uuid,
    dest: Option<DeviceId>,
    reason: String,
    by: Requester,
    extra_metrics: Option<serde_json::Value>,
) -> Result<Started, AppError> {
    let mut tx = s.pool.begin().await?;
    let r = sqlx::query(
        "SELECT room_id, state, current_epoch, lease_holder, spec FROM jobs WHERE id = $1 FOR UPDATE",
    )
    .bind(job)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or_else(|| AppError::not_found("job not found"))?;
    let spec: JobSpec = serde_json::from_value(r.get(4)).map_err(anyhow::Error::from)?;
    if !spec.checkpoint.adapter.is_migratable() {
        return Err(AppError::conflict(
            "this job does not support checkpointing (adapter none); it cannot migrate",
        ));
    }
    if r.get::<String, _>(1) != "RUNNING" {
        return Err(AppError::conflict("only RUNNING jobs can migrate"));
    }
    let from: i64 = r.get(2);
    let src = DeviceId(
        r.get::<Option<uuid::Uuid>, _>(3)
            .ok_or_else(|| AppError::conflict("job has no lease holder"))?,
    );
    let room: uuid::Uuid = r.get(0);

    // Destination validation through the scheduler's hard filters (+ scoring if unspecified).
    let mut pinned = spec.clone();
    pinned.placement.pin_device = dest;
    let excluded = [src];
    // The checkpoint will be created on the source; prefer destinations with a replica or a
    // fast measured link to it.
    let mut data = crate::placement::checkpoint_data(&mut tx, job)
        .await?
        .unwrap_or(crate::placement::DataSource {
            holders: Vec::new(),
            bytes: 0,
        });
    if !data.holders.contains(&src) {
        data.holders.push(src);
    }
    // The destination's capacity is reserved in this transaction (DEST_RESERVED): count it
    // against grants made at the same moment.
    crate::placement::lock_capacity(&mut tx).await?;
    let mut candidates =
        crate::placement::load_candidates(&mut tx, s, room, &spec, Some(&data)).await?;
    // Its packages must be there for the destination's processor type too.
    if let Some(p) = crate::environments::installed(s, room, &spec).await? {
        p.mark(&mut candidates);
    }
    let decision = nc_scheduler::place(
        &nc_scheduler::JobRequest {
            spec: &pinned,
            excluded: &excluded,
            submitter_device: None,
            input_bytes: data.bytes,
        },
        &candidates,
    );
    let Some(chosen) = decision.chosen else {
        let why = decision
            .candidates
            .iter()
            .find(|c| Some(c.device_id) == dest)
            .map(|c| c.rejections.join("; "))
            .unwrap_or_else(|| decision.summary.clone());
        return Err(AppError::conflict(format!(
            "no compatible destination: {why}"
        )));
    };
    let id = uuid::Uuid::now_v7();
    sqlx::query(
        "INSERT INTO migrations(id, job_id, source_device, dest_device, from_epoch, state, reason, requested_by, metrics, dest_gpu_index)
         VALUES($1,$2,$3,$4,$5,'REQUESTED',$6,$7,$8,$9)",
    )
    .bind(id)
    .bind(job)
    .bind(src.0)
    .bind(chosen.0)
    .bind(from)
    .bind(&reason)
    .bind(by.account.map(|a| a.0))
    .bind(extra_metrics.unwrap_or_else(|| serde_json::json!({})))
    .bind(decision.gpu_index.map(|g| g as i32))
    .execute(&mut *tx)
    .await
    .map_err(|e| match AppError::from(e) {
        e if e.status == StatusCode::CONFLICT => AppError::conflict("a migration is already in progress for this job"),
        e => e,
    })?;
    sqlx::query("INSERT INTO migration_events(migration_id, from_state, to_state, detail) VALUES($1, NULL, 'REQUESTED', $2)")
        .bind(id)
        .bind(&by.requested)
        .execute(&mut *tx)
        .await?;
    advance(&mut tx, id, M::Authorized, by.authorized).await?;
    advance(
        &mut tx,
        id,
        M::DestValidated,
        serde_json::json!({ "decision": decision.summary }),
    )
    .await?;
    advance(
        &mut tx,
        id,
        M::DestReserved,
        serde_json::json!({ "resources": spec.resources }),
    )
    .await?;
    // Pre-warm: the destination starts its sandbox while the source keeps running. The
    // source is asked to checkpoint (and pause) only when the destination is warm (ack of
    // Prewarm), and the job turns MIGRATING then.
    enqueue(
        &mut tx,
        chosen,
        &DeviceCommand::Prewarm {
            migration_id: id,
            job_id: JobId(job),
            target_epoch: Epoch(from as u64 + 1),
            spec: Box::new(spec.clone()),
            gpu_index: decision.gpu_index,
        },
    )
    .await?;
    advance(
        &mut tx,
        id,
        M::DestPreparing,
        serde_json::json!({ "dest": chosen }),
    )
    .await?;
    audit::append_tx(
        &mut tx,
        Event {
            actor_account: by.account,
            actor_device: None,
            action: if by.account.is_some() {
                "job.migrate"
            } else {
                "job.auto_migrate"
            },
            target: Some(format!("job:{job}")),
            detail: serde_json::json!({ "migration": id, "from": src, "to": chosen, "reason": reason }),
        },
    )
    .await?;
    tx.commit().await?;
    s.notifier.wake(chosen);
    Ok(Started { id, dest: chosen })
}

/// Manual migration requested by the job's submitter or a room manager.
pub async fn migrate(
    State(s): State<Arc<AppState>>,
    user: UserAuth,
    Path(job): Path<uuid::Uuid>,
    Json(req): Json<MigrateRequest>,
) -> ApiResult<MigrationView> {
    let r = sqlx::query(
        "SELECT j.submitter_id, m.role
         FROM jobs j LEFT JOIN room_members m ON m.room_id = j.room_id AND m.account_id = $2 WHERE j.id = $1",
    )
    .bind(job)
    .bind(user.account_id.0)
    .fetch_optional(&s.pool)
    .await?
    .ok_or_else(|| AppError::not_found("job not found"))?;
    let role = r
        .get::<Option<String>, _>(1)
        .and_then(|x| RoomRole::parse(&x))
        .ok_or_else(|| AppError::not_found("job not found"))?;
    if r.get::<uuid::Uuid, _>(0) != user.account_id.0 && !role.can_manage() {
        return Err(AppError::forbidden(
            "only the submitter or a room manager can migrate a job",
        ));
    }
    let started = start_migration(
        &s,
        job,
        req.dest_device,
        req.reason.clone().unwrap_or_else(|| "manual".into()),
        Requester {
            account: Some(user.account_id),
            requested: serde_json::json!({ "by": user.email }),
            authorized: serde_json::json!({ "role": role.as_str() }),
        },
        None,
    )
    .await?;
    migration_view(&s, started.id).await.map(Json)
}

/// Fail + roll back pre-ownership migrations that stalled.
/// Release checkpoint replicas that retention no longer needs: all but the newest
/// `per_job` checkpoints of each job, and every checkpoint of a job that finished more than
/// `linger` ago. A checkpoint an active migration is using is never released. Devices learn
/// the result through `retain` in heartbeat responses and collect the data.
pub(crate) async fn retention_sweep(s: &AppState) -> Result<u64, AppError> {
    let r = &s.config.retention;
    let n = sqlx::query(
        "DELETE FROM checkpoint_replicas cr USING checkpoints c, jobs j
         WHERE cr.checkpoint_id = c.id AND j.id = c.job_id
           AND NOT EXISTS (SELECT 1 FROM migrations m WHERE m.checkpoint_id = c.id
                           AND m.state NOT IN ('COMPLETED','FAILED','ROLLED_BACK'))
           AND ( (j.state IN ('SUCCEEDED','FAILED','CANCELLED')
                  AND j.finished_at < now() - make_interval(secs => $2))
              OR c.id IN (SELECT id FROM (
                    SELECT id, row_number() OVER (PARTITION BY job_id ORDER BY created_at DESC, epoch DESC, seq DESC) AS rn
                    FROM checkpoints) ranked WHERE rn > $1) )",
    )
    .bind(i64::from(r.per_job.max(1)))
    .bind(r.linger.as_secs_f64())
    .execute(&s.pool)
    .await?
    .rows_affected();
    if n > 0 {
        tracing::info!(released = n, "checkpoint replicas released by retention");
    }
    // Objects live as long as their job (or group), plus the linger; and as long as a job that
    // takes one as an input has not finished, plus the linger. A shared model's copy is the
    // finished download's object: without the second rule it went an hour after the download,
    // under a model server still serving it, and a start that chose it waited forever. The
    // linger of a downloaded model is days, so a model stopped in the evening starts in the
    // morning without downloading it again.
    let o = sqlx::query(
        "DELETE FROM objects o USING (
             SELECT x.id, p.room_id, p.name, p.state, p.finished_at,
                    CASE WHEN x.name = $5 AND starts_with(p.name, $3) THEN make_interval(days => $4)
                         ELSE make_interval(secs => $1) END AS linger
             FROM objects x JOIN jobs p ON p.id = x.scope_job
           ) j WHERE j.id = o.id
           AND j.state IN ('SUCCEEDED','FAILED','CANCELLED') AND j.finished_at < now() - j.linger
           AND NOT EXISTS (SELECT 1 FROM jobs k WHERE k.room_id = j.room_id
                           AND k.spec->'objects' @> jsonb_build_array(jsonb_build_object('scope', o.scope_job, 'name', o.name))
                           AND (k.state NOT IN ('SUCCEEDED','FAILED','CANCELLED')
                                OR k.finished_at > now() - j.linger))
           AND NOT EXISTS (SELECT 1 FROM environments e WHERE e.install_job = o.scope_job
                           AND e.last_used_at > now() - make_interval(days => $2))
           -- What a model was taught is kept until a member removes it (crate::models::remove).
           AND NOT (o.name = $7 AND j.state = 'SUCCEEDED' AND starts_with(j.name, $6))
           AND NOT (o.name = 'training-state' AND EXISTS (
               SELECT 1 FROM automations a WHERE a.room_id=j.room_id AND a.training IS NOT NULL
                 AND (o.scope_job = a.jobs[a.step+1] OR (a.status <> 'succeeded' AND o.scope_job = a.jobs[a.step]))
           ))",
    )
    .bind(r.linger.as_secs_f64())
    .bind(crate::environments::KEEP_UNUSED_DAYS as i32)
    .bind(crate::models::DOWNLOAD)
    .bind(crate::models::KEEP_UNUSED_DAYS as i32)
    .bind(crate::models::OBJECT)
    .bind(crate::models::TEACH)
    .bind(crate::models::TAUGHT)
    .execute(&s.pool)
    .await?
    .rows_affected();
    if o > 0 {
        tracing::info!(released = o, "objects released by retention");
    }
    Ok(n + o)
}

/// Manifests (hex) `device` is a registered holder of.
pub(crate) async fn retained_manifests(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    device: uuid::Uuid,
) -> Result<Vec<String>, AppError> {
    Ok(sqlx::query(
        "SELECT DISTINCT c.manifest_hash FROM checkpoint_replicas cr
         JOIN checkpoints c ON c.id = cr.checkpoint_id WHERE cr.device_id = $1
         UNION
         SELECT o.manifest_hash FROM object_replicas orp
         JOIN objects o ON o.id = orp.object_id AND o.manifest_hash = orp.manifest_hash
         WHERE orp.device_id = $1",
    )
    .bind(device)
    .fetch_all(&mut **tx)
    .await?
    .into_iter()
    .map(|r| hex::encode(r.get::<Vec<u8>, _>(0)))
    .collect())
}

/// The device reports it no longer holds these manifests: stop offering it as a source.
pub(crate) async fn drop_replicas(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    device: uuid::Uuid,
    manifests: &[String],
) -> Result<u64, AppError> {
    let hashes: Vec<Vec<u8>> = manifests
        .iter()
        .filter_map(|h| hex::decode(h).ok().filter(|b| b.len() == 32))
        .collect();
    if hashes.is_empty() {
        return Ok(0);
    }
    let n = sqlx::query(
        "DELETE FROM checkpoint_replicas cr USING checkpoints c
         WHERE cr.checkpoint_id = c.id AND cr.device_id = $1 AND c.manifest_hash = ANY($2)",
    )
    .bind(device)
    .bind(&hashes)
    .execute(&mut **tx)
    .await?
    .rows_affected();
    let o =
        sqlx::query("DELETE FROM object_replicas WHERE device_id = $1 AND manifest_hash = ANY($2)")
            .bind(device)
            .bind(&hashes)
            .execute(&mut **tx)
            .await?
            .rows_affected();
    Ok(n + o)
}

pub(crate) async fn sweep(s: &AppState) -> Result<(), AppError> {
    let stuck: Vec<uuid::Uuid> = sqlx::query(
        "SELECT id FROM migrations
         WHERE (state IN ('CHECKPOINTING','TRANSFERRING','VERIFYING','RESTORING','DEST_READY')
                AND updated_at < now() - make_interval(secs => $1))
            OR (state = 'DEST_PREPARING' AND updated_at < now() - make_interval(secs => $2))",
    )
    .bind(MIGRATION_TIMEOUT_S as f64)
    .bind(PREWARM_TIMEOUT_S as f64)
    .fetch_all(&s.pool)
    .await?
    .into_iter()
    .map(|r| r.get(0))
    .collect();
    for id in stuck {
        let mut tx = s.pool.begin().await?;
        let woke = fail_and_roll_back(&mut tx, id, "migration timed out").await?;
        tx.commit().await?;
        for d in woke {
            s.notifier.wake(d);
        }
    }
    Ok(())
}

pub(crate) async fn migration_view(
    s: &AppState,
    id: uuid::Uuid,
) -> Result<MigrationView, AppError> {
    let r = sqlx::query(
        "SELECT m.job_id, j.name, m.source_device, ds.name, m.dest_device, dd.name, m.from_epoch, m.to_epoch,
                m.state, m.reason, m.error, m.metrics, m.created_at, m.finished_at, m.requested_by IS NULL
         FROM migrations m JOIN jobs j ON j.id = m.job_id
         JOIN devices ds ON ds.id = m.source_device JOIN devices dd ON dd.id = m.dest_device WHERE m.id = $1",
    )
    .bind(id)
    .fetch_one(&s.pool)
    .await?;
    let events = sqlx::query("SELECT at, from_state, to_state, detail FROM migration_events WHERE migration_id = $1 ORDER BY seq")
        .bind(id)
        .fetch_all(&s.pool)
        .await?
        .into_iter()
        .map(|e| MigrationEventView { at: e.get(0), from_state: e.get(1), to_state: e.get(2), detail: e.get(3) })
        .collect();
    Ok(MigrationView {
        id,
        job_id: JobId(r.get(0)),
        job_name: r.get(1),
        source_device: DeviceId(r.get(2)),
        source_name: r.get(3),
        dest_device: DeviceId(r.get(4)),
        dest_name: r.get(5),
        from_epoch: Epoch(r.get::<i64, _>(6) as u64),
        to_epoch: r.get::<Option<i64>, _>(7).map(|e| Epoch(e as u64)),
        state: r.get(8),
        reason: r.get(9),
        error: r.get(10),
        metrics: r.get(11),
        created_at: r.get(12),
        finished_at: r.get(13),
        events,
        automatic: r.get(14),
    })
}

pub async fn room_migrations(
    State(s): State<Arc<AppState>>,
    user: UserAuth,
    Path(room): Path<uuid::Uuid>,
) -> ApiResult<Vec<MigrationView>> {
    let member = sqlx::query("SELECT 1 FROM room_members WHERE room_id = $1 AND account_id = $2")
        .bind(room)
        .bind(user.account_id.0)
        .fetch_optional(&s.pool)
        .await?
        .is_some();
    if !member {
        return Err(AppError::not_found("room not found"));
    }
    let ids: Vec<uuid::Uuid> = sqlx::query(
        "SELECT m.id FROM migrations m JOIN jobs j ON j.id = m.job_id WHERE j.room_id = $1 ORDER BY m.created_at DESC LIMIT 30",
    )
    .bind(room)
    .fetch_all(&s.pool)
    .await?
    .into_iter()
    .map(|r| r.get(0))
    .collect();
    let mut out = Vec::new();
    for id in ids {
        out.push(migration_view(&s, id).await?);
    }
    Ok(Json(out))
}

/// The rebalancer's decision log for a room: why work moved, and why it did not.
pub async fn room_rebalance(
    State(s): State<Arc<AppState>>,
    user: UserAuth,
    Path(room): Path<uuid::Uuid>,
) -> ApiResult<Vec<RebalanceDecisionView>> {
    let member = sqlx::query("SELECT 1 FROM room_members WHERE room_id = $1 AND account_id = $2")
        .bind(room)
        .bind(user.account_id.0)
        .fetch_optional(&s.pool)
        .await?
        .is_some();
    if !member {
        return Err(AppError::not_found("room not found"));
    }
    let rows = sqlx::query(
        "SELECT r.id, r.at, r.job_id, j.name, r.source_device, d.name, r.trigger, r.outcome, r.reason,
                r.dest_device, r.migration_id, r.detail
         FROM rebalance_decisions r JOIN jobs j ON j.id = r.job_id JOIN devices d ON d.id = r.source_device
         WHERE r.room_id = $1 ORDER BY r.id DESC LIMIT 50",
    )
    .bind(room)
    .fetch_all(&s.pool)
    .await?;
    Ok(Json(
        rows.into_iter()
            .map(|r| RebalanceDecisionView {
                id: r.get(0),
                at: r.get(1),
                job_id: JobId(r.get(2)),
                job_name: r.get(3),
                source_device: DeviceId(r.get(4)),
                source_name: r.get(5),
                trigger: r.get(6),
                outcome: r.get(7),
                reason: r.get(8),
                dest_device: r.get::<Option<uuid::Uuid>, _>(9).map(DeviceId),
                migration_id: r.get(10),
                detail: r.get(11),
            })
            .collect(),
    ))
}
