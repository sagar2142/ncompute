//! Adaptive rebalancer: temperature-aware load balancing and automatic migration
//! (`06-scheduling.md` §4, `08-migration-and-recovery.md` §3; Phases 10–11).
//!
//! Every `interval` it looks at RUNNING, checkpointable jobs and the latest heartbeat of the
//! device running each one. A trigger (sustained THROTTLING, a temperature trend predicted
//! to reach critical, low battery, memory pressure, or the job running much slower than on
//! another device that measured its workload class) starts an evaluation:
//!
//! 1. destination through the scheduler's hard filters, excluding the source (performance
//!    moves only consider HEALTHY destinations), with thermal headroom ≥ 10 °C;
//! 2. anti-thrashing guards: per-job cooldown, one active migration per device, an hourly
//!    budget of 20% of running jobs, and three consecutive confirmations;
//! 3. the benefit model: performance moves must gain 1.25 × their full cost.
//!
//! The move itself is the same code path as a manual migration (`start_migration`), so it
//! passes the same checks and rolls back the same way.
//!
//! **Measured speeds.** Every running job with a reference runtime also yields a speed
//! sample for its device and workload class (progress rate × reference; 1.0 = as fast as
//! the reference) while that device is not throttling. Samples are averaged into
//! `device_speeds`, which placement (ECT) and the cost model read. Each change of outcome or reason is
//! written to `rebalance_decisions`, so the log explains why work moved and why it did not.

use crate::AppState;
use crate::routes::migration::{Requester, start_migration};
use chrono::{DateTime, Utc};
use nc_api::control::TelemetrySummary;
use nc_core::DeviceId;
use nc_core::health::HealthState;
use nc_core::job::JobSpec;
use nc_core::net::LinkEstimate;
use nc_core::policy::SharingPolicy;
use nc_migration::policy::{
    self, ASSUMED_THROTTLE_FACTOR, CostInputs, Detected, Guards, ProgressPoint, SourceObservation,
    Trigger,
};
use sqlx::Row;
use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Restore time assumed for a destination with no completed migrations yet (s). Measured
/// on Device A: container start + Python/PyTorch import + load ≈ 5–6 s.
const DEFAULT_RESTORE_S: f64 = 8.0;
/// Checkpoint time assumed when the job has not checkpointed yet (s).
const DEFAULT_CHECKPOINT_S: f64 = 2.0;
/// Progress samples older than this are dropped.
const PROGRESS_HORIZON: Duration = Duration::from_secs(600);
const SAMPLE_PERIOD: Duration = Duration::from_secs(5);
/// Speed samples use the progress of the last minute, and are taken at most once a minute
/// per execution.
const SPEED_WINDOW_S: f64 = 60.0;

#[derive(Default)]
struct Memory {
    /// Progress observed per (job, epoch), on the monotonic clock of `origin`.
    progress: HashMap<(uuid::Uuid, i64), VecDeque<ProgressPoint>>,
    /// Consecutive evaluations that saw the same trigger, per job.
    streak: HashMap<uuid::Uuid, (Trigger, u32)>,
    /// Last logged (trigger, outcome, code), per job, to log changes only.
    logged: HashMap<uuid::Uuid, (Trigger, &'static str, &'static str)>,
    /// When a speed sample was last recorded, per (job, epoch).
    speed_recorded: HashMap<(uuid::Uuid, i64), f64>,
}

pub(crate) async fn run(s: Arc<AppState>) {
    if !s.config.rebalance.enabled {
        tracing::info!("rebalancer disabled");
        return;
    }
    let origin = Instant::now();
    let mut mem = Memory::default();
    let period = SAMPLE_PERIOD.min(s.config.rebalance.interval);
    let mut tick = tokio::time::interval(period);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut last_eval = Instant::now();
    loop {
        tick.tick().await;
        let evaluate = last_eval.elapsed() >= s.config.rebalance.interval;
        if evaluate {
            last_eval = Instant::now();
        }
        if let Err(e) = pass(&s, &mut mem, origin, evaluate).await {
            tracing::error!(error = %e, "rebalancer pass failed");
        }
    }
}

