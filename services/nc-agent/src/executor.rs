//! Remote execution on this device (Phase 3).
//!
//! Flow per grant: local admission (owner policy, health, ledger) → `start` (CAS on epoch)
//! → hardened container → lease renewals with a local monotonic deadline → `complete`.
//!
//! Fencing, three ways (ADR-0007):
//! 1. a renewal answered `409 STALE_EPOCH` stops the container;
//! 2. the long-poll `valid` set no longer lists the execution → stop;
//! 3. no successful renewal before `deadline = last_ok + L − margin` → stop (self-fencing
//!    while partitioned from the control plane).

use crate::control::{self, ControlError};
use crate::state::Shared;
use chrono::Utc;
use nc_api::control::{
    Assignment, AssignmentsResponse, CompleteRequest, ExecutionRef, JobProgress, RejectRequest,
    RenewRequest, RenewResponse,
};
use nc_core::health::Severity;
use nc_core::{Epoch, JobId};
use nc_executor::{EngineInfo, Sandbox, SandboxSpec, TaskEvent, WorkloadEvent};
use nc_resources::CapacityInputs;
use parking_lot::Mutex;
use serde::Serialize;
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio_util::sync::CancellationToken;

/// Safety margin subtracted from the lease TTL for the local deadline.
const LEASE_MARGIN: Duration = Duration::from_secs(5);
const MAX_RESULT_BYTES: u64 = 1 << 20;
/// Images probed at startup for the "cached images" heartbeat field.
const STANDARD_IMAGES: &[&str] = &["ncompute/worker-python:3.12-cpu"];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StopReason {
    /// The control plane no longer considers this execution current. Do not report.
    Fenced,
    /// This device stopped the work (emergency stop, owner revocation, critical health).
    Local,
}

#[derive(Debug)]
struct Task {
    epoch: Epoch,
    name: String,
    image: String,
    container_id: Option<String>,
    started: Instant,
    started_at: chrono::DateTime<Utc>,
    progress: Option<JobProgress>,
    pending_logs: VecDeque<String>,
    stop: CancellationToken,
    stop_reason: Option<(StopReason, String)>,
}

#[derive(Debug, Clone, Serialize)]
pub struct TaskView {
    pub job_id: JobId,
    pub epoch: Epoch,
    pub name: String,
    pub image: String,
    pub container_id: Option<String>,
    pub running_for_s: u64,
    pub started_at: chrono::DateTime<Utc>,
    pub progress: Option<JobProgress>,
}

pub struct Executor {
    pub sandbox: Option<Sandbox>,
    pub engine: Option<EngineInfo>,
    pub unavailable_reason: Option<String>,
    tasks: Mutex<HashMap<JobId, Task>>,
    known_images: Mutex<HashSet<String>>,
    work_root: PathBuf,
    /// Owner label for containers (device fingerprint).
    owner: String,
}

impl Executor {
    pub async fn init(data_dir: &std::path::Path, owner: String) -> Self {
        let work_root = data_dir.join("work");
        let (sandbox, engine, reason) = match Sandbox::connect().await {
            Ok(s) => match s.info().await {
                Ok(i) => (Some(s), Some(i), None),
                Err(e) => (None, None, Some(e.to_string())),
            },
            Err(e) => (None, None, Some(e.to_string())),
        };
        let mut known = HashSet::new();
        if let Some(s) = &sandbox {
            for img in STANDARD_IMAGES {
                if s.has_image(img).await {
                    known.insert((*img).to_string());
                }
            }
            // Crash recovery: after a restart we cannot prove any old lease is still ours,
            // so every container we previously created is stopped (its job is re-placed by
            // the control plane after lease expiry; no output from it is ever committed).
            if let Ok(old) = s.list_managed(&owner).await {
                for c in old {
                    tracing::warn!(container = %c.id, job = ?c.job_id, "removing sandbox left from a previous run");
                    let _ = s.remove(&c.id).await;
                }
            }
            let _ = std::fs::remove_dir_all(&work_root);
        }
        if let Some(r) = &reason {
            tracing::warn!(reason = %r, "sandbox unavailable: this device will reject remote work");
        }
        Self {
            sandbox,
            engine,
            unavailable_reason: reason,
            tasks: Mutex::new(HashMap::new()),
            known_images: Mutex::new(known),
            work_root,
            owner,
        }
    }

