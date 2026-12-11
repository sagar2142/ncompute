//! DISTRIBUTED map jobs (Phase 5, `docs/architecture/06-scheduling.md` §3).
//!
//! A job submitted with `partitions: k` becomes a **group** row that is never placed, plus k
//! **partition** rows. Each partition is an ordinary job: placed by the scheduler (load
//! spreads them over the room's devices), leased, fenced, retried, checkpointed and migrated
//! like any other, with `NC_PARTITION` (0-based) and `NC_PARTITIONS` in its environment.
//!
//! The sweep settles each running group:
//! - in a batch or experiment sweep, a failed or cancelled partition leaves the others
//!   running. The group records the result and error for each item once all are terminal;
//! - in other distributed jobs, a failed or cancelled partition fails the group and cancels
//!   its remaining stages;
//! - when every partition succeeded, the group succeeds with `{"partitions": [r0, r1, …]}`,
//!   or, with `reduce`, a **reduce** job starts with those results as `/nc/in/partials.json`
//!   (`NC_REDUCE=1`) and its result becomes the group's;
//! - meanwhile the group's progress is the mean of its stages'.

use crate::AppState;
use crate::audit::{self, Event};
use crate::error::AppError;
use nc_api::control::ChildJobView;
use nc_core::job::{JobKind, JobSpec, JobState, MAX_INLINE_BYTES, PARTIALS_FILE};
use nc_core::{AccountId, DeviceId, JobId};
use sqlx::{Postgres, Row, Transaction};

