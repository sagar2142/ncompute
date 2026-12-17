//! Pipelines: jobs that run after other jobs (`JobSpec::after`).
//!
//! - A job lists the jobs of its group it runs after. It waits (`waiting_reason`) until every
//!   one of them succeeded; the placement queue skips it meanwhile.
//! - When one of them fails or is cancelled, the job fails without running, and so do the
//!   jobs after it ([`sweep`]). The same holds for a job whose object input can no longer be
//!   published because its producer failed.
//! - When it starts, its agent fetches the results of the jobs it runs after ([`results`]) and
//!   writes them to `/nc/in/after/<job id>.json`.
//! - A pipeline submits several steps at once that name each other by key ([`submit`]).

use crate::AppState;
use crate::audit::{self, Event};
use crate::auth::{DeviceAuth, UserAuth};
use crate::error::{ApiResult, AppError};
use axum::Json;
use axum::extract::{Path, State};
use nc_api::control::{
    PipelineStepView, PipelineView, StepView, SubmitJobRequest, SubmitPipelineRequest,
};
use nc_core::JobId;
use nc_core::job::{JobSpec, JobState, MAX_AFTER, ObjectInput};
use sqlx::{Postgres, Row, Transaction};
use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;
use uuid::Uuid;

/// SQL: job `j` runs after a job that has not succeeded (yet). The placement queue skips it.
pub(crate) const UNFINISHED: &str = "EXISTS (SELECT 1 FROM jsonb_array_elements_text(CASE WHEN jsonb_typeof(j.spec->'after') = 'array' THEN j.spec->'after' ELSE '[]'::jsonb END) a(id)
     JOIN jobs d ON d.id = a.id::uuid WHERE d.state <> 'SUCCEEDED')";

/// Most steps one pipeline may have.
pub const MAX_STEPS: usize = 64;

/// The jobs a job runs after must be jobs of its group.
pub(crate) async fn validate(
    tx: &mut Transaction<'_, Postgres>,
    room: Uuid,
    spec: &JobSpec,
) -> Result<(), AppError> {
    if spec.after.is_empty() {
        return Ok(());
    }
    let ids: Vec<Uuid> = spec.after.iter().map(|j| j.0).collect();
    let count: i64 =
        sqlx::query_scalar("SELECT count(*) FROM jobs WHERE room_id = $1 AND id = ANY($2)")
            .bind(room)
            .bind(&ids)
            .fetch_one(&mut **tx)
            .await?;
    if count as usize != ids.len() {
        return Err(AppError::invalid(
            "A job can run only after jobs of the same group.",
        ));
    }
    Ok(())
}

/// Why the job still waits for the jobs it runs after, if it does. A failed or cancelled one
/// is left to [`sweep`], which fails the job.
pub(crate) async fn waiting(s: &AppState, spec: &JobSpec) -> Result<Option<String>, AppError> {
    if spec.after.is_empty() {
        return Ok(None);
    }
    let ids: Vec<Uuid> = spec.after.iter().map(|j| j.0).collect();
    let rows = sqlx::query("SELECT name, state FROM jobs WHERE id = ANY($1) AND state <> 'SUCCEEDED' ORDER BY created_at")
        .bind(&ids)
        .fetch_all(&s.pool)
        .await?;
    let names: Vec<String> = rows.iter().map(|r| r.get::<String, _>(0)).collect();
    Ok(match names.as_slice() {
        [] => None,
        [one] => Some(format!("Waiting for “{one}” to finish")),
        [first, rest @ ..] => Some(format!(
            "Waiting for “{first}” and {} more to finish",
            rest.len()
        )),
    })
}