    pub fn available(&self) -> bool {
        self.sandbox.is_some()
    }

    pub fn cached_images(&self) -> Vec<String> {
        self.known_images.lock().iter().cloned().collect()
    }

    pub fn views(&self) -> Vec<TaskView> {
        self.tasks
            .lock()
            .iter()
            .map(|(id, t)| TaskView {
                job_id: *id,
                epoch: t.epoch,
                name: t.name.clone(),
                image: t.image.clone(),
                container_id: t.container_id.clone(),
                running_for_s: t.started.elapsed().as_secs(),
                started_at: t.started_at,
                progress: t.progress.clone(),
            })
            .collect()
    }

    pub fn running_count(&self) -> usize {
        self.tasks.lock().len()
    }

    fn stop(&self, job: JobId, why: StopReason, msg: &str) -> bool {
        let mut tasks = self.tasks.lock();
        let Some(t) = tasks.get_mut(&job) else {
            return false;
        };
        if t.stop_reason.is_none() {
            t.stop_reason = Some((why, msg.to_string()));
        }
        t.stop.cancel();
        true
    }

    /// Stop every task (emergency stop / critical health). Returns how many were stopped.
    pub fn stop_all_local(&self, msg: &str) -> u32 {
        let ids: Vec<JobId> = self.tasks.lock().keys().copied().collect();
        ids.into_iter()
            .filter(|j| self.stop(*j, StopReason::Local, msg))
            .count() as u32
    }

    /// Stop the tasks behind specific reservations (owner revocation path).
    pub fn stop_jobs_local(&self, jobs: &[JobId], msg: &str) {
        for j in jobs {
            self.stop(*j, StopReason::Local, msg);
        }
    }
}

/// Long-poll loop: fetch grants, fence stale executions, launch new ones.
pub async fn assignment_loop(s: Shared, cancel: CancellationToken) {
    let http = reqwest::Client::builder()
        .timeout(Duration::from_secs(40))
        .user_agent(concat!("nc-agent/", env!("CARGO_PKG_VERSION")))
        .build()
        .unwrap_or_default();
    loop {
        if cancel.is_cancelled() {
            break;
        }
        let poll = async {
            let (base, id, token) = control::device_ctx(&s, &http).await?;
            let r = http
                .get(format!("{base}/v1/devices/{id}/assignments?wait=20"))
                .bearer_auth(token)
                .send()
                .await?;
            control::decode::<AssignmentsResponse>(r).await
        };
        let resp = tokio::select! {
            _ = cancel.cancelled() => break,
            r = poll => r,
        };
        let resp = match resp {
            Ok(r) => r,
            Err(ControlError::NotSignedIn) => {
                tokio::time::sleep(Duration::from_secs(2)).await;
                continue;
            }
            Err(e) => {
                tracing::debug!(error = %e, "assignment poll failed");
                tokio::time::sleep(Duration::from_secs(2)).await;
                continue;
            }
        };
        // Fence anything we run that the control plane no longer lists as valid.
        let valid: HashSet<ExecutionRef> = resp.valid.iter().copied().collect();
        let local: Vec<(JobId, Epoch)> = s
            .executor
            .tasks
            .lock()
            .iter()
            .map(|(j, t)| (*j, t.epoch))
            .collect();
        for (job, epoch) in local {
            if !valid.contains(&ExecutionRef { job_id: job, epoch }) {
                tracing::warn!(%job, %epoch, "execution no longer valid (cancelled or lease lost): stopping");
                s.executor
                    .stop(job, StopReason::Fenced, "fenced by control plane");
            }
        }
        for a in resp.assignments {
            if s.executor.tasks.lock().contains_key(&a.job_id) {
                continue;
            }
            let s2 = s.clone();
            tokio::spawn(async move { run_assignment(s2, a).await });
        }
    }
}

