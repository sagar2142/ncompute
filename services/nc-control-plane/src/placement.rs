//! Placement and lease reaping (`docs/architecture/08-migration-and-recovery.md` §1).
//!
//! - **Grant**: `UPDATE jobs SET current_epoch = e+1, lease_holder = d … WHERE current_epoch = e`
//!   — a compare-and-set, so two placements can never both win.
//! - **Reap**: a lease that expired more than `lease_grace` ago marks the job LOST. The
//!   worker's own deadline (`L − margin`) passed earlier, so it has already stopped.
//! - Every placement attempt that changes the outcome is recorded in `scheduler_decisions`.

use crate::AppState;
use crate::audit::{self, Event};
use crate::environments::Next;
use chrono::{Duration, Utc};
use nc_core::health::{Confidence, HealthState};
use nc_core::job::JobSpec;
use nc_core::policy::SharingPolicy;
use nc_core::resources::CapacityView;
use nc_core::{DeviceId, JobId};
use nc_scheduler::{Candidate, JobRequest, place};
use sqlx::Row;
use std::collections::HashMap;
use std::sync::Arc;

pub async fn background(s: Arc<AppState>) {
    let mut last_retention: Option<std::time::Instant> = None;
    let mut last_early_stop: Option<std::time::Instant> = None;
    let mut tick = tokio::time::interval(s.config.tick);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tick.tick().await;
        if let Err(e) = reap(&s).await {
            tracing::error!(error = %e, "lease reaper failed");
        }
        if let Err(e) = crate::routes::migration::sweep(&s).await {
            tracing::error!(error = ?e.body, "migration sweep failed");
        }
        if let Err(e) = crate::groups::sweep(&s).await {
            tracing::error!(error = %e, "group sweep failed");
        }
        if let Err(e) = crate::pipelines::sweep(&s).await {
            tracing::error!(error = %e, "pipeline sweep failed");
        }
        if let Err(e) = crate::teams::sweep(&s).await {
            tracing::error!(error = %e, "helper sweep failed");
        }
        // Comparing trials reads their metrics: a few times a minute is enough.
        if last_early_stop.is_none_or(|t| t.elapsed() >= EARLY_STOP_EVERY.min(s.config.tick * 5)) {
            last_early_stop = Some(std::time::Instant::now());
            if let Err(e) = crate::experiments::stop_weak_trials(&s).await {
                tracing::error!(error = %e, "early stopping failed");
            }
            if let Err(e) = crate::services::sweep(&s).await {
                tracing::error!(error = %e, "service stop sweep failed");
            }
        }
        if last_retention.is_none_or(|t| t.elapsed() >= s.config.retention.sweep_every) {
            last_retention = Some(std::time::Instant::now());
            if let Err(e) = crate::routes::migration::retention_sweep(&s).await {
                tracing::error!(error = ?e.body, "retention sweep failed");
            }
            if let Err(e) = crate::models::keep_second_copies(&s).await {
                tracing::error!(error = ?e.body, "copying taught models failed");
            }
        }
        placement_pass(&s).await;
    }
}

/// One pass over the waiting jobs: place them in fair order (ADR-0028: priority, then the
/// member using the least, then age), then make room for those that waited long enough.
/// The background loop runs one per tick; tests run them one at a time.
///
/// The order holds within a pass, as computers looked when each job was tried: a computer
/// that frees up during a pass can go to a job tried after one it would have suited. Making
/// room corrects that for jobs that save checkpoints.
pub async fn placement_pass(s: &AppState) {
    let mut queue = match crate::fairshare::queue(s).await {
        Ok(q) => q,
        Err(e) => {
            tracing::error!(error = %e, "pending query failed");
            return;
        }
    };
    let mut tried = 0;
    while tried < PLACEMENTS_PER_TICK
        && let Some(job) = queue.pop()
    {
        tried += 1;
        match try_place(s, job.id).await {
            Ok(Some(_)) => queue.placed(&job),
            Ok(None) => {}
            Err(e) => tracing::error!(job = %job.id, error = %e, "placement failed"),
        }
    }
    if let Err(e) = crate::fairshare::make_room(s).await {
        tracing::error!(error = %e, "making room for waiting jobs failed");
    }
}

/// How often running sweeps' trials are compared for early stopping (at most).
const EARLY_STOP_EVERY: std::time::Duration = std::time::Duration::from_secs(5);