/// Insert one stage (partition or reduce) of `parent`, PENDING.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn insert_stage(
    tx: &mut Transaction<'_, Postgres>,
    parent: uuid::Uuid,
    room: uuid::Uuid,
    submitter: AccountId,
    submitter_device: Option<DeviceId>,
    group_spec: &JobSpec,
    kind: JobKind,
    partition: u32,
    worker: Option<DeviceId>,
) -> Result<uuid::Uuid, AppError> {
    let mut spec = group_spec.stage(kind, partition);
    if let Some(device) = worker {
        spec.placement.pin_device = Some(device);
    }
    insert_stage_spec(
        tx,
        parent,
        room,
        submitter,
        submitter_device,
        &spec,
        kind,
        partition,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn insert_stage_spec(
    tx: &mut Transaction<'_, Postgres>,
    parent: uuid::Uuid,
    room: uuid::Uuid,
    submitter: AccountId,
    submitter_device: Option<DeviceId>,
    spec: &JobSpec,
    kind: JobKind,
    partition: u32,
) -> Result<uuid::Uuid, AppError> {
    let id = JobId::new().0;
    sqlx::query(
        "INSERT INTO jobs(id, room_id, submitter_id, submitter_device, name, spec, state, max_retries, kind, parent_id, partition)
         VALUES($1,$2,$3,$4,$5,$6,'PENDING',$7,$8,$9,$10)",
    )
    .bind(id)
    .bind(room)
    .bind(submitter.0)
    .bind(submitter_device.map(|d| d.0))
    .bind(&spec.name)
    .bind(serde_json::to_value(spec).map_err(anyhow::Error::from)?)
    .bind(spec.max_retries as i32)
    .bind(kind.as_str())
    .bind(parent)
    .bind((kind == JobKind::Partition).then_some(partition as i32))
    .execute(&mut **tx)
    .await?;
    Ok(id)
}

/// Cancel every unfinished stage of a group. Returns devices to wake (holders that must
/// stop, and destinations of abandoned migrations).
pub(crate) async fn cancel_stages(
    tx: &mut Transaction<'_, Postgres>,
    group: uuid::Uuid,
    why: &str,
) -> Result<Vec<DeviceId>, AppError> {
    let rows = sqlx::query(
        "SELECT id, current_epoch, lease_holder FROM jobs
         WHERE parent_id = $1 AND state NOT IN ('SUCCEEDED','FAILED','CANCELLED') FOR UPDATE",
    )
    .bind(group)
    .fetch_all(&mut **tx)
    .await?;
    let mut wake = Vec::new();
    for r in rows {
        let (id, epoch, holder): (uuid::Uuid, i64, Option<uuid::Uuid>) =
            (r.get(0), r.get(1), r.get(2));
        sqlx::query(
            "UPDATE jobs SET state = 'CANCELLED', lease_holder = NULL, lease_expires_at = NULL,
                    error = $2, finished_at = now(), updated_at = now() WHERE id = $1",
        )
        .bind(id)
        .bind(why)
        .execute(&mut **tx)
        .await?;
        sqlx::query("UPDATE job_executions SET state = 'CANCELLED', ended_at = now(), reason = $3 WHERE job_id = $1 AND epoch = $2 AND state IN ('GRANTED','RUNNING')")
            .bind(id)
            .bind(epoch)
            .bind(why)
            .execute(&mut **tx)
            .await?;
        wake.extend(crate::routes::migration::abandon_for_job(tx, id, why).await?);
        wake.extend(holder.map(DeviceId));
    }
    Ok(wake)
}

/// A group's stages, partitions first in order, then the reduce stage.
pub(crate) async fn children(
    s: &AppState,
    group: uuid::Uuid,
) -> Result<Vec<ChildJobView>, AppError> {
    Ok(sqlx::query(
        "SELECT j.id, j.kind, j.partition, j.state, d.name, j.progress, j.error
         FROM jobs j LEFT JOIN devices d ON d.id = j.lease_holder
         WHERE j.parent_id = $1 ORDER BY j.kind = 'reduce', j.partition",
    )
    .bind(group)
    .fetch_all(&s.pool)
    .await?
    .into_iter()
    .map(|r| ChildJobView {
        id: JobId(r.get(0)),
        kind: JobKind::parse(&r.get::<String, _>(1)).unwrap_or_default(),
        partition: r.get::<Option<i32>, _>(2).map(|p| p as u32),
        state: JobState::parse(&r.get::<String, _>(3)).unwrap_or(JobState::Failed),
        lease_holder_name: r.get(4),
        fraction: r
            .get::<Option<serde_json::Value>, _>(5)
            .and_then(|p| p.get("fraction").and_then(|f| f.as_f64())),
        error: r.get(6),
    })
    .collect())
}

/// Settle every running group (background loop).
pub(crate) async fn sweep(s: &AppState) -> anyhow::Result<()> {
    let groups: Vec<uuid::Uuid> =
        sqlx::query("SELECT id FROM jobs WHERE kind = 'group' AND state = 'RUNNING'")
            .fetch_all(&s.pool)
            .await?
            .into_iter()
            .map(|r| r.get(0))
            .collect();
    for g in groups {
        if let Err(e) = settle(s, g).await {
            tracing::warn!(group = %g, error = ?e.body, "could not settle group");
        }
    }
    Ok(())
}

struct Stage {
    kind: JobKind,
    partition: Option<i32>,
    state: JobState,
    result: Option<serde_json::Value>,
    error: Option<String>,
    fraction: f64,
}

enum Outcome {
    Running(f64),
    Succeeded(serde_json::Value),
    Failed(String),
    PlanFinished {
        result: serde_json::Value,
        failures: usize,
    },
    StartReduce(Vec<serde_json::Value>),
}

fn decide(spec: &JobSpec, stages: &[Stage]) -> Outcome {
    let k = spec.partitions.unwrap_or(0) as usize;
    let mut parts: Vec<&Stage> = stages
        .iter()
        .filter(|s| s.kind == JobKind::Partition)
        .collect();
    parts.sort_by_key(|p| p.partition);
    if spec.plan.is_some() {
        if parts.len() == k && parts.iter().all(|p| p.state.is_terminal()) {
            // A trial stopped early (it fell behind the others) is not a failure.
            let failures = parts
                .iter()
                .filter(|p| {
                    p.state != JobState::Succeeded
                        && !(p.state == JobState::Cancelled
                            && p.error
                                .as_deref()
                                .is_some_and(|e| e.starts_with(nc_core::experiment::STOPPED_EARLY)))
                })
                .count();
            let results: Vec<_> = parts
                .iter()
                .map(|p| {
                    serde_json::json!({
                        "index": p.partition, "state": p.state, "result": p.result, "error": p.error
                    })
                })
                .collect();
            return Outcome::PlanFinished {
                result: serde_json::json!({ "items": results }),
                failures,
            };
        }
        return Outcome::Running(
            parts
                .iter()
                .map(|p| {
                    if p.state.is_terminal() {
                        1.0
                    } else {
                        p.fraction
                    }
                })
                .sum::<f64>()
                / k.max(1) as f64,
        );
    }
    let reduce = stages.iter().find(|s| s.kind == JobKind::Reduce);
    let ended_badly = |s: &Stage| matches!(s.state, JobState::Failed | JobState::Cancelled);
    if let Some(p) = parts.iter().find(|p| ended_badly(p)) {
        return Outcome::Failed(format!(
            "partition {}/{k} {}: {}",
            p.partition.unwrap_or(0) + 1,
            p.state.as_str().to_lowercase(),
            p.error.as_deref().unwrap_or("no error recorded")
        ));
    }
    if let Some(r) = reduce {
        if ended_badly(r) {
            return Outcome::Failed(format!(
                "reduce {}: {}",
                r.state.as_str().to_lowercase(),
                r.error.as_deref().unwrap_or("no error recorded")
            ));
        }
        if r.state == JobState::Succeeded {
            return Outcome::Succeeded(r.result.clone().unwrap_or(serde_json::Value::Null));
        }
    }
    let done = parts
        .iter()
        .filter(|p| p.state == JobState::Succeeded)
        .count();
    if done == k && parts.len() == k && reduce.is_none() {
        let results: Vec<serde_json::Value> = parts
            .iter()
            .map(|p| p.result.clone().unwrap_or(serde_json::Value::Null))
            .collect();
        return if spec.reduce {
            Outcome::StartReduce(results)
        } else {
            Outcome::Succeeded(serde_json::json!({ "partitions": results }))
        };
    }
    let units = k + usize::from(spec.reduce);
    let sum: f64 =
        parts.iter().map(|p| p.fraction).sum::<f64>() + reduce.map_or(0.0, |r| r.fraction);
    Outcome::Running(if units == 0 { 0.0 } else { sum / units as f64 })
}

async fn settle(s: &AppState, group: uuid::Uuid) -> Result<(), AppError> {
    let mut tx = s.pool.begin().await?;
    let Some(g) = sqlx::query(
        "SELECT room_id, submitter_id, submitter_device, spec, progress FROM jobs
         WHERE id = $1 AND kind = 'group' AND state = 'RUNNING' FOR UPDATE",
    )
    .bind(group)
    .fetch_optional(&mut *tx)
    .await?
    else {
        return Ok(());
    };
    let room: uuid::Uuid = g.get(0);
    let submitter = AccountId(g.get(1));
    let submitter_device = g.get::<Option<uuid::Uuid>, _>(2).map(DeviceId);
    let spec: JobSpec = serde_json::from_value(g.get(3)).map_err(anyhow::Error::from)?;
    let old_fraction = g
        .get::<Option<serde_json::Value>, _>(4)
        .and_then(|p| p.get("fraction").and_then(|f| f.as_f64()));
    let stages: Vec<Stage> = sqlx::query(
        "SELECT kind, partition, state, result, error, progress FROM jobs WHERE parent_id = $1
         ORDER BY kind = 'reduce', partition",
    )
    .bind(group)
    .fetch_all(&mut *tx)
    .await?
    .into_iter()
    .map(|r| {
        let state = JobState::parse(&r.get::<String, _>(2)).unwrap_or(JobState::Failed);
        Stage {
            kind: JobKind::parse(&r.get::<String, _>(0)).unwrap_or_default(),
            partition: r.get(1),
            state,
            result: r.get(3),
            error: r.get(4),
            fraction: if state == JobState::Succeeded {
                1.0
            } else {
                r.get::<Option<serde_json::Value>, _>(5)
                    .and_then(|p| p.get("fraction").and_then(|f| f.as_f64()))
                    .unwrap_or(0.0)
            },
        }
    })
    .collect();
    let k = spec.partitions.unwrap_or(0);
    let mut wake = Vec::new();
    let mut place = None;
    let finish = |state: JobState| state.as_str();
    match decide(&spec, &stages) {
        Outcome::Running(f) => {
            if old_fraction.is_some_and(|o| (o - f).abs() < 1e-6) {
                return Ok(());
            }
            let done = stages
                .iter()
                .filter(|s| s.kind == JobKind::Partition && s.state == JobState::Succeeded)
                .count();
            sqlx::query("UPDATE jobs SET progress = $2, updated_at = now() WHERE id = $1")
                .bind(group)
                .bind(serde_json::json!({
                    "fraction": f, "step": null, "at": chrono::Utc::now(),
                    "message": format!("{done}/{k} partitions done"),
                }))
                .execute(&mut *tx)
                .await?;
        }
        Outcome::StartReduce(results) => {
            sqlx::query("UPDATE jobs SET progress = $2, updated_at = now() WHERE id = $1")
                .bind(group)
                .bind(serde_json::json!({
                    "fraction": f64::from(k) / f64::from(k + 1), "step": null, "at": chrono::Utc::now(),
                    "message": format!("{k}/{k} partitions done; reducing"),
                }))
                .execute(&mut *tx)
                .await?;
            let mut stage = spec.stage(JobKind::Reduce, 0);
            // Objects the partitions published are the reduce stage's inputs too.
            let objects = crate::objects::of_group(&mut tx, group).await?;
            if spec.env.contains_key("NC_TRAINING_ROUND")
                && !(0..k).all(|i| {
                    objects
                        .iter()
                        .any(|object| object.name == format!("gradient-{i}"))
                })
            {
                fail(
                    &mut tx,
                    group,
                    "A training worker did not publish its gradients.",
                )
                .await?;
                tx.commit().await?;
                return Ok(());
            }
            for o in objects {
                if !stage.objects.iter().any(|x| x.name == o.name) {
                    stage.objects.push(o);
                }
            }
            let partials = serde_json::to_string(&results).map_err(anyhow::Error::from)?;
            stage.inline_files.insert(PARTIALS_FILE.into(), partials);
            if let Err(why) = stage.validate() {
                let error = format!(
                    "partition results cannot be handed to the reduce stage ({why}; inline input is limited to {MAX_INLINE_BYTES} B)"
                );
                fail(&mut tx, group, &error).await?;
            } else {
                place = Some(
                    insert_stage_spec(
                        &mut tx,
                        group,
                        room,
                        submitter,
                        submitter_device,
                        &stage,
                        JobKind::Reduce,
                        0,
                    )
                    .await?,
                );
            }
        }
        Outcome::Succeeded(result) => {
            if spec.env.contains_key("NC_TRAINING_ROUND")
                && !crate::objects::of_group(&mut tx, group)
                    .await?
                    .iter()
                    .any(|o| o.name == "training-state")
            {
                fail(
                    &mut tx,
                    group,
                    "The reducer did not publish the training state.",
                )
                .await?;
                tx.commit().await?;
                return Ok(());
            }
            sqlx::query(
                "UPDATE jobs SET state = $2, result = $3, finished_at = now(), updated_at = now(),
                        progress = jsonb_build_object('fraction', 1.0, 'step', NULL, 'message', 'done', 'at', now())
                 WHERE id = $1",
            )
            .bind(group)
            .bind(finish(JobState::Succeeded))
            .bind(&result)
            .execute(&mut *tx)
            .await?;
            audit::append_tx(
                &mut tx,
                Event {
                    actor_account: None,
                    actor_device: None,
                    action: "job.group_complete",
                    target: Some(format!("job:{group}")),
                    detail: serde_json::json!({ "partitions": k, "reduce": spec.reduce, "state": "SUCCEEDED" }),
                },
            )
            .await?;
        }
        Outcome::Failed(error) => {
            fail(&mut tx, group, &error).await?;
            wake = cancel_stages(&mut tx, group, "another stage of this job failed").await?;
        }
        Outcome::PlanFinished { result, failures } => {
            let state = if failures == 0 {
                JobState::Succeeded
            } else {
                JobState::Failed
            };
            let error = (failures > 0)
                .then(|| format!("{failures} of {k} items or trials did not succeed."));
            sqlx::query(
                "UPDATE jobs SET state=$2,result=$3,error=$4,finished_at=now(),updated_at=now(),
                 progress=jsonb_build_object('fraction',1.0,'step',NULL,'message','done','at',now())
                 WHERE id=$1",
            )
            .bind(group)
            .bind(finish(state))
            .bind(result)
            .bind(error)
            .execute(&mut *tx)
            .await?;
            audit::append_tx(&mut tx, Event {
                actor_account: None, actor_device: None, action: "job.group_complete",
                target: Some(format!("job:{group}")),
                detail: serde_json::json!({ "partitions": k, "state": finish(state), "failed": failures }),
            }).await?;
        }
    }
    tx.commit().await?;
    for d in wake {
        s.notifier.wake(d);
    }
    if let Some(id) = place {
        crate::placement::try_place(s, JobId(id)).await?;
    }
    Ok(())
}

async fn fail(
    tx: &mut Transaction<'_, Postgres>,
    group: uuid::Uuid,
    error: &str,
) -> Result<(), AppError> {
    sqlx::query(
        "UPDATE jobs SET state = 'FAILED', error = $2, finished_at = now(), updated_at = now() WHERE id = $1",
    )
    .bind(group)
    .bind(error)
    .execute(&mut **tx)
    .await?;
    audit::append_tx(
        tx,
        Event {
            actor_account: None,
            actor_device: None,
            action: "job.group_complete",
            target: Some(format!("job:{group}")),
            detail: serde_json::json!({ "state": "FAILED", "error": error }),
        },
    )
    .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec(k: u32, reduce: bool) -> JobSpec {
        let mut s: JobSpec = serde_json::from_value(serde_json::json!({
            "name": "g", "image": "img", "command": [], "env": {},
            "resources": { "cpu_millicores": 1000, "memory_bytes": 67108864u64, "storage_bytes": 0, "gpu": null },
            "checkpoint": { "adapter": "none", "interval_seconds": null, "replicas": 1 }, "inputs": [],
            "mode": "DISTRIBUTED", "placement": { "prefer_device": null, "avoid_devices": [], "pin_device": null },
            "estimate": { "class": "c", "reference_runtime_s": null, "work_units": null, "long_running": false },
            "max_retries": 1, "network": false, "partitions": k, "inline_files": {}
        }))
        .unwrap();
        s.reduce = reduce;
        s
    }

    fn part(i: i32, state: JobState, fraction: f64) -> Stage {
        Stage {
            kind: JobKind::Partition,
            partition: Some(i),
            state,
            result: (state == JobState::Succeeded).then(|| serde_json::json!({ "i": i })),
            error: (state == JobState::Failed).then(|| "exited with code 1".into()),
            fraction,
        }
    }

    #[test]
    fn progress_results_reduce_and_failure() {
        let s = spec(2, false);
        match decide(
            &s,
            &[
                part(0, JobState::Succeeded, 1.0),
                part(1, JobState::Running, 0.5),
            ],
        ) {
            Outcome::Running(f) => assert!((f - 0.75).abs() < 1e-9),
            _ => panic!("running"),
        }
        match decide(
            &s,
            &[
                part(1, JobState::Succeeded, 1.0),
                part(0, JobState::Succeeded, 1.0),
            ],
        ) {
            Outcome::Succeeded(r) => {
                assert_eq!(r["partitions"], serde_json::json!([{ "i": 0 }, { "i": 1 }]))
            }
            _ => panic!("succeeded"),
        }
        let s = spec(2, true);
        let both = [
            part(0, JobState::Succeeded, 1.0),
            part(1, JobState::Succeeded, 1.0),
        ];
        assert!(matches!(decide(&s, &both), Outcome::StartReduce(r) if r.len() == 2));
        let mut with_reduce: Vec<Stage> = both.into_iter().collect();
        with_reduce.push(Stage {
            kind: JobKind::Reduce,
            partition: None,
            state: JobState::Succeeded,
            result: Some(serde_json::json!({ "total": 3 })),
            error: None,
            fraction: 1.0,
        });
        assert!(matches!(decide(&s, &with_reduce), Outcome::Succeeded(r) if r["total"] == 3));
        match decide(
            &s,
            &[
                part(0, JobState::Failed, 0.2),
                part(1, JobState::Running, 0.4),
            ],
        ) {
            Outcome::Failed(e) => assert!(
                e.starts_with("partition 1/2 failed: exited with code 1"),
                "{e}"
            ),
            _ => panic!("failed"),
        }
    }
}
