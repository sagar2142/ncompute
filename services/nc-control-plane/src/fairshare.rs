//! Fair sharing (ADR-0028): which waiting job is placed first, and making room for one.
//!
//! - **Order.** Each tick the placement loop takes waiting jobs highest [`Priority`] first;
//!   within a priority, the jobs of the member who has the least of the group's computers in
//!   use go first (cores granted, a GPU counting as [`GPU_WEIGHT`] millicores), then the
//!   oldest. A member's use grows with each job placed in the same tick, so one member's
//!   hundred waiting jobs take turns with another member's one.
//! - **Making room.** A normal or high job that has waited longer than `preempt_after` and
//!   fits on no computer may pause running jobs of a lower priority that save checkpoints
//!   (and have run at least `min_run`), on the one computer where pausing the fewest of them
//!   lets it fit. Each is asked for a checkpoint and pauses after saving it (the same command a
//!   migration uses); once the checkpoint is saved it is put back in the queue and its
//!   computer stops it (fencing). It resumes from that checkpoint when placed again, without
//!   using up a retry, but not before the job it made room for has been placed (its computer
//!   may still be stopping it). If the waiting job is placed elsewhere or leaves the queue
//!   before the checkpoint, the paused job is told to carry on.

use crate::AppState;
use crate::audit::{self, Event};
use crate::error::AppError;
use crate::placement::{DataSource, checkpoint_data, load_candidates};
use crate::routes::migration::enqueue;
use chrono::{DateTime, Utc};
use nc_api::control::DeviceCommand;
use nc_core::job::{CheckpointAdapterKind, JobSpec, Priority};
use nc_core::{DeviceId, Epoch, JobId};
use nc_scheduler::{Candidate, JobRequest, place};
use sqlx::{Postgres, Row, Transaction};
use std::cmp::Reverse;
use std::collections::HashMap;
use uuid::Uuid;

/// A GPU counts as this many CPU millicores of a member's use.
pub const GPU_WEIGHT: u64 = 8000;
/// Waiting jobs considered per tick (placement still tries at most `PLACEMENTS_PER_TICK`).
const WAITING_LIMIT: i64 = 500;
/// A paused job stays out of the queue until the job it made room for is placed, at most this
/// long: its computer may still be stopping it, and it must not take the room back meanwhile.
pub const HOLD_SECONDS: i64 = 120;
/// SQL condition (on `jobs j`): the job is held back for the job it made room for.
pub const HELD: &str = "(j.paused_until > now() AND EXISTS (SELECT 1 FROM jobs w WHERE w.id = j.paused_for AND w.state IN ('PENDING','LOST')))";
/// The reason a paused job shows while it waits again.
pub const PAUSED_REASON: &str =
    "Paused to make room for a higher-priority job; it resumes from its latest checkpoint";

#[derive(Debug, Clone)]
pub struct FairShareConfig {
    /// Pause lower-priority checkpointing jobs for waiting ones (`--no-preemption` turns it off).
    pub preemption: bool,
    /// A job waits at least this long before it may pause others.
    pub preempt_after: chrono::Duration,
    /// A job runs at least this long before it may be paused (no back-and-forth).
    pub min_run: chrono::Duration,
    /// A requested checkpoint that has not arrived by then: the job is put back in the queue
    /// anyway if it has an earlier checkpoint, else it carries on.
    pub checkpoint_timeout: chrono::Duration,
}

impl Default for FairShareConfig {
    fn default() -> Self {
        Self {
            preemption: true,
            preempt_after: chrono::Duration::seconds(20),
            min_run: chrono::Duration::seconds(60),
            checkpoint_timeout: chrono::Duration::seconds(60),
        }
    }
}

/// One waiting job as fair ordering sees it.
#[derive(Debug, Clone, PartialEq)]
pub struct Waiting {
    pub id: JobId,
    pub room: Uuid,
    pub member: Uuid,
    pub priority: Priority,
    /// Its share of the group's computers once placed (millicores; a GPU is [`GPU_WEIGHT`]).
    pub weight: u64,
    pub created_at: DateTime<Utc>,
}

/// The waiting jobs in fair order, with each member's use updated as jobs are placed.
#[derive(Debug, Default)]
pub struct Queue {
    waiting: Vec<Waiting>,
    usage: HashMap<(Uuid, Uuid), u64>,
}