/// Waiting jobs tried per tick, in fair order.
const PLACEMENTS_PER_TICK: usize = 32;

/// Expire leases past `lease_expires_at + grace`.
pub async fn reap(s: &AppState) -> sqlx::Result<()> {
    let grace = s.config.lease_grace;
    let mut wake = Vec::new();
    let mut tx = s.pool.begin().await?;
    let rows = sqlx::query(
        "UPDATE jobs SET state = 'LOST', lease_holder = NULL, lease_expires_at = NULL, updated_at = now(),
                waiting_reason = 'lease expired: worker unreachable; re-placing (resumes from the latest checkpoint if any)'
         WHERE state IN ('SCHEDULED','RUNNING','CHECKPOINTING','MIGRATING') AND lease_expires_at < $1
         RETURNING id, current_epoch, attempts, max_retries",
    )
    .bind(Utc::now() - grace)
    .fetch_all(&mut *tx)
    .await?;
    for r in rows {
        let (id, epoch, attempts, max_retries): (uuid::Uuid, i64, i32, i32) =
            (r.get(0), r.get(1), r.get(2), r.get(3));
        let lost = sqlx::query(
            "UPDATE job_executions SET state = 'LOST', ended_at = now(), reason = 'lease expired'
             WHERE job_id = $1 AND epoch = $2 AND state IN ('GRANTED','RUNNING') RETURNING device_id",
        )
        .bind(id)
        .bind(epoch)
        .fetch_optional(&mut *tx)
        .await?
        .map(|r| r.get::<uuid::Uuid, _>(0));
        // A migration in flight cannot complete without its source lease.
        let woke = crate::routes::migration::abandon_for_job(&mut tx, id, "source lease expired")
            .await
            .map_err(|e| sqlx::Error::Protocol(format!("{:?}", e.body)))?;
        wake.extend(woke);
        // Bound infinite rescheduling of jobs that keep losing their workers.
        if attempts > max_retries + 3 {
            sqlx::query("UPDATE jobs SET state = 'FAILED', finished_at = now(), error = 'too many lost executions' WHERE id = $1")
                .bind(id)
                .execute(&mut *tx)
                .await?;
        }
        audit::append_tx(
            &mut tx,
            Event {
                actor_account: None,
                actor_device: lost.map(DeviceId),
                action: "job.lease_expired",
                target: Some(format!("job:{id}")),
                detail: serde_json::json!({ "epoch": epoch }),
            },
        )
        .await?;
        tracing::warn!(job = %id, epoch, "lease expired; job LOST");
    }
    tx.commit().await?;
    for d in wake {
        s.notifier.wake(d);
    }
    Ok(())
}

#[derive(Default, Clone, Copy)]
struct Granted {
    cpu: u64,
    mem: u64,
    storage: u64,
    jobs: u32,
}

/// Serializes everything that hands out device capacity (lease grants, migration
/// destinations) until the transaction ends. Without it, two placements running at once (the
/// submit request and the background loop) each count only the other's *committed* grants
/// and can give one device more work than it shares; the device then refuses the extra job.
/// Take it after locking the job's row and before any audit append (lock order: job row →
/// capacity → audit).
const CAPACITY_LOCK_KEY: i64 = 0x006e_6363_6170_6163; // "nccapac" in ASCII

pub(crate) async fn lock_capacity(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
) -> sqlx::Result<()> {
    sqlx::query("SELECT pg_advisory_xact_lock($1)")
        .bind(CAPACITY_LOCK_KEY)
        .execute(&mut **tx)
        .await
        .map(|_| ())
}

/// Try to place one PENDING/LOST job. Grants a lease when a device is eligible. If the job
/// lists packages nobody has installed, the job that installs them is placed instead.
pub async fn try_place(s: &AppState, job: JobId) -> anyhow::Result<Option<DeviceId>> {
    match attempt(s, job).await? {
        Attempt::Granted(device) => Ok(Some(device)),
        Attempt::Waiting => Ok(None),
        Attempt::Installing(install) => {
            attempt(s, install).await?;
            Ok(None)
        }
    }
}

enum Attempt {
    Granted(DeviceId),
    Waiting,
    /// The job waits for this one, created now, which installs its packages.
    Installing(JobId),
}