/// Fail the waiting jobs that can no longer run: a job they run after failed or was
/// cancelled, or an object they need will never be published because its producer did.
/// Repeats so a whole chain fails in one pass. Returns how many jobs it failed.
pub(crate) async fn sweep(s: &AppState) -> anyhow::Result<usize> {
    let mut failed = 0;
    for _ in 0..16 {
        let mut tx = s.pool.begin().await?;
        let rows = sqlx::query(
            "WITH blocked AS (
               SELECT j.id, d.name, d.state FROM jobs j
               CROSS JOIN LATERAL jsonb_array_elements_text(CASE WHEN jsonb_typeof(j.spec->'after') = 'array' THEN j.spec->'after' ELSE '[]'::jsonb END) a(id)
               JOIN jobs d ON d.id = a.id::uuid
               WHERE j.state = 'PENDING' AND d.state IN ('FAILED','CANCELLED')
               UNION ALL
               SELECT j.id, d.name, d.state FROM jobs j
               CROSS JOIN LATERAL jsonb_array_elements(CASE WHEN jsonb_typeof(j.spec->'objects') = 'array' THEN j.spec->'objects' ELSE '[]'::jsonb END) o(v)
               JOIN jobs d ON d.id = (o.v->>'scope')::uuid
               WHERE j.state = 'PENDING' AND d.state IN ('FAILED','CANCELLED')
                 AND NOT EXISTS (SELECT 1 FROM objects x WHERE x.scope_job = d.id AND x.name = o.v->>'name')
             )
             SELECT DISTINCT ON (id) id, name, state FROM blocked ORDER BY id LIMIT 200",
        )
        .fetch_all(&mut *tx)
        .await?;
        if rows.is_empty() {
            tx.rollback().await?;
            break;
        }
        for r in &rows {
            let (job, step, state): (Uuid, String, String) = (r.get(0), r.get(1), r.get(2));
            let why = format!(
                "Did not run: “{step}”, which it runs after, {}.",
                if state == "CANCELLED" {
                    "was cancelled"
                } else {
                    "failed"
                }
            );
            let n = sqlx::query(
                "UPDATE jobs SET state = 'FAILED', error = $2, waiting_reason = NULL,
                        finished_at = now(), updated_at = now() WHERE id = $1 AND state = 'PENDING'",
            )
            .bind(job)
            .bind(&why)
            .execute(&mut *tx)
            .await?
            .rows_affected();
            if n == 0 {
                continue;
            }
            failed += 1;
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
            tracing::info!(%job, "{why}");
        }
        tx.commit().await?;
    }
    Ok(failed)
}

/// The jobs before and after one job, for its view.
pub(crate) async fn steps(
    s: &AppState,
    id: Uuid,
    spec: &JobSpec,
) -> Result<(Vec<StepView>, Vec<StepView>), AppError> {
    let row = |r: sqlx::postgres::PgRow| StepView {
        id: JobId(r.get(0)),
        name: r.get(1),
        state: JobState::parse(&r.get::<String, _>(2)).unwrap_or(JobState::Failed),
    };
    let before = if spec.after.is_empty() {
        Vec::new()
    } else {
        let ids: Vec<Uuid> = spec.after.iter().map(|j| j.0).collect();
        sqlx::query("SELECT id, name, state FROM jobs WHERE id = ANY($1) ORDER BY created_at")
            .bind(&ids)
            .fetch_all(&s.pool)
            .await?
            .into_iter()
            .map(row)
            .collect()
    };
    let next = sqlx::query(
        "SELECT id, name, state FROM jobs WHERE room_id = (SELECT room_id FROM jobs WHERE id = $1)
           AND jsonb_typeof(spec->'after') = 'array' AND spec->'after' ? $2 AND parent_id IS NULL
         ORDER BY created_at LIMIT 50",
    )
    .bind(id)
    .bind(id.to_string())
    .fetch_all(&s.pool)
    .await?
    .into_iter()
    .map(row)
    .collect();
    Ok((before, next))
}

/// The results of the jobs an assigned job runs after, keyed by job ID, for its agent to
/// write to `/nc/in/after/<job id>.json`. Only its current executor (or migration
/// destination) may ask.
pub async fn results(
    State(s): State<Arc<AppState>>,
    dev: DeviceAuth,
    Path(job): Path<Uuid>,
) -> ApiResult<BTreeMap<String, serde_json::Value>> {
    let (room, spec) = crate::routes::jobs::execution_inputs(&s, job, dev.device_id).await?;
    if spec.after.is_empty() {
        return Ok(Json(BTreeMap::new()));
    }
    let ids: Vec<Uuid> = spec.after.iter().map(|j| j.0).collect();
    let rows = sqlx::query(
        "SELECT id, state, COALESCE(result, 'null'::jsonb) FROM jobs WHERE id = ANY($1) AND room_id = $2",
    )
    .bind(&ids)
    .bind(room)
    .fetch_all(&s.pool)
    .await?;
    let mut out = BTreeMap::new();
    for r in rows {
        if r.get::<String, _>(1) != "SUCCEEDED" {
            return Err(AppError::conflict(
                "a job this one runs after has not succeeded",
            ));
        }
        out.insert(r.get::<Uuid, _>(0).to_string(), r.get(2));
    }
    if out.len() != ids.len() {
        return Err(AppError::conflict("a job this one runs after is gone"));
    }
    Ok(Json(out))
}

fn valid_key(k: &str) -> bool {
    !k.is_empty()
        && k.len() <= 40
        && k.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"_-".contains(&b))
}

/// The environment variable naming the file with the result of step `key`.
fn after_env(key: &str) -> String {
    format!("NC_AFTER_{}", key.to_ascii_uppercase().replace('-', "_"))
}