struct RunningJob {
    id: uuid::Uuid,
    room: uuid::Uuid,
    epoch: i64,
    holder: DeviceId,
    spec: JobSpec,
    fraction: Option<f64>,
    gpu_index: Option<u32>,
    migratable: bool,
}

async fn pass(
    s: &AppState,
    mem: &mut Memory,
    origin: Instant,
    evaluate: bool,
) -> anyhow::Result<()> {
    let rows = sqlx::query(
        "SELECT j.id, j.room_id, j.current_epoch, j.lease_holder, j.spec, j.progress, je.gpu_index
         FROM jobs j JOIN job_executions je ON je.job_id = j.id AND je.epoch = j.current_epoch
         WHERE j.state = 'RUNNING' AND j.lease_holder IS NOT NULL AND j.preempt_requested_at IS NULL",
    )
    .fetch_all(&s.pool)
    .await?;
    let now_s = origin.elapsed().as_secs_f64();
    let mut jobs = Vec::new();
    for r in rows {
        let Ok(spec) = serde_json::from_value::<JobSpec>(r.get(4)) else {
            continue;
        };
        let progress: Option<serde_json::Value> = r.get(5);
        jobs.push(RunningJob {
            migratable: spec.checkpoint.adapter.is_migratable(),
            id: r.get(0),
            room: r.get(1),
            epoch: r.get(2),
            holder: DeviceId(r.get(3)),
            spec,
            fraction: progress.and_then(|p| p.get("fraction").and_then(|f| f.as_f64())),
            gpu_index: r.get::<Option<i32>, _>(6).map(|g| g as u32),
        });
    }
    // Progress memory: keep a point whenever the reported fraction changes.
    let live: std::collections::HashSet<(uuid::Uuid, i64)> =
        jobs.iter().map(|j| (j.id, j.epoch)).collect();
    mem.progress.retain(|k, _| live.contains(k));
    for j in &jobs {
        let Some(f) = j.fraction else { continue };
        let q = mem.progress.entry((j.id, j.epoch)).or_default();
        if q.back()
            .is_none_or(|p| (p.fraction - f).abs() > f64::EPSILON)
        {
            q.push_back(ProgressPoint {
                at_s: now_s,
                fraction: f,
            });
        }
        while q
            .front()
            .is_some_and(|p| now_s - p.at_s > PROGRESS_HORIZON.as_secs_f64())
        {
            q.pop_front();
        }
    }
    record_speeds(s, mem, &jobs, now_s).await?;
    if !evaluate {
        return Ok(());
    }
    // Only checkpointable work can move.
    jobs.retain(|j| j.migratable);
    let running_jobs = jobs.len();
    mem.streak.retain(|k, _| jobs.iter().any(|j| j.id == *k));
    mem.logged.retain(|k, _| jobs.iter().any(|j| j.id == *k));
    let mut sources: HashMap<DeviceId, Option<(TelemetrySummary, SharingPolicy)>> = HashMap::new();
    for j in &jobs {
        if let std::collections::hash_map::Entry::Vacant(e) = sources.entry(j.holder) {
            e.insert(source_snapshot(s, j.holder).await?);
        }
        let Some(Some((summary, pol))) = sources.get(&j.holder) else {
            continue;
        };
        let obs = SourceObservation {
            subsystems: &summary.subsystems,
            on_battery: summary.on_ac == Some(false),
            battery_pct: summary.battery_pct,
            allow_on_battery: pol.power.allow_on_battery,
            min_battery_pct: pol.power.min_battery_pct,
            owner_busy: summary
                .owner_busy
                .as_ref()
                .map(|_| nc_core::policy::OWNER_ACTIVE),
        };
        let now = Utc::now();
        let det = match policy::detect(&obs, j.gpu_index, now, s.config.rebalance.throttle_sustain)
        {
            Some(d) => Some(d),
            None => imbalance(s, mem, j, now_s).await?,
        };
        let Some(det) = det else {
            mem.streak.remove(&j.id);
            mem.logged.remove(&j.id);
            continue;
        };
        let streak = match mem.streak.get(&j.id) {
            Some((t, n)) if *t == det.trigger => n + 1,
            _ => 1,
        };
        mem.streak.insert(j.id, (det.trigger, streak));
        let samples: Vec<ProgressPoint> = mem
            .progress
            .get(&(j.id, j.epoch))
            .map(|q| q.iter().copied().collect())
            .unwrap_or_default();
        let since_s = det
            .since
            .map(|t| now_s - (now - t).num_milliseconds().max(0) as f64 / 1000.0)
            .unwrap_or(0.0);
        let outcome = consider(s, j, &det, summary, streak, running_jobs, &samples, since_s).await;
        let (verdict, code) = match &outcome {
            Outcome::Migrate { .. } => ("migrate", "started"),
            Outcome::Hold { code, .. } => ("hold", *code),
        };
        if matches!(outcome, Outcome::Migrate { .. }) {
            mem.streak.remove(&j.id);
        }
        let key = (det.trigger, verdict, code);
        if mem.logged.get(&j.id) == Some(&key) {
            continue;
        }
        mem.logged.insert(j.id, key);
        record(s, j, &det, outcome).await?;
    }
    Ok(())
}