async fn attempt(s: &AppState, job: JobId) -> anyhow::Result<Attempt> {
    let mut tx = s.pool.begin().await?;
    let Some(row) = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT room_id, spec, current_epoch, excluded_devices, submitter_device, waiting_reason
         FROM jobs j WHERE id = $1 AND state IN ('PENDING','LOST') AND NOT {}
         FOR UPDATE SKIP LOCKED",
        crate::fairshare::HELD
    )))
    .bind(job.0)
    .fetch_optional(&mut *tx)
    .await?
    else {
        return Ok(Attempt::Waiting);
    };
    let room: uuid::Uuid = row.get(0);
    let spec: JobSpec = serde_json::from_value(row.get(1))?;
    let epoch: i64 = row.get(2);
    let excluded: Vec<DeviceId> = row
        .get::<Vec<uuid::Uuid>, _>(3)
        .into_iter()
        .map(DeviceId)
        .collect();
    let submitter: Option<DeviceId> = row.get::<Option<uuid::Uuid>, _>(4).map(DeviceId);
    let prev_reason: Option<String> = row.get(5);

    // Pipelines: the jobs it runs after must have succeeded (a failed one fails it, in
    // `pipelines::sweep`).
    if let Some(why) = crate::pipelines::waiting(s, &spec)
        .await
        .map_err(|e| anyhow::anyhow!("{:?}", e.body))?
    {
        if prev_reason.as_deref() != Some(why.as_str()) {
            sqlx::query("UPDATE jobs SET waiting_reason = $2, updated_at = now() WHERE id = $1")
                .bind(job.0)
                .bind(&why)
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
        return Ok(Attempt::Waiting);
    }
    // Object inputs (Phase 12) must exist before the job can run anywhere.
    let objects = match crate::objects::resolve(s, room, &spec)
        .await
        .map_err(|e| anyhow::anyhow!("{:?}", e.body))?
    {
        Ok(v) => v,
        Err(why) => {
            if prev_reason.as_deref() != Some(why.as_str()) {
                sqlx::query(
                    "UPDATE jobs SET waiting_reason = $2, updated_at = now() WHERE id = $1",
                )
                .bind(job.0)
                .bind(&why)
                .execute(&mut *tx)
                .await?;
            }
            tx.commit().await?;
            return Ok(Attempt::Waiting);
        }
    };
    // The job's packages (ADR-0029): it runs only where they are installed.
    let mut objects = objects;
    let packages = crate::environments::installed(s, room, &spec)
        .await
        .map_err(|e| anyhow::anyhow!("{:?}", e.body))?;
    if let Some(env) = packages.as_ref().and_then(|p| p.copy()) {
        objects.push(env.clone());
        crate::environments::used(s, room, &spec)
            .await
            .map_err(|e| anyhow::anyhow!("{:?}", e.body))?;
    }
    // A job resuming from a checkpoint needs that checkpoint on the chosen device; otherwise
    // its object inputs decide where the data already is.
    let data = match checkpoint_data(&mut tx, job.0).await? {
        Some(d) => Some(d),
        None => crate::objects::data_source(&objects),
    };
    lock_capacity(&mut tx).await?;
    let mut candidates = load_candidates(&mut tx, s, room, &spec, data.as_ref()).await?;
    // A helper starts once its training runs, on a computer that does not work on it yet.
    if let Some(helped) = spec.team.and_then(|t| t.helps) {
        match crate::teams::busy(&mut tx, job, helped)
            .await
            .map_err(|e| anyhow::anyhow!("{:?}", e.body))?
        {
            Ok(busy) => {
                for c in &mut candidates {
                    if busy.contains(&c.device_id) {
                        c.declined = Some("works on this training already".into());
                    } else if !c.teams {
                        c.declined =
                            Some("needs a newer version of the app to help a training".into());
                    }
                }
            }
            Err(why) => {
                if prev_reason.as_deref() != Some(why.as_str()) {
                    sqlx::query(
                        "UPDATE jobs SET waiting_reason = $2, updated_at = now() WHERE id = $1",
                    )
                    .bind(job.0)
                    .bind(&why)
                    .execute(&mut *tx)
                    .await?;
                }
                tx.commit().await?;
                return Ok(Attempt::Waiting);
            }
        }
    }
    if let Some(p) = &packages {
        p.mark(&mut candidates);
    }
    // Devices that turned this job down a moment ago for a passing reason wait out their
    // back-off; then they are asked again (their heartbeats meanwhile show the real state).
    for r in sqlx::query(
        "SELECT device_id, reason, ceil(extract(epoch FROM until - now()))::bigint
         FROM job_declines WHERE job_id = $1 AND until > now()",
    )
    .bind(job.0)
    .fetch_all(&mut *tx)
    .await?
    {
        let (device, reason, left): (uuid::Uuid, String, i64) = (r.get(0), r.get(1), r.get(2));
        if let Some(c) = candidates.iter_mut().find(|c| c.device_id.0 == device) {
            c.declined = Some(format!(
                "turned this job down a moment ago ({reason}); asking again in {} s",
                left.max(1)
            ));
        }
    }
    let t0 = std::time::Instant::now();
    let request = JobRequest {
        spec: &spec,
        excluded: &excluded,
        submitter_device: submitter,
        input_bytes: data.as_ref().map_or(0, |d| d.bytes),
    };
    let decision = place(&request, &candidates);
    let latency_us = t0.elapsed().as_micros() as i64;

    let Some(chosen) = decision.chosen else {
        let mut install = None;
        let why = match packages.as_ref().map(|p| p.next(&request, &candidates)) {
            None | Some(Next::Wait) => None,
            Some(Next::WaitForPackages(why)) => Some(why),
            Some(Next::Install(arch)) => {
                let owner: uuid::Uuid =
                    sqlx::query_scalar("SELECT submitter_id FROM jobs WHERE id = $1")
                        .bind(job.0)
                        .fetch_one(&mut *tx)
                        .await?;
                install = crate::environments::install(
                    &mut tx,
                    room,
                    nc_core::AccountId(owner),
                    submitter,
                    &spec,
                    &arch,
                )
                .await
                .map_err(|e| anyhow::anyhow!("{:?}", e.body))?;
                let p = spec.packages.as_ref().expect("it lists packages");
                Some(format!(
                    "Installing its {} packages ({})",
                    p.kind.label(),
                    p.summary()
                ))
            }
            // A failed install fails the job.
            Some(Next::Fail(why)) => {
                sqlx::query(
                    "UPDATE jobs SET state = 'FAILED', error = $2, waiting_reason = NULL,
                            finished_at = now(), updated_at = now() WHERE id = $1",
                )
                .bind(job.0)
                .bind(&why)
                .execute(&mut *tx)
                .await?;
                audit::append_tx(
                    &mut tx,
                    Event {
                        actor_account: None,
                        actor_device: None,
                        action: "job.failed",
                        target: Some(format!("job:{job}")),
                        detail: serde_json::json!({ "reason": why }),
                    },
                )
                .await?;
                tx.commit().await?;
                tracing::info!(%job, "failed: {why}");
                return Ok(Attempt::Waiting);
            }
        };
        if let Some(why) = why {
            if prev_reason.as_deref() != Some(why.as_str()) {
                sqlx::query(
                    "UPDATE jobs SET waiting_reason = $2, updated_at = now() WHERE id = $1",
                )
                .bind(job.0)
                .bind(&why)
                .execute(&mut *tx)
                .await?;
            }
            tx.commit().await?;
            return Ok(install.map_or(Attempt::Waiting, Attempt::Installing));
        }
        // While running jobs make room for this one, its reason says so (fairshare.rs).
        let making_room: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM jobs WHERE preempted_for = $1 AND preempt_requested_at IS NOT NULL)",
        )
        .bind(job.0)
        .fetch_one(&mut *tx)
        .await?;
        // Record the decision only when the reason changes (avoid log spam while waiting).
        if !making_room && prev_reason.as_deref() != Some(decision.summary.as_str()) {
            sqlx::query("INSERT INTO scheduler_decisions(job_id, chosen_device, decision, latency_us) VALUES($1, NULL, $2, $3)")
                .bind(job.0)
                .bind(serde_json::to_value(&decision)?)
                .bind(latency_us)
                .execute(&mut *tx)
                .await?;
            sqlx::query("UPDATE jobs SET waiting_reason = $2, updated_at = now() WHERE id = $1")
                .bind(job.0)
                .bind(&decision.summary)
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
        return Ok(Attempt::Waiting);
    };

    let new_epoch = epoch + 1;
    let granted = sqlx::query(
        "UPDATE jobs SET state = 'SCHEDULED', current_epoch = $2, lease_holder = $3,
                lease_expires_at = now() + $4::interval, attempts = attempts + 1,
                waiting_reason = NULL, progress = NULL, paused_for = NULL, paused_until = NULL,
                updated_at = now()
         WHERE id = $1 AND current_epoch = $5",
    )
    .bind(job.0)
    .bind(new_epoch)
    .bind(chosen.0)
    .bind(format!("{} seconds", s.config.lease_ttl.num_seconds()))
    .bind(epoch)
    .execute(&mut *tx)
    .await?
    .rows_affected();
    if granted != 1 {
        tx.rollback().await?;
        return Ok(Attempt::Waiting); // lost the compare-and-set; someone else changed the epoch
    }
    sqlx::query("INSERT INTO job_executions(job_id, epoch, device_id, state, gpu_index) VALUES($1,$2,$3,'GRANTED',$4)")
        .bind(job.0)
        .bind(new_epoch)
        .bind(chosen.0)
        .bind(decision.gpu_index.map(|g| g as i32))
        .execute(&mut *tx)
        .await?;
    sqlx::query("INSERT INTO scheduler_decisions(job_id, chosen_device, decision, latency_us) VALUES($1,$2,$3,$4)")
        .bind(job.0)
        .bind(chosen.0)
        .bind(serde_json::to_value(&decision)?)
        .bind(latency_us)
        .execute(&mut *tx)
        .await?;
    audit::append_tx(
        &mut tx,
        Event {
            actor_account: None,
            actor_device: Some(chosen),
            action: "job.lease_granted",
            target: Some(format!("job:{job}")),
            detail: serde_json::json!({ "epoch": new_epoch, "summary": decision.summary }),
        },
    )
    .await?;
    tx.commit().await?;
    tracing::info!(%job, device = %chosen, epoch = new_epoch, "lease granted: {}", decision.summary);
    s.notifier.wake(chosen);
    Ok(Attempt::Granted(chosen))
}

