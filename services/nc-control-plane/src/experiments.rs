//! Experiment tracking and early stopping (`nc_core::experiment`).
//!
//! - Agents send the metrics a workload records with their lease renewals and completion;
//!   they are stored per job (bounded: 64 names, 10,000 steps each) and fenced like logs.
//! - `GET /v1/jobs/{id}/metrics` returns them for charts: the job's own, or every trial's for
//!   a sweep.
//! - [`stop_weak_trials`] applies a sweep's `stop_early` rule (the median stopping rule) to its
//!   running trials, so their computers go to the trials still waiting.

use crate::AppState;
use crate::audit::{self, Event};
use crate::auth::UserAuth;
use crate::error::{ApiResult, AppError};
use axum::Json;
use axum::extract::{Path, State};
use chrono::{DateTime, Utc};
use nc_api::control::{JobMetrics, MAX_SERIES_POINTS, MetricPoint, RunMetrics};
use nc_core::job::{JobKind, JobSpec, JobState, MAX_METRIC_NAMES, MAX_METRIC_POINTS};
use nc_core::workspace::JobPlan;
use nc_core::{DeviceId, JobId};
use sqlx::{Postgres, Row, Transaction};
use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;
use uuid::Uuid;

/// Store the metrics one execution sent. The caller holds the job's row lock (fenced).
pub(crate) async fn record(
    tx: &mut Transaction<'_, Postgres>,
    job: Uuid,
    points: &[MetricPoint],
) -> Result<(), AppError> {
    if points.is_empty() {
        return Ok(());
    }
    let mut counts: HashMap<String, i64> =
        sqlx::query("SELECT name, count(*) FROM job_metrics WHERE job_id = $1 GROUP BY name")
            .bind(job)
            .fetch_all(&mut **tx)
            .await?
            .into_iter()
            .map(|r| (r.get(0), r.get(1)))
            .collect();
    // The latest value per (name, step) in this batch; a repeated step replaces the stored one.
    let mut batch: BTreeMap<(String, i64), (f64, DateTime<Utc>)> = BTreeMap::new();
    for p in points {
        let Ok(step) = i64::try_from(p.step) else {
            continue;
        };
        for (name, &value) in &p.values {
            if !value.is_finite() || !nc_core::job::valid_metric_name(name) {
                continue;
            }
            if !counts.contains_key(name) {
                if counts.len() >= MAX_METRIC_NAMES {
                    continue;
                }
                counts.insert(name.clone(), 0);
            }
            let n = counts.get_mut(name).expect("inserted");
            let fresh = !batch.contains_key(&(name.clone(), step));
            if fresh && *n >= MAX_METRIC_POINTS as i64 {
                continue;
            }
            if fresh {
                *n += 1;
            }
            batch.insert((name.clone(), step), (value, p.at));
        }
    }
    if batch.is_empty() {
        return Ok(());
    }
    let (mut names, mut steps, mut values, mut ats) = (vec![], vec![], vec![], vec![]);
    for ((name, step), (value, at)) in batch {
        names.push(name);
        steps.push(step);
        values.push(value);
        ats.push(at);
    }
    sqlx::query(
        "INSERT INTO job_metrics(job_id, name, step, value, at)
         SELECT $1, n, s, v, a FROM unnest($2::text[], $3::bigint[], $4::float8[], $5::timestamptz[]) AS t(n, s, v, a)
         ON CONFLICT (job_id, name, step) DO UPDATE SET value = excluded.value, at = excluded.at",
    )
    .bind(job)
    .bind(&names)
    .bind(&steps)
    .bind(&values)
    .bind(&ats)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// Every point of the given jobs' metrics (optionally of one name), in step order.
async fn series_of(
    s: &AppState,
    jobs: &[Uuid],
    name: Option<&str>,
) -> Result<HashMap<Uuid, BTreeMap<String, Vec<(u64, f64)>>>, AppError> {
    let rows = sqlx::query(
        "SELECT job_id, name, step, value FROM job_metrics
         WHERE job_id = ANY($1) AND ($2::text IS NULL OR name = $2) ORDER BY job_id, name, step",
    )
    .bind(jobs)
    .bind(name)
    .fetch_all(&s.pool)
    .await?;
    let mut out: HashMap<Uuid, BTreeMap<String, Vec<(u64, f64)>>> = HashMap::new();
    for r in rows {
        out.entry(r.get(0))
            .or_default()
            .entry(r.get(1))
            .or_default()
            .push((r.get::<i64, _>(2).max(0) as u64, r.get(3)));
    }
    Ok(out)
}

/// At most `max` points of a series in step order, evenly spread, first and last kept.
pub(crate) fn thin(points: &[(u64, f64)], max: usize) -> Vec<(u64, f64)> {
    if points.len() <= max || max < 2 {
        return points.to_vec();
    }
    let last = points.len() - 1;
    (0..max).map(|i| points[i * last / (max - 1)]).collect()
}

/// A job's metrics: its own, or for a split job (a sweep, batch or DISTRIBUTED job) every
/// trial's, item's or partition's.
pub async fn metrics(
    State(s): State<Arc<AppState>>,
    user: UserAuth,
    Path(id): Path<Uuid>,
) -> ApiResult<JobMetrics> {
    let r = sqlx::query("SELECT room_id, kind, name, state, partition FROM jobs WHERE id = $1")
        .bind(id)
        .fetch_optional(&s.pool)
        .await?
        .ok_or_else(|| AppError::not_found("job not found"))?;
    crate::routes::jobs::room_role(&s, r.get(0), &user).await?;
    let runs: Vec<(Uuid, String, String, Option<i32>)> = if JobKind::parse(&r.get::<String, _>(1))
        == Some(JobKind::Group)
    {
        sqlx::query(
                "SELECT id, name, state, partition FROM jobs WHERE parent_id = $1 AND kind = 'partition' ORDER BY partition",
            )
            .bind(id)
            .fetch_all(&s.pool)
            .await?
            .into_iter()
            .map(|c| (c.get(0), c.get(1), c.get(2), c.get(3)))
            .collect()
    } else {
        vec![(id, r.get(2), r.get(3), r.get(4))]
    };
    let ids: Vec<Uuid> = runs.iter().map(|r| r.0).collect();
    let mut all = series_of(&s, &ids, None).await?;
    Ok(Json(JobMetrics {
        runs: runs
            .into_iter()
            .map(|(job, name, state, partition)| RunMetrics {
                job_id: JobId(job),
                name,
                state: JobState::parse(&state).unwrap_or(JobState::Failed),
                partition: partition.map(|p| p.max(0) as u32),
                series: all
                    .remove(&job)
                    .unwrap_or_default()
                    .into_iter()
                    .map(|(k, v)| (k, thin(&v, MAX_SERIES_POINTS)))
                    .collect(),
            })
            .collect(),
    }))
}

/// Apply every running sweep's `stop_early` rule once. Returns the trials it stopped.
pub(crate) async fn stop_weak_trials(s: &AppState) -> anyhow::Result<usize> {
    let sweeps: Vec<(Uuid, serde_json::Value)> = sqlx::query(
        "SELECT id, spec FROM jobs WHERE kind = 'group' AND state = 'RUNNING'
           AND spec #> '{plan,stop_early}' IS NOT NULL AND jsonb_typeof(spec #> '{plan,stop_early}') = 'object'",
    )
    .fetch_all(&s.pool)
    .await?
    .into_iter()
    .map(|r| (r.get(0), r.get(1)))
    .collect();
    let mut stopped = 0;
    for (group, spec) in sweeps {
        let Ok(spec) = serde_json::from_value::<JobSpec>(spec) else {
            continue;
        };
        let Some(JobPlan::Sweep {
            stop_early: Some(rule),
            ..
        }) = &spec.plan
        else {
            continue;
        };
        let trials: Vec<(Uuid, String)> =
            sqlx::query("SELECT id, state FROM jobs WHERE parent_id = $1 AND kind = 'partition'")
                .bind(group)
                .fetch_all(&s.pool)
                .await?
                .into_iter()
                .map(|r| (r.get(0), r.get(1)))
                .collect();
        let ids: Vec<Uuid> = trials.iter().map(|t| t.0).collect();
        let mut all = series_of(s, &ids, Some(&rule.metric))
            .await
            .map_err(|e| anyhow::anyhow!("{:?}", e.body))?;
        // Each trial: its job, whether it still runs, and its (step, value) points.
        type Curve = (Uuid, bool, Vec<(u64, f64)>);
        let curves: Vec<Curve> = trials
            .iter()
            .map(|(id, state)| {
                let running = matches!(state.as_str(), "SCHEDULED" | "RUNNING" | "CHECKPOINTING");
                let points = all
                    .remove(id)
                    .and_then(|mut m| m.remove(&rule.metric))
                    .unwrap_or_default();
                (*id, running, points)
            })
            .collect();
        for (i, (id, running, points)) in curves.iter().enumerate() {
            if !running {
                continue;
            }
            let others: Vec<&[(u64, f64)]> = curves
                .iter()
                .enumerate()
                .filter(|(j, _)| *j != i)
                .map(|(_, c)| c.2.as_slice())
                .collect();
            let Some(decision) = nc_core::experiment::should_stop(rule, points, &others) else {
                continue;
            };
            if stop_trial(s, *id, &decision.reason(rule)).await? {
                stopped += 1;
            }
        }
    }
    Ok(stopped)
}

/// Cancel a running trial with the early-stop reason; its computer is told at once.
async fn stop_trial(s: &AppState, job: Uuid, why: &str) -> anyhow::Result<bool> {
    let mut tx = s.pool.begin().await?;
    let Some(r) = sqlx::query(
        "SELECT lease_holder, current_epoch FROM jobs
         WHERE id = $1 AND state IN ('SCHEDULED','RUNNING','CHECKPOINTING') FOR UPDATE",
    )
    .bind(job)
    .fetch_optional(&mut *tx)
    .await?
    else {
        return Ok(false);
    };
    let (holder, epoch): (Option<Uuid>, i64) = (r.get(0), r.get(1));
    sqlx::query(
        "UPDATE jobs SET state = 'CANCELLED', error = $2, lease_holder = NULL, lease_expires_at = NULL,
                finished_at = now(), updated_at = now() WHERE id = $1",
    )
    .bind(job)
    .bind(why)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "UPDATE job_executions SET state = 'CANCELLED', ended_at = now(), reason = 'stopped early'
         WHERE job_id = $1 AND epoch = $2 AND state IN ('GRANTED','RUNNING')",
    )
    .bind(job)
    .bind(epoch)
    .execute(&mut *tx)
    .await?;
    let wake = crate::routes::migration::abandon_for_job(&mut tx, job, "trial stopped early")
        .await
        .map_err(|e| anyhow::anyhow!("{:?}", e.body))?;
    audit::append_tx(
        &mut tx,
        Event {
            actor_account: None,
            actor_device: None,
            action: "job.stopped_early",
            target: Some(format!("job:{job}")),
            detail: serde_json::json!({ "reason": why }),
        },
    )
    .await?;
    tx.commit().await?;
    tracing::info!(%job, "{why}");
    for d in holder.map(DeviceId).into_iter().chain(wake) {
        s.notifier.wake(d);
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn thinning_keeps_the_ends_and_spreads_the_rest() {
        let points: Vec<(u64, f64)> = (0..1000).map(|i| (i, i as f64)).collect();
        let t = thin(&points, 5);
        assert_eq!(
            t.iter().map(|p| p.0).collect::<Vec<_>>(),
            [0, 249, 499, 749, 999]
        );
        assert_eq!(thin(&points[..3], 5).len(), 3);
    }
}