/// Speed index of this execution over the last minute, if it has a reference runtime and
/// enough progress reports.
fn current_speed(mem: &Memory, j: &RunningJob, now_s: f64) -> Option<f64> {
    let reference = j.spec.estimate.reference_runtime_s? as f64;
    let samples: Vec<ProgressPoint> = mem
        .progress
        .get(&(j.id, j.epoch))?
        .iter()
        .copied()
        .collect();
    policy::observed_speed(&samples, now_s - SPEED_WINDOW_S, reference)
}

/// Fold each running execution's recent speed into `device_speeds` (once a minute), unless
/// its device is throttling (that would record a degraded speed as the device's own).
async fn record_speeds(
    s: &AppState,
    mem: &mut Memory,
    jobs: &[RunningJob],
    now_s: f64,
) -> anyhow::Result<()> {
    mem.speed_recorded
        .retain(|k, _| jobs.iter().any(|j| (j.id, j.epoch) == *k));
    for j in jobs {
        if mem
            .speed_recorded
            .get(&(j.id, j.epoch))
            .is_some_and(|t| now_s - t < SPEED_WINDOW_S)
        {
            continue;
        }
        let Some(speed) = current_speed(mem, j, now_s) else {
            continue;
        };
        let Some((summary, _)) = source_snapshot(s, j.holder).await? else {
            continue;
        };
        let degraded = summary.subsystems.iter().any(|d| {
            (d.subsystem == "cpu"
                || j.gpu_index
                    .is_some_and(|i| d.subsystem == format!("gpu{i}")))
                && matches!(d.state, HealthState::Throttling | HealthState::Critical)
        }) || summary.cpu_perf_factor.is_some_and(|f| f < 0.95);
        if degraded {
            continue;
        }
        let prev: Option<f64> =
            sqlx::query("SELECT speed FROM device_speeds WHERE device_id = $1 AND class = $2")
                .bind(j.holder.0)
                .bind(&j.spec.estimate.class)
                .fetch_optional(&s.pool)
                .await?
                .map(|r| r.get(0));
        let v = policy::ewma(prev, speed);
        sqlx::query(
            "INSERT INTO device_speeds(device_id, class, speed, samples) VALUES($1,$2,$3,1)
             ON CONFLICT (device_id, class) DO UPDATE SET speed = $3,
               samples = device_speeds.samples + 1, updated_at = now()",
        )
        .bind(j.holder.0)
        .bind(&j.spec.estimate.class)
        .bind(v)
        .execute(&s.pool)
        .await?;
        mem.speed_recorded.insert((j.id, j.epoch), now_s);
    }
    Ok(())
}