/// Where a job's data lives and how large it is (the transfer term of ECT).
#[derive(Debug, Clone)]
pub(crate) struct DataSource {
    pub holders: Vec<DeviceId>,
    pub bytes: u64,
}

/// The newest checkpoint of a job and the devices holding a replica, if any.
pub(crate) async fn checkpoint_data(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    job: uuid::Uuid,
) -> anyhow::Result<Option<DataSource>> {
    let r = sqlx::query(
        "SELECT c.size_bytes, COALESCE(array_agg(cr.device_id) FILTER (WHERE cr.device_id IS NOT NULL), '{}')
         FROM checkpoints c LEFT JOIN checkpoint_replicas cr ON cr.checkpoint_id = c.id
         WHERE c.job_id = $1 GROUP BY c.id, c.created_at ORDER BY c.created_at DESC LIMIT 1",
    )
    .bind(job)
    .fetch_optional(&mut **tx)
    .await?;
    Ok(r.map(|r| DataSource {
        bytes: r.get::<i64, _>(0).max(0) as u64,
        holders: r
            .get::<Vec<uuid::Uuid>, _>(1)
            .into_iter()
            .map(DeviceId)
            .collect(),
    }))
}

/// Best measured link from any of `holders` to the device whose heartbeat is `summary`.
fn best_link(
    summary: &nc_api::control::TelemetrySummary,
    holders: &[DeviceId],
) -> Option<nc_core::net::LinkEstimate> {
    summary
        .links
        .iter()
        .filter(|l| holders.contains(&l.peer))
        .map(|l| l.link)
        .max_by(|a, b| {
            a.throughput_mbps
                .unwrap_or(0.0)
                .total_cmp(&b.throughput_mbps.unwrap_or(0.0))
                .then(b.rtt_ms.total_cmp(&a.rtt_ms))
        })
}