impl Queue {
    /// `usage`: (group, member) → weight of that member's work running in that group.
    pub fn new(waiting: Vec<Waiting>, usage: HashMap<(Uuid, Uuid), u64>) -> Self {
        Self { waiting, usage }
    }

    /// The job to try next: highest priority, then the member using the least, then oldest.
    pub fn pop(&mut self) -> Option<Waiting> {
        let usage = &self.usage;
        let key = |w: &Waiting| {
            (
                Reverse(w.priority),
                usage.get(&(w.room, w.member)).copied().unwrap_or(0),
                w.created_at,
                w.id.0,
            )
        };
        let best = (0..self.waiting.len()).min_by_key(|&i| key(&self.waiting[i]))?;
        Some(self.waiting.swap_remove(best))
    }

    /// The job was placed: its member now uses more of the group's computers.
    pub fn placed(&mut self, w: &Waiting) {
        *self.usage.entry((w.room, w.member)).or_default() += w.weight;
    }
}

fn weight(cpu_millicores: i64, gpu: bool) -> u64 {
    cpu_millicores.max(0) as u64 + if gpu { GPU_WEIGHT } else { 0 }
}

/// The waiting jobs and every member's current use, for this tick's placement order.
pub async fn queue(s: &AppState) -> sqlx::Result<Queue> {
    let waiting = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT j.id, j.room_id, j.submitter_id, j.spec->>'priority',
                COALESCE((j.spec #>> '{{resources,cpu_millicores}}')::bigint, 0),
                jsonb_typeof(j.spec #> '{{resources,gpu}}') = 'object', j.created_at
         FROM jobs j WHERE j.state IN ('PENDING','LOST') AND NOT {HELD} AND NOT {UNFINISHED}
         ORDER BY j.created_at LIMIT $1",
        UNFINISHED = crate::pipelines::UNFINISHED,
    )))
    .bind(WAITING_LIMIT)
    .fetch_all(&s.pool)
    .await?
    .into_iter()
    .map(|r| Waiting {
        id: JobId(r.get(0)),
        room: r.get(1),
        member: r.get(2),
        priority: Priority::parse(r.get::<Option<String>, _>(3).as_deref()),
        weight: weight(r.get(4), r.get::<Option<bool>, _>(5).unwrap_or(false)),
        created_at: r.get(6),
    })
    .collect();
    let usage = sqlx::query(
        "SELECT room_id, submitter_id,
                sum(COALESCE((spec #>> '{resources,cpu_millicores}')::bigint, 0)
                    + CASE WHEN jsonb_typeof(spec #> '{resources,gpu}') = 'object' THEN $1 ELSE 0 END)::bigint
         FROM jobs WHERE state IN ('SCHEDULED','RUNNING','CHECKPOINTING','MIGRATING') GROUP BY 1, 2",
    )
    .bind(GPU_WEIGHT as i64)
    .fetch_all(&s.pool)
    .await?
    .into_iter()
    .map(|r| ((r.get(0), r.get(1)), r.get::<Option<i64>, _>(2).unwrap_or(0).max(0) as u64))
    .collect();
    Ok(Queue::new(waiting, usage))
}

/// A running job that could make way.
#[derive(Debug, Clone)]
pub struct Victim {
    pub id: JobId,
    pub epoch: Epoch,
    pub device: DeviceId,
    pub priority: Priority,
    pub spec: JobSpec,
    pub gpu_index: Option<u32>,
    pub started_at: DateTime<Utc>,
}

/// `c` as it would be with `v`'s resources handed back.
fn release(c: &mut Candidate, v: &Victim) {
    let r = &v.spec.resources;
    let cap = &mut c.capacity;
    cap.cpu_millicores.reserved = cap.cpu_millicores.reserved.saturating_sub(r.cpu_millicores);
    cap.memory_bytes.reserved = cap.memory_bytes.reserved.saturating_sub(r.memory_bytes);
    cap.storage_bytes.reserved = cap.storage_bytes.reserved.saturating_sub(r.storage_bytes);
    if let (Some(index), Some(gpu)) = (v.gpu_index, r.gpu.as_ref())
        && let Some(g) = cap.gpus.iter_mut().find(|g| g.index == index)
    {
        g.slot.reserved = g.slot.reserved.saturating_sub(1);
        g.vram_bytes.reserved = g.vram_bytes.reserved.saturating_sub(gpu.vram_bytes);
    }
    c.active_jobs = c.active_jobs.saturating_sub(1);
}

/// The fewest running jobs to pause, all on one computer, so that `job` fits there; `None`
/// if the job fits somewhere already or pausing jobs of a lower priority would not help.
/// Of one computer's jobs, the lowest priority and the most recently started go first.
pub fn choose_victims(
    job: &JobRequest<'_>,
    candidates: &[Candidate],
    victims: &[Victim],
) -> Option<Vec<Victim>> {
    if place(job, candidates).chosen.is_some() {
        return None;
    }
    let mut best: Option<Vec<Victim>> = None;
    for c in candidates {
        let mut here: Vec<&Victim> = victims
            .iter()
            .filter(|v| v.device == c.device_id && v.priority < job.spec.priority)
            .collect();
        here.sort_by_key(|v| (v.priority, Reverse(v.started_at)));
        let mut freed = c.clone();
        for (n, v) in here.iter().enumerate() {
            if best.as_ref().is_some_and(|b| b.len() <= n) {
                break; // pausing more here than elsewhere
            }
            release(&mut freed, v);
            if place(job, std::slice::from_ref(&freed)).chosen == Some(c.device_id) {
                best = Some(here[..=n].iter().map(|v| (*v).clone()).collect());
                break;
            }
        }
    }
    best
}

/// Make room for waiting jobs that have waited long enough (see the module docs).
pub async fn make_room(s: &AppState) -> anyhow::Result<()> {
    let cfg = &s.config.fair_share;
    if !cfg.preemption {
        return Ok(());
    }
    settle(s).await?;
    let waiting = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT id, room_id, spec, excluded_devices, submitter_device FROM jobs j
         WHERE state IN ('PENDING','LOST') AND spec->>'priority' IS DISTINCT FROM 'low'
           AND created_at < now() - $1::interval
           AND NOT EXISTS (SELECT 1 FROM jobs v WHERE v.preempted_for = j.id)
           AND NOT {HELD} AND NOT {UNFINISHED}
         ORDER BY CASE WHEN spec->>'priority' = 'high' THEN 0 ELSE 1 END, created_at LIMIT 8",
        UNFINISHED = crate::pipelines::UNFINISHED,
    )))
    .bind(format!("{} seconds", cfg.preempt_after.num_seconds()))
    .fetch_all(&s.pool)
    .await?;
    let mut paused_now: Vec<JobId> = Vec::new();
    for r in waiting {
        let (id, room): (Uuid, Uuid) = (r.get(0), r.get(1));
        let Ok(spec) = serde_json::from_value::<JobSpec>(r.get(2)) else {
            continue;
        };
        let excluded: Vec<DeviceId> = r.get::<Vec<Uuid>, _>(3).into_iter().map(DeviceId).collect();
        let submitter = r.get::<Option<Uuid>, _>(4).map(DeviceId);
        let victims: Vec<Victim> = running_victims(s, room)
            .await?
            .into_iter()
            .filter(|v| v.priority < spec.priority && !paused_now.contains(&v.id))
            .collect();
        if victims.is_empty() {
            continue;
        }
        // Inputs that do not exist yet keep the job waiting wherever it could run.
        let mut objects = match crate::objects::resolve(s, room, &spec)
            .await
            .map_err(|e| anyhow::anyhow!("{:?}", e.body))?
        {
            Ok(objects) => objects,
            Err(_) => continue,
        };
        // So do packages that are not installed yet (ADR-0029).
        let packages = crate::environments::installed(s, room, &spec)
            .await
            .map_err(|e| anyhow::anyhow!("{:?}", e.body))?;
        if let Some(p) = &packages {
            match p.copy() {
                Some(env) => objects.push(env.clone()),
                None => continue,
            }
        }
        let mut tx = s.pool.begin().await?;
        let data: Option<DataSource> = match checkpoint_data(&mut tx, id).await? {
            Some(d) => Some(d),
            None => crate::objects::data_source(&objects),
        };
        let mut candidates = load_candidates(&mut tx, s, room, &spec, data.as_ref()).await?;
        if let Some(p) = &packages {
            p.mark(&mut candidates);
        }
        tx.rollback().await?;
        let request = JobRequest {
            spec: &spec,
            excluded: &excluded,
            submitter_device: submitter,
            input_bytes: data.as_ref().map_or(0, |d| d.bytes),
        };
        let Some(chosen) = choose_victims(&request, &candidates, &victims) else {
            continue;
        };
        let device = chosen[0].device;
        let name = candidates
            .iter()
            .find(|c| c.device_id == device)
            .map_or("a computer", |c| c.name.as_str());
        let mut tx = s.pool.begin().await?;
        let mut asked = 0;
        for v in &chosen {
            if ask_checkpoint(&mut tx, v, JobId(id))
                .await
                .map_err(|e| anyhow::anyhow!("{:?}", e.body))?
            {
                asked += 1;
                paused_now.push(v.id);
            }
        }
        if asked > 0 {
            sqlx::query("UPDATE jobs SET waiting_reason = $2, updated_at = now() WHERE id = $1")
                .bind(id)
                .bind(format!(
                    "Making room on {name}: pausing {asked} lower-priority job{} once {} saved a checkpoint",
                    if asked == 1 { "" } else { "s" },
                    if asked == 1 { "it has" } else { "they have" }
                ))
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
        s.notifier.wake(device);
        tracing::info!(job = %id, device = %device, paused = asked, "making room for a waiting job");
    }
    Ok(())
}

/// Running jobs of a group that may make way: they save checkpoints, have run long enough,
/// and are not moving or already making way.
async fn running_victims(s: &AppState, room: Uuid) -> sqlx::Result<Vec<Victim>> {
    let rows = sqlx::query(
        "SELECT j.id, j.current_epoch, j.lease_holder, j.spec, e.gpu_index, e.started_at
         FROM jobs j JOIN job_executions e ON e.job_id = j.id AND e.epoch = j.current_epoch
         WHERE j.room_id = $1 AND j.state = 'RUNNING' AND j.lease_holder IS NOT NULL
           AND j.preempt_requested_at IS NULL AND e.state = 'RUNNING'
           AND e.started_at < now() - $2::interval
           AND NOT EXISTS (SELECT 1 FROM migrations m WHERE m.job_id = j.id
                           AND m.state NOT IN ('COMPLETED','FAILED','ROLLED_BACK'))",
    )
    .bind(room)
    .bind(format!(
        "{} seconds",
        s.config.fair_share.min_run.num_seconds()
    ))
    .fetch_all(&s.pool)
    .await?;
    Ok(rows
        .into_iter()
        .filter_map(|r| {
            let spec: JobSpec = serde_json::from_value(r.get(3)).ok()?;
            (spec.checkpoint.adapter != CheckpointAdapterKind::None).then(|| Victim {
                id: JobId(r.get(0)),
                epoch: Epoch(r.get::<i64, _>(1) as u64),
                device: DeviceId(r.get(2)),
                priority: spec.priority,
                gpu_index: r.get::<Option<i32>, _>(4).map(|g| g as u32),
                started_at: r.get(5),
                spec,
            })
        })
        .collect())
}

/// Ask `v`'s computer for a checkpoint after which it pauses. False if `v` changed meanwhile.
async fn ask_checkpoint(
    tx: &mut Transaction<'_, Postgres>,
    v: &Victim,
    for_job: JobId,
) -> Result<bool, AppError> {
    let marked = sqlx::query(
        "UPDATE jobs SET preempt_requested_at = now(), preempted_for = $3
         WHERE id = $1 AND current_epoch = $2 AND state = 'RUNNING' AND preempt_requested_at IS NULL",
    )
    .bind(v.id.0)
    .bind(v.epoch.0 as i64)
    .bind(for_job.0)
    .execute(&mut **tx)
    .await?
    .rows_affected();
    if marked != 1 {
        return Ok(false);
    }
    enqueue(
        tx,
        v.device,
        &DeviceCommand::Checkpoint {
            job_id: v.id,
            epoch: v.epoch,
            pause: true,
            migration_id: None,
        },
    )
    .await?;
    audit::append_tx(
        tx,
        Event {
            actor_account: None,
            actor_device: None,
            action: "job.preempt_requested",
            target: Some(format!("job:{}", v.id)),
            detail: serde_json::json!({ "epoch": v.epoch, "for": for_job, "device": v.device }),
        },
    )
    .await?;
    Ok(true)
}

/// The paused job's checkpoint was saved (`saved`) or not: put it back in the queue, or let it
/// carry on. Called when the computer acknowledges the checkpoint command. Returns the
/// computers to wake.
pub async fn checkpoint_done(
    tx: &mut Transaction<'_, Postgres>,
    job: JobId,
    epoch: Epoch,
    saved: bool,
) -> Result<Vec<DeviceId>, AppError> {
    let Some(r) = sqlx::query(
        "SELECT j.lease_holder, w.state IN ('PENDING','LOST'),
                EXISTS (SELECT 1 FROM checkpoints c WHERE c.job_id = j.id)
         FROM jobs j LEFT JOIN jobs w ON w.id = j.preempted_for
         WHERE j.id = $1 AND j.current_epoch = $2 AND j.preempt_requested_at IS NOT NULL FOR UPDATE OF j",
    )
    .bind(job.0)
    .bind(epoch.0 as i64)
    .fetch_optional(&mut **tx)
    .await?
    else {
        return Ok(vec![]); // not making way (any more)
    };
    let holder: Option<Uuid> = r.get(0);
    let still_waiting = r.get::<Option<bool>, _>(1).unwrap_or(false);
    let has_checkpoint: bool = r.get(2);
    if still_waiting && (saved || has_checkpoint) {
        requeue(tx, job, epoch).await?;
    } else {
        carry_on(tx, job, epoch, holder.map(DeviceId)).await?;
    }
    Ok(holder.map(DeviceId).into_iter().collect())
}

/// Requests whose job left the queue, or whose checkpoint did not arrive in time.
async fn settle(s: &AppState) -> anyhow::Result<()> {
    let rows = sqlx::query(
        "SELECT j.id, j.current_epoch,
                w.state IS NULL OR w.state NOT IN ('PENDING','LOST'),
                j.preempt_requested_at < now() - $1::interval
         FROM jobs j LEFT JOIN jobs w ON w.id = j.preempted_for
         WHERE j.preempt_requested_at IS NOT NULL",
    )
    .bind(format!(
        "{} seconds",
        s.config.fair_share.checkpoint_timeout.num_seconds()
    ))
    .fetch_all(&s.pool)
    .await?;
    for r in rows {
        let (id, epoch, gone, late): (Uuid, i64, bool, bool) =
            (r.get(0), r.get(1), r.get(2), r.get(3));
        if !gone && !late {
            continue;
        }
        let mut tx = s.pool.begin().await?;
        // A job that left the queue no longer needs the room: `checkpoint_done` resumes the paused one.
        let wake = checkpoint_done(&mut tx, JobId(id), Epoch(epoch as u64), false)
            .await
            .map_err(|e| anyhow::anyhow!("{:?}", e.body))?;
        tx.commit().await?;
        for d in wake {
            s.notifier.wake(d);
        }
    }
    // A job that finished or moved before its checkpoint: nothing to pause any more.
    sqlx::query(
        "UPDATE jobs SET preempt_requested_at = NULL, preempted_for = NULL
         WHERE preempt_requested_at IS NOT NULL AND state NOT IN ('RUNNING','CHECKPOINTING')",
    )
    .execute(&s.pool)
    .await?;
    Ok(())
}

/// Back to the queue: the computer stops it (its lease is gone); it resumes from its newest
/// checkpoint when placed again, and the run it gave up does not count as an attempt.
async fn requeue(
    tx: &mut Transaction<'_, Postgres>,
    job: JobId,
    epoch: Epoch,
) -> Result<(), AppError> {
    let n = sqlx::query(
        "UPDATE jobs SET state = 'PENDING', lease_holder = NULL, lease_expires_at = NULL,
                attempts = greatest(attempts - 1, 0), preempt_requested_at = NULL,
                paused_for = preempted_for, paused_until = now() + make_interval(secs => $4),
                preempted_for = NULL, waiting_reason = $3, updated_at = now()
         WHERE id = $1 AND current_epoch = $2 AND state IN ('RUNNING','CHECKPOINTING')",
    )
    .bind(job.0)
    .bind(epoch.0 as i64)
    .bind(PAUSED_REASON)
    .bind(HOLD_SECONDS as f64)
    .execute(&mut **tx)
    .await?
    .rows_affected();
    if n == 0 {
        return Ok(());
    }
    sqlx::query(
        "UPDATE job_executions SET state = 'FENCED', ended_at = now(), reason = 'paused for a higher-priority job'
         WHERE job_id = $1 AND epoch = $2 AND state IN ('GRANTED','RUNNING')",
    )
    .bind(job.0)
    .bind(epoch.0 as i64)
    .execute(&mut **tx)
    .await?;
    crate::routes::migration::abandon_for_job(tx, job.0, "paused for a higher-priority job")
        .await?;
    audit::append_tx(
        tx,
        Event {
            actor_account: None,
            actor_device: None,
            action: "job.preempted",
            target: Some(format!("job:{job}")),
            detail: serde_json::json!({ "epoch": epoch }),
        },
    )
    .await?;
    tracing::info!(%job, epoch = epoch.0, "paused for a higher-priority job; back in the queue");
    Ok(())
}

/// Not needed after all (or nothing to resume from): the paused job continues where it is.
async fn carry_on(
    tx: &mut Transaction<'_, Postgres>,
    job: JobId,
    epoch: Epoch,
    holder: Option<DeviceId>,
) -> Result<(), AppError> {
    sqlx::query("UPDATE jobs SET preempt_requested_at = NULL, preempted_for = NULL WHERE id = $1")
        .bind(job.0)
        .execute(&mut **tx)
        .await?;
    if let Some(device) = holder {
        enqueue(
            tx,
            device,
            &DeviceCommand::Resume {
                job_id: job,
                epoch,
                migration_id: None,
            },
        )
        .await?;
    }
    Ok(())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use chrono::TimeZone;

    fn at(s: i64) -> DateTime<Utc> {
        Utc.timestamp_opt(1_800_000_000 + s, 0).unwrap()
    }

    fn w(n: u128, member: u128, priority: Priority, created: i64) -> Waiting {
        Waiting {
            id: JobId(Uuid::from_u128(n)),
            room: Uuid::from_u128(1),
            member: Uuid::from_u128(member),
            priority,
            weight: 1000,
            created_at: at(created),
        }
    }

    fn order(mut q: Queue, place_all: bool) -> Vec<u128> {
        let mut out = Vec::new();
        while let Some(job) = q.pop() {
            if place_all {
                q.placed(&job);
            }
            out.push(job.id.0.as_u128());
        }
        out
    }

    #[test]
    fn members_take_turns_instead_of_first_come_first_served() {
        // Member 7 queued three jobs before member 8 queued one.
        let jobs = vec![
            w(1, 7, Priority::Normal, 0),
            w(2, 7, Priority::Normal, 1),
            w(3, 7, Priority::Normal, 2),
            w(4, 8, Priority::Normal, 3),
        ];
        assert_eq!(
            order(Queue::new(jobs.clone(), HashMap::new()), true),
            vec![1, 4, 2, 3]
        );
        // Member 7 already runs work: member 8 goes first.
        let busy = HashMap::from([((Uuid::from_u128(1), Uuid::from_u128(7)), 4000)]);
        assert_eq!(
            order(Queue::new(jobs.clone(), busy), true),
            vec![4, 1, 2, 3]
        );
        // Nothing placed (no room anywhere): plain age order within a priority.
        assert_eq!(
            order(Queue::new(jobs, HashMap::new()), false),
            vec![1, 2, 3, 4]
        );
    }

    #[test]
    fn priority_comes_before_fair_share_and_age() {
        let busy = HashMap::from([((Uuid::from_u128(1), Uuid::from_u128(9)), 64_000)]);
        let jobs = vec![
            w(1, 7, Priority::Low, 0),
            w(2, 8, Priority::Normal, 5),
            w(3, 9, Priority::High, 9),
        ];
        assert_eq!(order(Queue::new(jobs, busy), true), vec![3, 2, 1]);
    }

    fn layers(contributed: u64, reserved: u64) -> nc_core::resources::Layers {
        nc_core::resources::Layers {
            physical: contributed,
            available: contributed,
            contributed,
            reserved,
            utilized: 0,
        }
    }

    /// A healthy computer sharing 8 cores, `used` of them granted to running jobs.
    pub(crate) fn computer(name: &str, used: u64) -> Candidate {
        Candidate {
            device_id: DeviceId::new(),
            name: name.into(),
            arch: "x86_64".into(),
            online: true,
            health: nc_core::health::HealthState::Healthy,
            confidence: nc_core::health::Confidence::High,
            policy: nc_core::policy::SharingPolicy {
                enabled: true,
                ..Default::default()
            },
            capacity: nc_core::resources::CapacityView {
                cpu_millicores: layers(8000, used),
                memory_bytes: layers(16 << 30, 0),
                storage_bytes: layers(100 << 30, 0),
                gpus: vec![],
            },
            sandbox_available: true,
            job_workspaces: true,
            teams: true,
            image_cached: Some(true),
            on_battery: false,
            owner_busy: None,
            link: None,
            holds_inputs: false,
            relative_speed: None,
            reliability: 1.0,
            suspect: None,
            packages_missing: None,
            declined: None,
            admission: None,
            active_jobs: 0,
            local_time: at(0).naive_utc(),
            headroom: nc_scheduler::Headroom::default(),
        }
    }

    pub(crate) fn spec(cpu: u64, priority: Priority) -> JobSpec {
        let mut s: JobSpec = serde_json::from_value(serde_json::json!({
            "name": "j", "image": "ncompute/worker-python:3.12-cpu", "command": [], "env": {},
            "resources": { "cpu_millicores": cpu, "memory_bytes": 1u64 << 28, "storage_bytes": 0, "gpu": null },
            "checkpoint": { "adapter": "app_protocol", "interval_seconds": null, "replicas": 2 },
            "inputs": [], "mode": "AUTO", "placement": { "prefer_device": null, "avoid_devices": [] },
            "estimate": { "class": "t", "reference_runtime_s": null, "work_units": null, "long_running": false },
            "max_retries": 1, "network": false, "partitions": null
        }))
        .unwrap();
        s.priority = priority;
        s
    }

    fn running(n: u128, on: &Candidate, cpu: u64, priority: Priority, started: i64) -> Victim {
        Victim {
            id: JobId(Uuid::from_u128(n)),
            epoch: Epoch(1),
            device: on.device_id,
            priority,
            spec: spec(cpu, priority),
            gpu_index: None,
            started_at: at(started),
        }
    }

    #[test]
    fn the_fewest_lower_priority_jobs_are_paused_on_one_computer() {
        let waiting = spec(4000, Priority::Normal);
        let job = JobRequest {
            spec: &waiting,
            excluded: &[],
            submitter_device: None,
            input_bytes: 0,
        };
        // Both computers are full: `a` with four 2-core low jobs, `b` with one 6-core low job
        // and one 2-core high job (never paused for a normal job).
        let (a, b) = (computer("a", 8000), computer("b", 8000));
        let victims = vec![
            running(1, &a, 2000, Priority::Low, 0),
            running(2, &a, 2000, Priority::Low, 10),
            running(3, &a, 2000, Priority::Low, 20),
            running(4, &a, 2000, Priority::Low, 30),
            running(5, &b, 6000, Priority::Low, 0),
            running(6, &b, 2000, Priority::High, 0),
        ];
        let chosen = choose_victims(&job, &[a.clone(), b.clone()], &victims).unwrap();
        assert_eq!(
            chosen.iter().map(|v| v.id.0.as_u128()).collect::<Vec<_>>(),
            vec![5],
            "one pause on b beats two on a"
        );
        // Without b: the two most recently started low jobs on a.
        let chosen = choose_victims(&job, std::slice::from_ref(&a), &victims).unwrap();
        assert_eq!(
            chosen.iter().map(|v| v.id.0.as_u128()).collect::<Vec<_>>(),
            vec![4, 3]
        );
        // Jobs of the same or a higher priority never make way.
        let urgent = spec(4000, Priority::Low);
        let low_job = JobRequest {
            spec: &urgent,
            ..job.clone()
        };
        assert!(choose_victims(&low_job, &[a.clone(), b.clone()], &victims).is_none());
        // A job that fits already pauses nothing.
        assert!(choose_victims(&job, &[computer("free", 0)], &victims).is_none());
    }

    #[test]
    fn gpus_weigh_more_than_cores() {
        assert_eq!(weight(2000, false), 2000);
        assert_eq!(weight(1000, true), 1000 + GPU_WEIGHT);
        assert_eq!(weight(-5, false), 0);
    }
}