async fn post_json<B: Serialize, T: serde::de::DeserializeOwned>(
    s: &Shared,
    http: &reqwest::Client,
    path: &str,
    body: &B,
) -> Result<T, ControlError> {
    let (base, _, token) = control::device_ctx(s, http).await?;
    let r = http
        .post(format!("{base}{path}"))
        .bearer_auth(token)
        .json(body)
        .send()
        .await?;
    control::decode(r).await
}

/// Local admission. Returns a human-readable refusal, if any.
fn admit(s: &Shared, a: &Assignment) -> Result<nc_resources::Reservation, String> {
    if !s.executor.available() {
        return Err(format!(
            "sandbox unavailable: {}",
            s.executor
                .unavailable_reason
                .as_deref()
                .unwrap_or("docker not reachable")
        ));
    }
    a.spec.validate()?;
    let policy = s.policy.read().clone();
    if !policy.enabled {
        return Err("owner has sharing disabled".into());
    }
    if !policy
        .availability
        .is_open(chrono::Local::now().naive_local())
    {
        return Err("outside the owner's availability window".into());
    }
    if !policy.workloads.image_allowed(&a.spec.image) {
        return Err(format!("image {} not allowed by owner", a.spec.image));
    }
    if a.spec.network && !policy.workloads.allow_network {
        return Err("owner does not allow network access".into());
    }
    if a.spec.requires_gpu() && !policy.workloads.allow_gpu {
        return Err("owner does not allow GPU workloads".into());
    }
    let live = s.live.read();
    let l = live.as_ref().ok_or("no telemetry yet")?;
    let adm = &l.health.admission;
    if !adm.allow_new_work {
        return Err(format!(
            "hardware health {} blocks new work",
            l.health.overall
        ));
    }
    if adm.only_checkpointable {
        let short = match (adm.max_new_job_minutes, a.spec.estimate.reference_runtime_s) {
            (Some(max), Some(est)) => est <= u64::from(max) * 60,
            _ => false,
        };
        if !a.spec.checkpoint.adapter.is_migratable() && !short {
            return Err("health admits only checkpointable or short jobs right now".into());
        }
    }
    let inv = s.inventory.read();
    let util = s.utilization.read();
    s.ledger
        .lock()
        .reserve(
            CapacityInputs {
                inventory: &inv,
                sample: Some(&l.sample),
                policy: &policy,
                admission: adm,
                utilized: &util,
            },
            a.job_id,
            a.epoch,
            a.spec.resources.clone(),
            Utc::now(),
            None,
        )
        .map_err(|e| e.to_string())
}

async fn run_assignment(s: Shared, a: Assignment) {
    let http = control::client(&s);
    let job = a.job_id;
    let path = |op: &str| format!("/v1/executions/{}/{}/{op}", a.job_id, a.epoch.0);

    let reservation = match admit(&s, &a) {
        Ok(r) => r,
        Err(why) => {
            tracing::info!(%job, reason = %why, "rejecting assignment");
            let _ =
                s.db.audit(
                    "exec.reject",
                    serde_json::json!({ "job": job, "epoch": a.epoch, "reason": why }),
                )
                .await;
            let _: Result<serde_json::Value, _> =
                post_json(&s, &http, &path("reject"), &RejectRequest { reason: why }).await;
            return;
        }
    };
    let stop = CancellationToken::new();
    s.executor.tasks.lock().insert(
        job,
        Task {
            epoch: a.epoch,
            name: a.spec.name.clone(),
            image: a.spec.image.clone(),
            container_id: None,
            started: Instant::now(),
            started_at: Utc::now(),
            progress: None,
            pending_logs: VecDeque::new(),
            stop: stop.clone(),
            stop_reason: None,
        },
    );
    let outcome = execute(&s, &http, &a, stop).await;
    let reason = s
        .executor
        .tasks
        .lock()
        .remove(&job)
        .and_then(|t| t.stop_reason);
    s.ledger.lock().release(reservation.id);
    let ws = s
        .executor
        .work_root
        .join(format!("{}-e{}", a.job_id, a.epoch.0));
    let _ = std::fs::remove_dir_all(&ws);

    match (reason, outcome) {
        (Some((StopReason::Fenced, msg)), _) => {
            tracing::warn!(%job, "execution fenced ({msg}); no result reported");
            let _ =
                s.db.audit(
                    "exec.fenced",
                    serde_json::json!({ "job": job, "epoch": a.epoch, "reason": msg }),
                )
                .await;
        }
        (Some((StopReason::Local, msg)), _) => {
            let _ =
                s.db.audit(
                    "exec.stopped_locally",
                    serde_json::json!({ "job": job, "epoch": a.epoch, "reason": msg }),
                )
                .await;
            let _: Result<serde_json::Value, _> =
                post_json(&s, &http, &path("reject"), &RejectRequest { reason: msg }).await;
        }
        (None, Ok(done)) => {
            let r: Result<serde_json::Value, _> =
                post_json(&s, &http, &path("complete"), &done).await;
            if let Err(e) = r {
                tracing::warn!(%job, error = %e, "completion not accepted (fenced or unreachable)");
            }
        }
        (None, Err(e)) => {
            let done = CompleteRequest {
                exit_code: -1,
                oom_killed: false,
                error: Some(format!("sandbox error: {e}")),
                result: None,
                log_lines: vec![],
                duration_ms: 0,
            };
            let _: Result<serde_json::Value, _> =
                post_json(&s, &http, &path("complete"), &done).await;
        }
    }
}