/// Imbalance: this job runs much slower here than another room device that is online,
/// healthy and has measured this workload class.
async fn imbalance(
    s: &AppState,
    mem: &Memory,
    j: &RunningJob,
    now_s: f64,
) -> anyhow::Result<Option<Detected>> {
    let Some(here) = current_speed(mem, j, now_s) else {
        return Ok(None);
    };
    let best = sqlx::query(
        "SELECT d.name, ds.speed FROM device_speeds ds
         JOIN room_devices rd ON rd.device_id = ds.device_id AND rd.room_id = $1
         JOIN devices d ON d.id = ds.device_id
         JOIN device_snapshots sn ON sn.device_id = d.id
         WHERE ds.class = $2 AND ds.device_id <> $3 AND ds.samples >= $4
           AND d.revoked_at IS NULL AND d.last_seen_at > $5 AND sn.health = 'HEALTHY'
         ORDER BY ds.speed DESC LIMIT 1",
    )
    .bind(j.room)
    .bind(&j.spec.estimate.class)
    .bind(j.holder.0)
    .bind(policy::MIN_SPEED_SAMPLES as i32)
    .bind(Utc::now() - s.config.online_window)
    .fetch_optional(&s.pool)
    .await?;
    Ok(best.and_then(|r| {
        let name: String = r.get(0);
        policy::detect_imbalance(here, Some((&name, r.get::<f64, _>(1))))
    }))
}

async fn source_snapshot(
    s: &AppState,
    device: DeviceId,
) -> anyhow::Result<Option<(TelemetrySummary, SharingPolicy)>> {
    let r = sqlx::query(
        "SELECT sn.summary, sp.policy FROM devices d
         JOIN device_snapshots sn ON sn.device_id = d.id
         LEFT JOIN sharing_policies sp ON sp.device_id = d.id
         WHERE d.id = $1 AND d.last_seen_at > $2",
    )
    .bind(device.0)
    .bind(Utc::now() - s.config.online_window)
    .fetch_optional(&s.pool)
    .await?;
    Ok(r.and_then(|r| {
        let summary = serde_json::from_value(r.get(0)).ok()?;
        let policy = r
            .get::<Option<serde_json::Value>, _>(1)
            .and_then(|v| serde_json::from_value(v).ok())
            .unwrap_or_default();
        Some((summary, policy))
    }))
}

enum Outcome {
    Migrate {
        dest: DeviceId,
        migration: uuid::Uuid,
        reason: String,
        detail: serde_json::Value,
    },
    Hold {
        code: &'static str,
        reason: String,
        dest: Option<DeviceId>,
        detail: serde_json::Value,
    },
}

fn hold(code: &'static str, reason: impl Into<String>) -> Outcome {
    Outcome::Hold {
        code,
        reason: reason.into(),
        dest: None,
        detail: serde_json::json!({}),
    }
}

#[allow(clippy::too_many_arguments)]
async fn consider(
    s: &AppState,
    j: &RunningJob,
    det: &Detected,
    src: &TelemetrySummary,
    streak: u32,
    running_jobs: usize,
    samples: &[ProgressPoint],
    since_s: f64,
) -> Outcome {
    match consider_inner(s, j, det, src, streak, running_jobs, samples, since_s).await {
        Ok(o) => o,
        Err(e) => hold("error", format!("evaluation failed: {e}")),
    }
}