/// Order the steps so each comes after the steps it runs after. `Err` names the problem.
pub(crate) fn order(steps: &[(String, Vec<String>)]) -> Result<Vec<usize>, String> {
    if steps.is_empty() {
        return Err("A pipeline needs at least one step.".into());
    }
    if steps.len() > MAX_STEPS {
        return Err(format!("A pipeline has at most {MAX_STEPS} steps."));
    }
    let mut index = HashMap::new();
    let mut names = HashMap::new();
    for (i, (key, _)) in steps.iter().enumerate() {
        if !valid_key(key) {
            return Err(format!(
                "Step key {key:?} must be 1–40 of a-z 0-9 _ - (lowercase)."
            ));
        }
        if index.insert(key.as_str(), i).is_some() {
            return Err(format!("Two steps are called {key:?}."));
        }
        // A step finds the result of another under this name.
        if let Some(other) = names.insert(after_env(key), key) {
            return Err(format!(
                "Steps {other:?} and {key:?} are too alike: both results would be {}.",
                after_env(key)
            ));
        }
    }
    let mut waits = vec![0usize; steps.len()];
    let mut then: Vec<Vec<usize>> = vec![Vec::new(); steps.len()];
    for (i, (key, after)) in steps.iter().enumerate() {
        let mut seen = std::collections::HashSet::new();
        for a in after {
            let Some(&j) = index.get(a.as_str()) else {
                return Err(format!(
                    "Step {key:?} runs after {a:?}, which is not a step."
                ));
            };
            if j == i {
                return Err(format!("Step {key:?} cannot run after itself."));
            }
            if seen.insert(j) {
                waits[i] += 1;
                then[j].push(i);
            }
        }
    }
    // Kahn's algorithm, keeping the given order among steps that are ready together.
    let mut ready: std::collections::VecDeque<usize> =
        (0..steps.len()).filter(|&i| waits[i] == 0).collect();
    let mut out = Vec::with_capacity(steps.len());
    while let Some(i) = ready.pop_front() {
        out.push(i);
        for &n in &then[i] {
            waits[n] -= 1;
            if waits[n] == 0 {
                ready.push_back(n);
            }
        }
    }
    if out.len() != steps.len() {
        let stuck: Vec<&str> = (0..steps.len())
            .filter(|&i| waits[i] > 0)
            .map(|i| steps[i].0.as_str())
            .collect();
        return Err(format!(
            "The steps {} wait for each other in a circle.",
            stuck.join(", ")
        ));
    }
    Ok(out)
}

/// A job ID that is the same for the same pipeline request and step, so a retried request
/// submits nothing twice.
fn step_id(request: Uuid, key: &str) -> Uuid {
    let mut h = blake3::Hasher::new_derive_key("ncompute pipeline step id v1");
    h.update(request.as_bytes());
    h.update(key.as_bytes());
    let mut bytes = [0u8; 16];
    bytes.copy_from_slice(&h.finalize().as_bytes()[..16]);
    uuid::Builder::from_random_bytes(bytes).into_uuid()
}