/// Measured speed of each device for a workload class, once trusted
/// (`nc_migration::policy::MIN_SPEED_SAMPLES` samples).
pub(crate) async fn measured_speeds(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    devices: &[uuid::Uuid],
    class: &str,
) -> sqlx::Result<HashMap<uuid::Uuid, f64>> {
    Ok(sqlx::query(
        "SELECT device_id, speed FROM device_speeds WHERE device_id = ANY($1) AND class = $2 AND samples >= $3",
    )
    .bind(devices)
    .bind(class)
    .bind(nc_migration::policy::MIN_SPEED_SAMPLES as i32)
    .fetch_all(&mut **tx)
    .await?
    .into_iter()
    .map(|r| (r.get(0), r.get(1)))
    .collect())
}

pub(crate) async fn load_candidates(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    s: &AppState,
    room: uuid::Uuid,
    spec: &JobSpec,
    data: Option<&DataSource>,
) -> anyhow::Result<Vec<Candidate>> {
    let large_dataset = if let Some(snapshot) = spec.project.as_ref().and_then(|p| p.snapshot) {
        sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS(SELECT 1 FROM datasets d, jsonb_array_elements(d.files) f
             WHERE d.id=$1 AND d.room_id=$2 AND d.published GROUP BY d.id
             HAVING sum((f->>'bytes')::bigint) > $3)",
        )
        .bind(snapshot.0)
        .bind(room)
        .bind(nc_api::workspace::LEGACY_DATASET_BYTES as i64)
        .fetch_one(&mut **tx)
        .await?
    } else {
        false
    };
    let rows = sqlx::query(
        "SELECT d.id, d.name, d.last_seen_at, sn.health, sn.health_confidence, sn.capacity, sn.summary, sp.policy, d.arch
         FROM room_devices rd
         JOIN devices d ON d.id = rd.device_id
         LEFT JOIN device_snapshots sn ON sn.device_id = d.id
         LEFT JOIN sharing_policies sp ON sp.device_id = d.id
         WHERE rd.room_id = $1 AND d.revoked_at IS NULL",
    )
    .bind(room)
    .fetch_all(&mut **tx)
    .await?;
    let ids: Vec<uuid::Uuid> = rows.iter().map(|r| r.get(0)).collect();
    let speeds = measured_speeds(tx, &ids, &spec.estimate.class).await?;

    // Resources already granted (control-plane truth), per device and per GPU.
    let mut granted: HashMap<uuid::Uuid, Granted> = HashMap::new();
    let mut gpu_granted: HashMap<(uuid::Uuid, u32), (u64, u64)> = HashMap::new();
    for g in sqlx::query(
        "SELECT j.lease_holder, j.spec, e.gpu_index FROM jobs j
         JOIN job_executions e ON e.job_id = j.id AND e.epoch = j.current_epoch
         WHERE j.lease_holder = ANY($1) AND j.state IN ('SCHEDULED','RUNNING','CHECKPOINTING','MIGRATING')
         UNION ALL
         SELECT m.dest_device, j.spec, m.dest_gpu_index FROM migrations m JOIN jobs j ON j.id = m.job_id
         WHERE m.dest_device = ANY($1)
           AND m.state IN ('DEST_RESERVED','DEST_PREPARING','CHECKPOINTING','TRANSFERRING','VERIFYING','RESTORING','DEST_READY')",
    )
    .bind(&ids)
    .fetch_all(&mut **tx)
    .await?
    {
        let holder: uuid::Uuid = g.get(0);
        let Ok(js) = serde_json::from_value::<JobSpec>(g.get(1)) else { continue };
        let e = granted.entry(holder).or_default();
        e.cpu += js.resources.cpu_millicores;
        e.mem += js.resources.memory_bytes;
        e.storage += js.resources.storage_bytes;
        e.jobs += 1;
        if let (Some(idx), Some(req)) = (g.get::<Option<i32>, _>(2), js.resources.gpu.as_ref()) {
            let slot = gpu_granted.entry((holder, idx as u32)).or_default();
            slot.0 += 1;
            slot.1 += req.vram_bytes;
        }
    }

    // Reliability from recent outcomes: lost executions count against the device.
    let mut reliability: HashMap<uuid::Uuid, f32> = HashMap::new();
    for r in sqlx::query(
        "SELECT device_id, count(*) FILTER (WHERE state = 'LOST'), count(*)
         FROM (SELECT device_id, state, row_number() OVER (PARTITION BY device_id ORDER BY granted_at DESC) rn
               FROM job_executions WHERE device_id = ANY($1) AND state IN ('SUCCEEDED','FAILED','LOST')) x
         WHERE rn <= 20 GROUP BY device_id",
    )
    .bind(&ids)
    .fetch_all(&mut **tx)
    .await?
    {
        let (lost, total): (i64, i64) = (r.get(1), r.get(2));
        if total >= 4 {
            reliability.insert(r.get(0), 1.0 - lost as f32 / total as f32);
        }
    }

    // Devices that recently lost a lease and have not heartbeated since are suspected
    // failed: do not hand them work again until they prove they are back.
    let mut lost_at: HashMap<uuid::Uuid, chrono::DateTime<Utc>> = HashMap::new();
    for r in sqlx::query(
        "SELECT device_id, max(ended_at) FROM job_executions
         WHERE device_id = ANY($1) AND state = 'LOST' AND ended_at > now() - interval '10 minutes'
         GROUP BY device_id",
    )
    .bind(&ids)
    .fetch_all(&mut **tx)
    .await?
    {
        if let Some(at) = r.get::<Option<chrono::DateTime<Utc>>, _>(1) {
            lost_at.insert(r.get(0), at);
        }
    }

    let now = Utc::now();
    let mut out = Vec::with_capacity(rows.len());
    for r in rows {
        let id: uuid::Uuid = r.get(0);
        let last_seen: Option<chrono::DateTime<Utc>> = r.get(2);
        let health: HealthState = r
            .get::<Option<String>, _>(3)
            .and_then(|h| serde_json::from_value(serde_json::Value::String(h)).ok())
            .unwrap_or(HealthState::Unavailable);
        let confidence: Confidence = r
            .get::<Option<String>, _>(4)
            .and_then(|c| serde_json::from_value(serde_json::Value::String(c)).ok())
            .unwrap_or(Confidence::None);
        let mut capacity: CapacityView = r
            .get::<Option<serde_json::Value>, _>(5)
            .and_then(|v| serde_json::from_value(v).ok())
            .unwrap_or_default();
        let summary: nc_api::control::TelemetrySummary = r
            .get::<Option<serde_json::Value>, _>(6)
            .and_then(|v| serde_json::from_value(v).ok())
            .unwrap_or_default();
        let policy: SharingPolicy = r
            .get::<Option<serde_json::Value>, _>(7)
            .and_then(|v| serde_json::from_value(v).ok())
            .unwrap_or_default();
        let g = granted.get(&id).copied().unwrap_or_default();
        capacity.cpu_millicores.reserved = g.cpu;
        capacity.memory_bytes.reserved = g.mem;
        capacity.storage_bytes.reserved = g.storage;
        for gpu in &mut capacity.gpus {
            let (slots, vram) = gpu_granted
                .get(&(id, gpu.index))
                .copied()
                .unwrap_or_default();
            gpu.slot.reserved = slots;
            gpu.vram_bytes.reserved = vram;
        }
        out.push(Candidate {
            device_id: DeviceId(id),
            name: r.get(1),
            arch: r.get(8),
            online: last_seen.is_some_and(|t| now - t < s.config.online_window),
            health,
            confidence,
            policy,
            capacity,
            sandbox_available: summary.sandbox_available,
            job_workspaces: summary.job_workspaces && (!large_dataset || summary.dataset_streaming),
            teams: summary.teams,
            image_cached: Some(summary.cached_images.iter().any(|i| i == &spec.image)),
            on_battery: summary.on_ac == Some(false),
            // Fixed text only: never echo a device's string to other members.
            owner_busy: summary
                .owner_busy
                .as_ref()
                .map(|_| nc_core::policy::OWNER_ACTIVE.to_string()),
            link: data.and_then(|d| best_link(&summary, &d.holders)),
            holds_inputs: data.is_some_and(|d| d.holders.contains(&DeviceId(id))),
            relative_speed: speeds.get(&id).copied(),
            reliability: reliability.get(&id).copied().unwrap_or(1.0),
            suspect: lost_at
                .get(&id)
                .filter(|at| last_seen.is_none_or(|seen| seen <= **at))
                .map(|_| "suspected failed: lost a lease and not heard from since".to_string()),
            packages_missing: None,
            declined: None,
            admission: summary.admission.clone(),
            active_jobs: g.jobs,
            local_time: (now + Duration::minutes(i64::from(summary.utc_offset_minutes)))
                .naive_utc(),
            headroom: headroom_of(&summary),
        });
    }
    Ok(out)
}

/// Thermal headroom per subsystem from a heartbeat's health digest.
pub(crate) fn headroom_of(summary: &nc_api::control::TelemetrySummary) -> nc_scheduler::Headroom {
    let mut h = nc_scheduler::Headroom::default();
    for d in &summary.subsystems {
        let Some(room) = d.headroom_c() else { continue };
        if d.subsystem == "cpu" {
            h.cpu_c = Some(room);
        } else if let Some(i) = d.subsystem.strip_prefix("gpu").and_then(|i| i.parse().ok()) {
            h.gpus_c.push((i, room));
        }
    }
    h
}