#[allow(clippy::too_many_arguments)]
async fn consider_inner(
    s: &AppState,
    j: &RunningJob,
    det: &Detected,
    src: &TelemetrySummary,
    streak: u32,
    running_jobs: usize,
    samples: &[ProgressPoint],
    since_s: f64,
) -> anyhow::Result<Outcome> {
    let safety = det.trigger.is_safety();

    // 1. Destination: hard filters (incl. ≥ 10 °C headroom), source excluded.
    // The move ships a fresh checkpoint from the source; CDC dedup means a device holding the
    // previous one already has most of it.
    let mut tx = s.pool.begin().await?;
    let mut data = crate::placement::checkpoint_data(&mut tx, j.id)
        .await?
        .unwrap_or(crate::placement::DataSource {
            holders: Vec::new(),
            bytes: 0,
        });
    if !data.holders.contains(&j.holder) {
        data.holders.push(j.holder);
    }
    let mut candidates =
        crate::placement::load_candidates(&mut tx, s, j.room, &j.spec, Some(&data)).await?;
    if let Some(p) = crate::environments::installed(s, j.room, &j.spec)
        .await
        .map_err(|e| anyhow::anyhow!("{:?}", e.body))?
    {
        p.mark(&mut candidates);
    }
    tx.commit().await?;
    if !safety || det.trigger == Trigger::MemoryPressure {
        // Moving for speed onto a device that is itself warming would invite ping-pong. The
        // same for memory: a destination short of memory too (WARM) would only push the job
        // back (seen with two agents sharing one machine's RAM).
        candidates.retain(|c| c.health == HealthState::Healthy);
    }
    let excluded = [j.holder];
    let decision = nc_scheduler::place(
        &nc_scheduler::JobRequest {
            spec: &j.spec,
            excluded: &excluded,
            submitter_device: None,
            input_bytes: data.bytes,
        },
        &candidates,
    );
    let Some(dest) = decision.chosen else {
        return Ok(Outcome::Hold {
            code: "no_destination",
            reason: format!("no compatible destination: {}", decision.summary),
            dest: None,
            detail: serde_json::json!({ "scheduler": decision }),
        });
    };
    let dest_c = candidates.iter().find(|c| c.device_id == dest);

    // 2. Anti-thrashing guards.
    let cooldown = s.config.rebalance.cooldown;
    let last: Option<DateTime<Utc>> =
        sqlx::query("SELECT max(created_at) FROM migrations WHERE job_id = $1")
            .bind(j.id)
            .fetch_one(&s.pool)
            .await?
            .get(0);
    let cooldown_left_s = last
        .map(|t| cooldown.as_secs_f64() - (Utc::now() - t).num_milliseconds() as f64 / 1000.0)
        .filter(|left| *left > 0.0);
    let device_busy: bool = sqlx::query(
        "SELECT EXISTS (SELECT 1 FROM migrations WHERE state NOT IN ('COMPLETED','FAILED','ROLLED_BACK')
           AND (source_device = ANY($1) OR dest_device = ANY($1)))",
    )
    .bind(vec![j.holder.0, dest.0])
    .fetch_one(&s.pool)
    .await?
    .get(0);
    let auto_last_hour: i64 = sqlx::query(
        "SELECT count(*) FROM migrations WHERE requested_by IS NULL AND created_at > now() - interval '1 hour'",
    )
    .fetch_one(&s.pool)
    .await?
    .get(0);
    let rb = &s.config.rebalance;
    let budget = ((running_jobs as f64) * rb.budget_fraction)
        .ceil()
        .max(f64::from(rb.budget_min_per_hour)) as i64;
    let guards = Guards {
        cooldown_left_s,
        device_busy,
        hourly_budget_left: (budget - auto_last_hour).max(0) as u32,
        confirmations: streak,
    };
    if let Err(why) = policy::admissible(det.trigger, &guards) {
        let code = if guards.device_busy {
            "busy"
        } else if why.starts_with("per-job cooldown") {
            "cooldown"
        } else if why.starts_with("waiting for confirmation") {
            "unconfirmed"
        } else {
            "budget"
        };
        return Ok(Outcome::Hold {
            code,
            reason: why,
            dest: Some(dest),
            detail: serde_json::json!({ "guards": {
                "cooldown_left_s": guards.cooldown_left_s, "device_busy": guards.device_busy,
                "hourly_budget_left": guards.hourly_budget_left, "confirmations": guards.confirmations } }),
        });
    }

    // 3. Benefit model.
    let ckpt = sqlx::query(
        "SELECT c.size_bytes, c.meta FROM checkpoints c WHERE c.job_id = $1 ORDER BY c.created_at DESC LIMIT 1",
    )
    .bind(j.id)
    .fetch_optional(&s.pool)
    .await?;
    let (checkpoint_s, checkpoint_basis, transfer_s, transfer_basis) = match &ckpt {
        Some(r) => {
            let meta: serde_json::Value = r.get(1);
            let ms = meta
                .get("create_ms")
                .and_then(|v| v.as_f64())
                .unwrap_or(0.0)
                + meta
                    .get("ingest_ms")
                    .and_then(|v| v.as_f64())
                    .unwrap_or(0.0);
            let size = r.get::<i64, _>(0).max(0) as u64;
            let (t, tb) = transfer_estimate(dest_c, size);
            if ms > 0.0 {
                (
                    ms / 1000.0,
                    "latest checkpoint (measured)".to_string(),
                    t,
                    tb,
                )
            } else {
                (DEFAULT_CHECKPOINT_S, "assumed".to_string(), t, tb)
            }
        }
        None => (
            DEFAULT_CHECKPOINT_S,
            "assumed (no checkpoint yet)".to_string(),
            0.0,
            "unknown size (no checkpoint yet)".to_string(),
        ),
    };
    let restore_avg: Option<f64> = sqlx::query(
        "SELECT avg(x) FROM (SELECT (metrics->'restore'->>'restore_ms')::float8 / 1000.0 AS x FROM migrations
           WHERE dest_device = $1 AND state = 'COMPLETED' AND metrics->'restore' ? 'restore_ms'
           ORDER BY created_at DESC LIMIT 5) t",
    )
    .bind(dest.0)
    .fetch_one(&s.pool)
    .await?
    .get(0);
    let (restore_s, restore_basis) = match restore_avg {
        Some(v) => (v, "mean of recent restores on this destination"),
        None => (
            DEFAULT_RESTORE_S,
            "assumed (no restore measured on this destination)",
        ),
    };
    // Source slowdown (throttling only): what the platform reports, or a recorded assumption.
    let (factor, factor_basis) = match (det.trigger, det.subsystem.as_str(), src.cpu_perf_factor) {
        (Trigger::SustainedThrottling, "cpu", Some(f)) if f < 1.0 => {
            (f64::from(f.max(0.05)), "reported CPU performance limit")
        }
        (Trigger::SustainedThrottling, _, _) => (
            ASSUMED_THROTTLE_FACTOR,
            "assumed (platform reports no slowdown factor)",
        ),
        _ => (1.0, "not throttled"),
    };
    let fraction = j.fraction.unwrap_or(0.0);
    let (remaining_src, remaining_basis) = match policy::remaining_from_rate(samples, since_s) {
        Some(r) => (
            Some(r),
            "rate observed on the source since the trigger began".to_string(),
        ),
        None => match j.spec.estimate.reference_runtime_s {
            Some(reference) if j.fraction.is_some() => (
                Some(reference as f64 * (1.0 - fraction) / factor),
                "submitter's runtime estimate × remaining fraction ÷ slowdown".to_string(),
            ),
            _ => (
                None,
                "unknown (too few progress reports, no runtime estimate)".to_string(),
            ),
        },
    };
    // At the destination: its measured speed for this workload class when known; otherwise
    // the source's own speed without its slowdown.
    let dest_speed = dest_c.and_then(|c| c.relative_speed);
    let (remaining_dst, dest_basis) = match (dest_speed, j.spec.estimate.reference_runtime_s) {
        (Some(v), Some(reference)) if j.fraction.is_some() => (
            Some((1.0 - fraction).max(0.0) * reference as f64 / v),
            format!("measured speed of the destination for this workload class: {v:.2}× reference"),
        ),
        _ => (
            remaining_src.map(|r| r * factor),
            "same speed as the source without its slowdown (destination speed not measured)"
                .to_string(),
        ),
    };
    let headroom = dest_c
        .and_then(|c| c.headroom.relevant(j.gpu_index))
        .map(f64::from);
    let inputs = CostInputs {
        checkpoint_s,
        transfer_s,
        restore_s,
        remaining_work_s_at_source: remaining_src,
        remaining_work_s_at_dest: remaining_dst,
        dest_thermal_headroom_c: headroom,
        safety,
    };
    let verdict = policy::evaluate(&inputs);
    let detail = serde_json::json!({
        "trigger_detail": det.detail,
        "subsystem": det.subsystem,
        "inputs": inputs,
        "decision": verdict,
        "basis": {
            "checkpoint": checkpoint_basis, "transfer": transfer_basis, "restore": restore_basis,
            "slowdown_factor": factor, "slowdown": factor_basis, "remaining": remaining_basis,
            "destination_speed": dest_speed, "remaining_at_destination": dest_basis,
            "progress_fraction": j.fraction,
        },
        "destination": dest_c.map(|c| &c.name),
        "scheduler": decision.summary,
    });
    if !verdict.migrate {
        let code = if verdict.reason.starts_with("destination thermal headroom") {
            "headroom"
        } else if verdict.reason.starts_with("remaining work unknown") {
            "unknown_work"
        } else {
            "not_worth_it"
        };
        return Ok(Outcome::Hold {
            code,
            reason: verdict.reason,
            dest: Some(dest),
            detail,
        });
    }

    // 4. Move: the same path as a manual migration.
    let reason = format!("auto: {}", det.detail);
    match start_migration(
        s,
        j.id,
        Some(dest),
        reason.clone(),
        Requester {
            account: None,
            requested: serde_json::json!({ "by": "rebalancer", "trigger": det.trigger.as_str() }),
            authorized: serde_json::json!({
                "by": "rebalancer",
                "basis": "job is checkpointable; destination is in the job's room and passes the owner's sharing policy",
            }),
        },
        Some(serde_json::json!({ "rebalance": detail })),
    )
    .await
    {
        Ok(started) => Ok(Outcome::Migrate {
            dest: started.dest,
            migration: started.id,
            reason: format!("{}; {}", det.detail, verdict.reason),
            detail,
        }),
        Err(e) => Ok(Outcome::Hold {
            code: "start_failed",
            reason: format!("could not start: {}", e.body.message),
            dest: Some(dest),
            detail,
        }),
    }
}