/// Submit a pipeline: every step as a job that runs after the steps it names. All steps are
/// checked before any is submitted; if one cannot be submitted, those already submitted are
/// cancelled.
pub async fn submit(
    State(s): State<Arc<AppState>>,
    user: UserAuth,
    Path(room): Path<Uuid>,
    Json(req): Json<SubmitPipelineRequest>,
) -> ApiResult<PipelineView> {
    let name = req.name.trim();
    if name.is_empty() || name.len() > 80 {
        return Err(AppError::invalid("A pipeline name is 1–80 characters."));
    }
    let shape: Vec<(String, Vec<String>)> = req
        .steps
        .iter()
        .map(|st| {
            let mut after = st.after.clone();
            after.extend(st.objects.iter().map(|o| o.step.clone()));
            (st.key.clone(), after)
        })
        .collect();
    let order = order(&shape).map_err(AppError::invalid)?;
    let request = req.request_id.unwrap_or_else(Uuid::now_v7);
    let ids: HashMap<&str, Uuid> = req
        .steps
        .iter()
        .map(|st| (st.key.as_str(), step_id(request, &st.key)))
        .collect();
    let role = crate::routes::jobs::room_role_for(&s, room, user.account_id).await?;
    let mut jobs: Vec<(usize, SubmitJobRequest)> = Vec::with_capacity(order.len());
    for &i in &order {
        let st = &req.steps[i];
        let mut spec = st.spec.clone();
        for a in &st.after {
            let id = JobId(ids[a.as_str()]);
            if !spec.after.contains(&id) {
                spec.after.push(id);
            }
        }
        for o in &st.objects {
            let id = JobId(ids[o.step.as_str()]);
            if !spec.after.contains(&id) {
                spec.after.push(id);
            }
            spec.objects.push(ObjectInput {
                scope: id,
                name: o.name.clone(),
            });
        }
        spec.env.insert("NC_PIPELINE".into(), name.to_owned());
        spec.env.insert("NC_STEP".into(), st.key.clone());
        for a in &st.after {
            spec.env.insert(
                after_env(a),
                format!("/nc/in/after/{}.json", ids[a.as_str()]),
            );
        }
        if spec.after.len() > MAX_AFTER {
            return Err(AppError::invalid(format!(
                "Step {:?} runs after more than {MAX_AFTER} steps.",
                st.key
            )));
        }
        spec.validate()
            .map_err(|e| AppError::invalid(format!("Step {:?}: {e}", st.key)))?;
        if spec.priority == nc_core::job::Priority::High && !role.can_manage() {
            return Err(AppError::forbidden(
                "Only the group's owner and admins can submit high-priority jobs.",
            ));
        }
        jobs.push((
            i,
            SubmitJobRequest {
                spec,
                submitter_device: req.submitter_device,
                files: st.files.clone(),
                request_id: Some(JobId(ids[st.key.as_str()])),
            },
        ));
    }
    let mut done: Vec<(usize, nc_api::control::JobView)> = Vec::with_capacity(jobs.len());
    for (i, job) in jobs {
        match crate::routes::jobs::submit_for(&s, user.account_id, room, job).await {
            Ok(v) => done.push((i, v)),
            Err(e) => {
                for (_, v) in &done {
                    if let Err(c) =
                        crate::routes::jobs::cancel_for(&s, user.account_id, v.id.0).await
                    {
                        tracing::warn!(job = %v.id, error = ?c.body, "could not cancel a step of a failed pipeline");
                    }
                }
                let key = &req.steps[i].key;
                return Err(AppError::new(
                    e.status,
                    &e.body.code,
                    format!("Step {key:?} could not be submitted: {}", e.body.message),
                ));
            }
        }
    }
    let mut steps = Vec::with_capacity(done.len());
    for (i, v) in done {
        // Its view as it is now, so the next steps of earlier ones are listed.
        let job = crate::routes::jobs::view(&s, v.id.0).await.unwrap_or(v);
        steps.push(PipelineStepView {
            key: req.steps[i].key.clone(),
            job,
        });
    }
    Ok(Json(PipelineView {
        name: name.to_owned(),
        steps,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shape(steps: &[(&str, &[&str])]) -> Vec<(String, Vec<String>)> {
        steps
            .iter()
            .map(|(k, a)| (k.to_string(), a.iter().map(|x| x.to_string()).collect()))
            .collect()
    }

    #[test]
    fn steps_are_ordered_after_the_steps_they_run_after() {
        let s = shape(&[
            ("eval", &["train"]),
            ("prep", &[]),
            ("train", &["prep", "prep"]),
        ]);
        assert_eq!(order(&s).unwrap(), vec![1, 2, 0]);
        let fan = shape(&[("a", &[]), ("b", &["a"]), ("c", &["a"]), ("d", &["b", "c"])]);
        assert_eq!(order(&fan).unwrap(), vec![0, 1, 2, 3]);
    }

    #[test]
    fn bad_pipelines_are_refused_with_the_reason() {
        let circle = shape(&[("a", &["c"]), ("b", &["a"]), ("c", &["b"]), ("d", &[])]);
        assert!(order(&circle).unwrap_err().contains("a, b, c"));
        assert!(
            order(&shape(&[("a", &["a"])]))
                .unwrap_err()
                .contains("itself")
        );
        assert!(
            order(&shape(&[("a", &["x"])]))
                .unwrap_err()
                .contains("not a step")
        );
        assert!(
            order(&shape(&[("a", &[]), ("a", &[])]))
                .unwrap_err()
                .contains("Two steps")
        );
        assert!(
            order(&shape(&[("a-b", &[]), ("a_b", &[])]))
                .unwrap_err()
                .contains("NC_AFTER_A_B"),
            "one environment variable for two results"
        );
        assert!(order(&shape(&[("Bad Key", &[])])).is_err());
        assert!(order(&[]).is_err());
    }

    #[test]
    fn a_retried_request_names_the_same_jobs() {
        let r = Uuid::now_v7();
        assert_eq!(step_id(r, "train"), step_id(r, "train"));
        assert_ne!(step_id(r, "train"), step_id(r, "prep"));
        assert_ne!(step_id(r, "train"), step_id(Uuid::now_v7(), "train"));
    }
}