async fn execute(
    s: &Shared,
    http: &reqwest::Client,
    a: &Assignment,
    stop: CancellationToken,
) -> Result<CompleteRequest, String> {
    let job = a.job_id;
    let path = |op: &str| format!("/v1/executions/{}/{}/{op}", a.job_id, a.epoch.0);
    let sandbox = s.executor.sandbox.clone().ok_or("sandbox unavailable")?;

    // 0. Workspace (inputs + control dir for the in-sandbox lease file).
    let ws = s
        .executor
        .work_root
        .join(format!("{}-e{}", a.job_id, a.epoch.0));
    nc_executor::prepare_workspace(&ws).map_err(|e| e.to_string())?;
    for (rel, content) in &a.spec.inline_files {
        let p = ws.join("in").join(rel);
        if let Some(parent) = p.parent() {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        std::fs::write(&p, content).map_err(|e| e.to_string())?;
    }

    // 1. Take ownership (CAS). A 409 means someone else owns this epoch now.
    let lease: RenewResponse =
        match post_json(s, http, &path("start"), &serde_json::json!({})).await {
            Ok(r) => r,
            Err(e) => {
                s.executor
                    .stop(job, StopReason::Fenced, &format!("start refused: {e}"));
                return Err(e.to_string());
            }
        };
    let first_deadline =
        Instant::now() + Duration::from_millis(lease.lease_ttl_ms).saturating_sub(LEASE_MARGIN);
    write_lease_file(&ws, first_deadline, a.epoch);
    let deadline = Arc::new(Mutex::new(first_deadline));

    // 2. Lease renewals + local deadline watchdog.
    let renew = {
        let (s, http, a, stop, deadline, ws) = (
            s.clone(),
            http.clone(),
            a.clone(),
            stop.clone(),
            deadline.clone(),
            ws.clone(),
        );
        tokio::spawn(async move {
            let every = Duration::from_millis((lease.lease_ttl_ms / 3).clamp(2000, 10_000));
            let mut last_attempt = Instant::now();
            loop {
                tokio::select! {
                    _ = stop.cancelled() => break,
                    _ = tokio::time::sleep(Duration::from_millis(500)) => {}
                }
                if Instant::now() >= *deadline.lock() {
                    s.notify(
                        Severity::Warning,
                        format!(
                            "job {}: lease could not be renewed; stopping (self-fencing)",
                            a.job_id
                        ),
                    );
                    s.executor.stop(
                        a.job_id,
                        StopReason::Fenced,
                        "lease deadline passed without renewal",
                    );
                    break;
                }
                if last_attempt.elapsed() < every {
                    continue;
                }
                last_attempt = Instant::now();
                let (progress, logs) = {
                    let mut t = s.executor.tasks.lock();
                    match t.get_mut(&a.job_id) {
                        Some(task) => (
                            task.progress.clone(),
                            task.pending_logs.drain(..).take(100).collect::<Vec<_>>(),
                        ),
                        None => break,
                    }
                };
                let sent = Instant::now();
                match post_json::<_, RenewResponse>(
                    &s,
                    &http,
                    &format!("/v1/executions/{}/{}/renew", a.job_id, a.epoch.0),
                    &RenewRequest {
                        progress,
                        log_lines: logs,
                    },
                )
                .await
                {
                    Ok(r) => {
                        let d = sent
                            + Duration::from_millis(r.lease_ttl_ms).saturating_sub(LEASE_MARGIN);
                        *deadline.lock() = d;
                        write_lease_file(&ws, d, a.epoch);
                    }
                    Err(ControlError::Api { status: 409, .. }) => {
                        s.executor.stop(
                            a.job_id,
                            StopReason::Fenced,
                            "lease renewal refused (stale epoch)",
                        );
                        break;
                    }
                    Err(e) => {
                        tracing::debug!(job = %a.job_id, error = %e, "lease renewal failed; retrying")
                    }
                }
            }
        })
    };

    // 3. Image + launch.
    if !sandbox.has_image(&a.spec.image).await {
        tracing::info!(image = %a.spec.image, "pulling allow-listed image");
        tokio::select! {
            _ = stop.cancelled() => { renew.abort(); return Err("stopped while pulling image".into()); }
            r = sandbox.pull(&a.spec.image) => r.map_err(|e| e.to_string())?,
        }
    }
    s.executor.known_images.lock().insert(a.spec.image.clone());
    let gpu_uuid = a.gpu_index.and_then(|i| {
        s.inventory
            .read()
            .gpus
            .iter()
            .find(|g| g.index == i)
            .map(|g| g.uuid.clone())
    });
    let mut args = a.spec.command.clone();
    if args.is_empty() {
        args.push("/nc/in/main.py".into());
    }
    let spec = SandboxSpec {
        name: format!("nc-{}-e{}", a.job_id, a.epoch.0),
        image: a.spec.image.clone(),
        args,
        env: a.spec.env.clone(),
        job_id: a.job_id.to_string(),
        epoch: a.epoch.0,
        cpu_millicores: a.spec.resources.cpu_millicores,
        memory_bytes: a.spec.resources.memory_bytes,
        pids_limit: 256,
        gpu_uuid,
        network: a.spec.network,
        workspace: ws.clone(),
        owner: s.executor.owner.clone(),
    };
    let t0 = Instant::now();
    let mut task = match sandbox.launch(&spec).await {
        Ok(t) => t,
        Err(e) => {
            renew.abort();
            return Err(e.to_string());
        }
    };
    let cid = task.container_id.clone();
    if let Some(t) = s.executor.tasks.lock().get_mut(&a.job_id) {
        t.container_id = Some(cid.clone());
    }
    let _ = s.db.audit("exec.start", serde_json::json!({ "job": a.job_id, "epoch": a.epoch, "container": cid, "image": a.spec.image })).await;

    // 4. Events until exit, or stop on fencing/local stop.
    let mut logs_tail: VecDeque<String> = VecDeque::new();
    let exit = loop {
        tokio::select! {
            ev = task.events.recv() => match ev {
                Some(ev) => record(s, a.job_id, ev, &mut logs_tail),
                None => break sandbox.wait(&cid).await.map_err(|e| e.to_string())?,
            },
            _ = stop.cancelled() => {
                let _ = sandbox.stop(&cid, 5).await;
                break sandbox.wait(&cid).await.map_err(|e| e.to_string())?;
            }
        }
    };
    renew.abort();
    // The in-sandbox supervisor may have stopped the workload at the lease deadline just
    // before our own watchdog fired: that exit is a fence, not a workload failure.
    if Instant::now() >= *deadline.lock() {
        s.notify(
            Severity::Warning,
            format!(
                "job {}: lease could not be renewed; workload stopped (self-fencing)",
                a.job_id
            ),
        );
        s.executor.stop(
            a.job_id,
            StopReason::Fenced,
            "lease deadline passed without renewal",
        );
    }
    let result = read_result(&ws);
    let _ = sandbox.remove(&cid).await;
    let pending: Vec<String> = s
        .executor
        .tasks
        .lock()
        .get_mut(&a.job_id)
        .map(|t| t.pending_logs.drain(..).collect())
        .unwrap_or_default();
    Ok(CompleteRequest {
        exit_code: exit.exit_code,
        oom_killed: exit.oom_killed,
        error: exit.error,
        result,
        log_lines: pending.into_iter().rev().take(100).rev().collect(),
        duration_ms: t0.elapsed().as_millis() as u64,
    })
}

fn record(s: &Shared, job: JobId, ev: TaskEvent, tail: &mut VecDeque<String>) {
    let mut tasks = s.executor.tasks.lock();
    let Some(t) = tasks.get_mut(&job) else { return };
    let line = match ev {
        TaskEvent::Workload(WorkloadEvent::Progress {
            fraction,
            step,
            message,
        }) => {
            t.progress = Some(JobProgress {
                fraction,
                step,
                message,
                at: Utc::now(),
            });
            None
        }
        TaskEvent::Workload(WorkloadEvent::Log { message }) => Some(message),
        TaskEvent::Workload(other) => Some(format!(
            "[event] {}",
            serde_json::to_string(&other).unwrap_or_default()
        )),
        TaskEvent::Output { stderr, line } => Some(if stderr {
            format!("[stderr] {line}")
        } else {
            line
        }),
        TaskEvent::Malformed { line } => Some(format!("[malformed protocol line] {line}")),
    };
    if let Some(l) = line {
        t.pending_logs.push_back(l.clone());
        while t.pending_logs.len() > 500 {
            t.pending_logs.pop_front();
        }
        tail.push_back(l);
        while tail.len() > 200 {
            tail.pop_front();
        }
    }
}

/// Publish the lease deadline to the in-sandbox supervisor (`/nc/control/lease.json`),
/// atomically (write temp + rename) so the supervisor never reads a partial file.
fn write_lease_file(ws: &std::path::Path, deadline: Instant, epoch: Epoch) {
    let remaining = deadline
        .saturating_duration_since(Instant::now())
        .as_secs_f64();
    let unix_now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0);
    let body = serde_json::json!({ "deadline_unix": unix_now + remaining, "epoch": epoch.0 });
    let dir = ws.join("control");
    let tmp = dir.join("lease.json.tmp");
    if std::fs::write(&tmp, body.to_string()).is_ok() {
        let _ = std::fs::rename(&tmp, dir.join("lease.json"));
    }
}