async fn record(s: &AppState, j: &RunningJob, det: &Detected, o: Outcome) -> anyhow::Result<()> {
    let (outcome, code, reason, dest, migration, detail) = match o {
        Outcome::Migrate {
            dest,
            migration,
            reason,
            detail,
        } => (
            "migrate",
            "started",
            reason,
            Some(dest),
            Some(migration),
            detail,
        ),
        Outcome::Hold {
            code,
            reason,
            dest,
            detail,
        } => ("hold", code, reason, dest, None, detail),
    };
    tracing::info!(job = %j.id, trigger = det.trigger.as_str(), outcome, code, %reason, "rebalancer");
    sqlx::query(
        "INSERT INTO rebalance_decisions(room_id, job_id, source_device, trigger, outcome, code, reason, dest_device, migration_id, detail)
         VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10)",
    )
    .bind(j.room)
    .bind(j.id)
    .bind(j.holder.0)
    .bind(det.trigger.as_str())
    .bind(outcome)
    .bind(code)
    .bind(&reason)
    .bind(dest.map(|d| d.0))
    .bind(migration)
    .bind(detail)
    .execute(&s.pool)
    .await?;
    Ok(())
}

/// Seconds to get a checkpoint of `size` bytes to the destination, and how that was estimated.
fn transfer_estimate(dest: Option<&nc_scheduler::Candidate>, size: u64) -> (f64, String) {
    let fb = nc_scheduler::FALLBACK_MBPS;
    match dest {
        Some(c) if c.holds_inputs => (
            0.0,
            "latest checkpoint already replicated to the destination".to_string(),
        ),
        Some(c) => match c.link {
            Some(l) if l.throughput_mbps.is_some() => (
                l.transfer_seconds(size, 3, fb),
                format!(
                    "{size} B over the measured link: {:.0} Mbit/s, {:.1} ms RTT",
                    l.throughput_mbps.unwrap_or(fb),
                    l.rtt_ms
                ),
            ),
            Some(l) => (
                l.transfer_seconds(size, 3, fb),
                format!(
                    "{size} B: measured RTT {:.1} ms, assumed {fb} Mbit/s (no throughput sample yet)",
                    l.rtt_ms
                ),
            ),
            None => fallback_transfer(size),
        },
        None => fallback_transfer(size),
    }
}

fn fallback_transfer(size: u64) -> (f64, String) {
    let fb = nc_scheduler::FALLBACK_MBPS;
    let link = LinkEstimate {
        rtt_ms: 100.0,
        ..LinkEstimate::LOCAL
    };
    (
        link.transfer_seconds(size, 3, fb),
        format!("{size} B at an assumed {fb} Mbit/s, 3 × 100 ms RTT (link not measured)"),
    )
}