/// Read `/nc/out/result.json` (bounded size, must be valid JSON).
fn read_result(ws: &std::path::Path) -> Option<serde_json::Value> {
    let p = ws.join("out").join("result.json");
    let meta = std::fs::metadata(&p).ok()?;
    if !meta.is_file() || meta.len() > MAX_RESULT_BYTES {
        return None;
    }
    serde_json::from_slice(&std::fs::read(&p).ok()?).ok()
}

/// Periodically sample container usage into the `utilized` capacity layer.
pub async fn usage_loop(s: Shared, cancel: CancellationToken) {
    loop {
        tokio::select! {
            _ = cancel.cancelled() => break,
            _ = tokio::time::sleep(Duration::from_secs(10)) => {}
        }
        let Some(sb) = s.executor.sandbox.clone() else {
            continue;
        };
        let ids: Vec<String> = s
            .executor
            .tasks
            .lock()
            .values()
            .filter_map(|t| t.container_id.clone())
            .collect();
        let samples = futures::future::join_all(ids.iter().map(|id| sb.usage(id))).await;
        let (mut cpu, mut mem) = (0u64, 0u64);
        for u in samples.into_iter().flatten() {
            cpu += u.cpu_millicores;
            mem += u.memory_bytes;
        }
        let mut util = s.utilization.write();
        util.cpu_millicores = cpu;
        util.memory_bytes = mem;
    }
}
