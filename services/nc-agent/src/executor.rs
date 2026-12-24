//! Remote execution, checkpoints, restore and migration on this device (Phases 3, 7, 8).
//!
//! One execution path, three entry modes:
//! - **Granted** (assignment): the lease is ours → `start` (CAS on epoch) → run. If the job
//!   was re-placed after a failure, restore from its latest checkpoint first.
//! - **Prepared** (migration destination, `PrepareRestore` command): no lease yet → pull
//!   the checkpoint peer-to-peer → verify → restore into a *held* sandbox → report ready →
//!   wait for `Resume` (sent only after the control plane moved ownership by epoch CAS).
//!
//! Fencing (ADR-0007/0011): a 409 on renew, absence from the long-poll `valid` set, or a
//! passed local deadline stops the sandbox; the in-sandbox supervisor enforces the same
//! deadline even if this agent dies.

use crate::control::{self, ControlError};
use crate::environments::{Content, acquire};
use crate::state::Shared;
use chrono::Utc;
use nc_api::control::{
    AssignmentsResponse, CheckpointRegistration, CheckpointView, CommandAck, CommandEnvelope,
    CompleteRequest, DeviceCommand, ExecutionRef, JobProgress, MetricPoint, RejectRequest,
    RenewRequest, RenewResponse, RestoreSource,
};
use nc_cas::CasError;
use nc_cas::files::{DirExt, open_root};
use nc_core::health::Severity;
use nc_core::job::{JobSpec, PYTORCH_CUDA_IMAGE, STANDARD_IMAGES};
use nc_core::{Epoch, JobId};
use nc_executor::{EngineInfo, Sandbox, SandboxSpec, TaskEvent, WorkloadEvent};
use nc_resources::CapacityInputs;
use parking_lot::Mutex;
use serde::Serialize;
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;
use tokio_util::task::AbortOnDropHandle;

/// Safety margin subtracted from the lease TTL for the local deadline.
const LEASE_MARGIN: Duration = Duration::from_secs(5);
/// How long a prepared (held) destination may wait for ownership.
const HOLD_LIMIT: Duration = Duration::from_secs(240);
/// Keep retrying a command acknowledgement this long (control-plane outage or restart).
const ACK_RETRY_FOR: Duration = Duration::from_secs(300);
const CHECKPOINT_TIMEOUT: Duration = Duration::from_secs(180);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StopReason {
    /// The control plane no longer considers this execution current. Do not report.
    Fenced,
    /// This device stopped the work for now (critical health, the owner lowered its sharing
    /// limits). The job goes elsewhere, or comes back once the condition passes.
    Local,
    /// This device stopped all of its work and stopped sharing for now (emergency stop, the
    /// app closing, the engine removed). The job may come back once it shares again.
    Paused,
}

#[derive(Debug, Clone)]
struct Saved {
    seq: u64,
    step: Option<u64>,
    state_digest: Option<String>,
    create_ms: u64,
}

#[derive(Debug)]
struct Task {
    epoch: Epoch,
    name: String,
    image: String,
    ws: PathBuf,
    container_id: Option<String>,
    started: Instant,
    started_at: chrono::DateTime<Utc>,
    progress: Option<JobProgress>,
    /// What happens before the program starts, for the job's page (files being copied).
    preparing: Option<String>,
    pending_logs: VecDeque<String>,
    /// Experiment tracking: metrics not yet sent, and the step the next one without a step gets.
    pending_metrics: VecDeque<MetricPoint>,
    next_metric_step: u64,
    stop: CancellationToken,
    stop_reason: Option<(StopReason, String)>,
    /// Migration destination waiting for ownership (exempt from `valid`-set fencing).
    held: bool,
    release: Option<oneshot::Sender<()>>,
    restored: Option<oneshot::Sender<(u64, Option<String>)>>,
    ckpt_waiters: HashMap<u64, oneshot::Sender<Saved>>,
    next_seq: u64,
    paused_seq: Option<u64>,
    checkpointing: bool,
    /// The workload announced its checkpoint handler (safe to signal).
    ckpt_ready: bool,
    /// The job's adapter supports checkpoint/restore.
    migratable: bool,
    /// Duration of the last checkpoint request until the workload saved (ms).
    last_ckpt_ms: Option<u64>,
    /// Pre-warmed destination: the workload reached `restore()` and waits.
    restore_waiting: Option<oneshot::Sender<()>>,
    /// Pre-warmed destination: hands it the checkpoint (`PrepareRestore` command id + source).
    prewarm_source: Option<oneshot::Sender<(i64, RestoreSource)>>,
    /// Command to fail if this never-owned execution ends in error (the latest one the
    /// migration is waiting on).
    fail_cmd: Option<i64>,
    /// Service jobs: the port the workload serves, and whether it was asked to stop and keep
    /// its files (its exit then counts as a success).
    service_port: Option<u16>,
    stopping: bool,
    /// A training that takes helpers: the port it listens on for them.
    team_port: Option<u16>,
}

impl Task {
    /// The host did not take this renewal: what it carried goes with the next one. (If only its
    /// answer was lost, some log lines appear twice; a metric's step is stored once.)
    fn unsent(&mut self, r: RenewRequest) {
        put_back(&mut self.pending_logs, r.log_lines, MAX_PENDING_LOGS);
        put_back(&mut self.pending_metrics, r.metrics, MAX_PENDING_METRICS);
    }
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
    pub held: bool,
    pub paused: bool,
}

pub struct Executor {
    /// The engine connection. Set at start (local Docker engine) or later, once the
    /// Ncompute engine is installed and running (ADR-0017); cleared if the engine stops.
    sandbox: parking_lot::RwLock<Option<Sandbox>>,
    engine: parking_lot::RwLock<Option<EngineInfo>>,
    unavailable_reason: parking_lot::RwLock<Option<String>>,
    tasks: Mutex<HashMap<JobId, Task>>,
    /// Granted jobs between the assignment poll and their entry in `tasks` (admission is
    /// async). Without it, the next poll would see the job in neither and start it twice,
    /// in the same work directory.
    starting: Mutex<HashSet<JobId>>,
    known_images: Mutex<HashSet<String>>,
    work_root: PathBuf,
    /// Label value of everything this agent creates in the engine (its device fingerprint).
    pub(crate) owner: String,
}

impl Executor {
    /// No engine yet: work is rejected until [`Executor::attach`].
    pub fn new(data_dir: &Path, owner: String, reason: &str) -> Self {
        Self {
            sandbox: parking_lot::RwLock::new(None),
            engine: parking_lot::RwLock::new(None),
            unavailable_reason: parking_lot::RwLock::new(Some(reason.to_string())),
            tasks: Mutex::new(HashMap::new()),
            starting: Mutex::new(HashSet::new()),
            known_images: Mutex::new(HashSet::new()),
            work_root: data_dir.join("work"),
            owner,
        }
    }

    /// The local Docker engine (Docker Desktop on Windows, Docker Engine on Linux).
    pub async fn init(data_dir: &Path, owner: String) -> Self {
        let e = Self::new(data_dir, owner, "starting");
        match Sandbox::connect().await {
            Ok(s) => e.attach(s).await,
            Err(err) => e.detach(&err.to_string()),
        }
        e
    }

    /// Use this engine from now on. Cleans up what a previous run left in it.
    pub async fn attach(&self, s: Sandbox) {
        let info = match s.info().await {
            Ok(i) => i,
            Err(e) => {
                self.detach(&e.to_string());
                return;
            }
        };
        // Crash recovery: after a restart we cannot prove any old lease is still ours,
        // so every container we previously created is removed. Their jobs are re-placed
        // after lease expiry (from their latest checkpoint); nothing from them commits.
        if let Ok(old) = s.list_managed(&self.owner).await {
            for c in old {
                tracing::warn!(container = %c.id, job = ?c.job_id, "removing sandbox left from a previous run");
                let _ = s.remove(&c.id).await;
            }
        }
        if let Ok(n) = s.remove_managed_networks(&self.owner).await
            && n > 0
        {
            tracing::warn!(
                networks = n,
                "removed job networks left from a previous run"
            );
        }
        // Empty the job folder but keep it: the Ncompute engine has it mounted.
        if self.tasks.lock().is_empty() {
            clear_dir(&self.work_root);
            self.discard_left(&s);
        }
        let _ = std::fs::create_dir_all(&self.work_root);
        *self.sandbox.write() = Some(s);
        self.look_for_images().await;
        tracing::info!(version = ?info.version, os = ?info.os_type, gpu_capable = info.gpu_capable, images = self.known_images.lock().len(), "sandbox engine ready");
        *self.engine.write() = Some(info);
        *self.unavailable_reason.write() = None;
    }

    /// Delete, in the background, the job folders that [`clear_dir`] could not: those of jobs
    /// that made folders of their own, on Linux (see [`discard`]).
    fn discard_left(&self, sandbox: &Sandbox) {
        let left: Vec<PathBuf> = std::fs::read_dir(&self.work_root)
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.path())
            .collect();
        if left.is_empty() {
            return;
        }
        let (sandbox, owner) = (sandbox.clone(), self.owner.clone());
        tokio::spawn(async move {
            // Any job environment does: only its `chmod` runs.
            let images = sandbox
                .images_named(&format!("{STANDARD_IMAGES}worker-"))
                .await;
            let Some(image) = images.unwrap_or_default().into_iter().next() else {
                tracing::warn!(
                    folders = left.len(),
                    "job folders of a previous run are left"
                );
                return;
            };
            for ws in left {
                discard(&sandbox, &owner, &image, &ws).await;
            }
        });
    }

    /// Which job environments the engine holds, for the host: it gives a job only to a computer
    /// that has the job's environment.
    pub async fn look_for_images(&self) {
        let Some(s) = self.sandbox() else { return };
        match s.images_named(STANDARD_IMAGES).await {
            Ok(found) => {
                let mut known = self.known_images.lock();
                known.retain(|i| !i.starts_with(STANDARD_IMAGES));
                known.extend(found);
            }
            Err(e) => tracing::debug!(error = %e, "could not list the engine's images"),
        }
    }

    /// The engine is gone (or not there yet): reject work, with this reason.
    pub fn detach(&self, reason: &str) {
        if self.sandbox.write().take().is_some() {
            tracing::warn!(%reason, "sandbox engine detached: this device rejects remote work");
        } else {
            tracing::warn!(%reason, "sandbox unavailable: this device will reject remote work");
        }
        *self.engine.write() = None;
        *self.unavailable_reason.write() = Some(reason.to_string());
    }

    pub fn sandbox(&self) -> Option<Sandbox> {
        self.sandbox.read().clone()
    }

    pub fn engine_info(&self) -> Option<EngineInfo> {
        self.engine.read().clone()
    }

    pub fn unavailable_reason(&self) -> Option<String> {
        self.unavailable_reason.read().clone()
    }

    /// The images the engine holds (standard ones, plus any a job used).
    pub fn mark_image(&self, image: &str) {
        self.known_images.lock().insert(image.to_string());
    }

    pub fn available(&self) -> bool {
        self.sandbox.read().is_some()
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
                held: t.held,
                paused: t.paused_seq.is_some(),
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

    /// Stop every task because this device stops sharing for now (emergency stop, the app
    /// closing, the engine removed). Returns how many were stopped.
    pub fn stop_all_local(&self, msg: &str) -> u32 {
        let mut stopped = 0;
        for task in self.tasks.lock().values_mut() {
            if task.stop_reason.is_none() {
                task.stop_reason = Some((StopReason::Paused, msg.to_owned()));
                stopped += 1;
            }
            task.stop.cancel();
        }
        stopped
    }

    /// Some task here is being stopped: its resources are freed once its container is gone.
    fn stopping(&self) -> bool {
        self.tasks.lock().values().any(|t| t.stop_reason.is_some())
    }

    /// Claim a granted job for starting: false if it already runs here or is being started
    /// (an earlier poll's admission has not finished yet).
    fn claim_start(&self, job: JobId) -> bool {
        let tasks = self.tasks.lock();
        !tasks.contains_key(&job) && self.starting.lock().insert(job)
    }

    /// Every task on this device.
    pub fn local_jobs(&self) -> Vec<JobId> {
        self.tasks.lock().keys().copied().collect()
    }
}

/// Time a revoked device may spend saving progress before its work stops (08 §3).
pub const REVOCATION_DRAIN: Duration = Duration::from_secs(10);
/// CRITICAL: a checkpoint is attempted only if the workload's last one took less than this.
pub const CRITICAL_DRAIN: Duration = Duration::from_secs(5);

/// Stop tasks, first saving a checkpoint (and pausing the workload, which also cuts its
/// heat) for checkpointable workloads when that fits in `budget`
/// (`08-migration-and-recovery.md` §3). With `measured_only`, only workloads whose last
/// checkpoint was measured faster than `budget` try (the CRITICAL path never gambles).
/// The checkpoint is registered before the stop, so the re-placed job resumes from it.
/// Returns the number of tasks being stopped.
pub fn drain(
    s: &Shared,
    jobs: Vec<JobId>,
    msg: &str,
    budget: Duration,
    measured_only: bool,
) -> u32 {
    let plan: Vec<(JobId, bool)> = {
        let tasks = s.executor.tasks.lock();
        jobs.into_iter()
            .filter_map(|j| {
                tasks.get(&j).map(|t| {
                    let fits = !measured_only
                        || t.last_ckpt_ms
                            .is_some_and(|ms| u128::from(ms) < budget.as_millis());
                    let save =
                        t.migratable && t.ckpt_ready && !t.held && t.stop_reason.is_none() && fits;
                    (j, save)
                })
            })
            .collect()
    };
    let n = plan.len() as u32;
    for (job, save) in plan {
        if !save {
            s.executor.stop(job, StopReason::Local, msg);
            continue;
        }
        let (s2, msg) = (s.clone(), msg.to_string());
        s.runtime.spawn(async move {
            let t0 = Instant::now();
            let note = match tokio::time::timeout(budget, checkpoint_now(&s2, job, true)).await {
                Ok(Ok(v)) => format!(
                    "{msg}; progress saved first (checkpoint seq {}, {} ms)",
                    v["seq"],
                    t0.elapsed().as_millis()
                ),
                Ok(Err(e)) => format!("{msg}; no final checkpoint ({e})"),
                Err(_) => format!(
                    "{msg}; final checkpoint did not fit in {} s",
                    budget.as_secs()
                ),
            };
            tracing::info!(%job, note = %note, "drained");
            s2.executor.stop(job, StopReason::Local, &note);
        });
    }
    n
}

// ---------------------------------------------------------------- control-plane I/O

/// Remove everything inside `dir`, keeping `dir` itself.
fn clear_dir(dir: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for e in entries.flatten() {
        let p = e.path();
        let _ = if e.file_type().is_ok_and(|t| t.is_dir()) {
            std::fs::remove_dir_all(&p)
        } else {
            std::fs::remove_file(&p)
        };
    }
}

/// Delete the folder of a job that ended, also what belongs to the sandbox user in it.
async fn discard(sandbox: &Sandbox, owner: &str, image: &str, ws: &Path) {
    let opened = sandbox
        .open_folders(owner, image, ws, &nc_executor::WRITABLE)
        .await;
    if let Err(e) = std::fs::remove_dir_all(ws)
        && ws.exists()
    {
        tracing::warn!(folder = %ws.display(), error = %e, ?opened, "could not delete a job folder");
    }
}

/// How long a checkpoint registration is retried while the control plane is unreachable
/// (a restart takes seconds; a migration's own timeout is longer).
const REGISTER_RETRY_FOR: Duration = Duration::from_secs(45);

/// Worth retrying: the control plane was not reached or is restarting (no answer, 502–504),
/// as opposed to an answer that refuses the request.
fn retryable(e: &ControlError) -> bool {
    match e {
        ControlError::Http(_) => true,
        ControlError::Api { status, .. } => matches!(status, 502..=504),
        _ => false,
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

async fn ack(
    s: &Shared,
    http: &reqwest::Client,
    cmd: i64,
    ok: bool,
    error: Option<String>,
    data: serde_json::Value,
) {
    let Ok((_, id, _)) = control::device_ctx(s, http).await else {
        return;
    };
    // The command is not re-executed if delivered again (the assignment loop remembers it),
    // so its ack must get through: retry through a control-plane outage or restart.
    let body = CommandAck {
        ok,
        error: error.clone(),
        data,
    };
    let deadline = Instant::now() + ACK_RETRY_FOR;
    let mut delay = Duration::from_millis(500);
    loop {
        let r: Result<serde_json::Value, _> = post_json(
            s,
            http,
            &format!("/v1/devices/{id}/commands/{cmd}/ack"),
            &body,
        )
        .await;
        match r {
            Ok(_) => break,
            Err(ControlError::Api { status, .. }) if status < 500 => {
                tracing::warn!(cmd, status, "command ack refused");
                break;
            }
            Err(e) if Instant::now() < deadline => {
                tracing::debug!(cmd, error = %e, "command ack failed; retrying");
                tokio::time::sleep(delay).await;
                delay = (delay * 2).min(Duration::from_secs(5));
            }
            Err(e) => {
                tracing::warn!(cmd, error = %e, "command ack failed; giving up");
                break;
            }
        }
    }
    if !ok {
        tracing::warn!(cmd, error = ?error, "command failed");
    }
}

/// Long-poll loop: fetch grants and commands, fence stale executions.
pub async fn assignment_loop(s: Shared, cancel: CancellationToken) {
    let mut lc = control::LoopClient::new(&s, Duration::from_secs(40));
    let mut seen_cmds: HashSet<i64> = HashSet::new();
    let mut last_device = None;
    loop {
        if cancel.is_cancelled() {
            break;
        }
        let http = lc.get(&s);
        let poll = async {
            let (base, id, token) = control::device_ctx(&s, &http).await?;
            let r = http
                .get(format!("{base}/v1/devices/{id}/assignments?wait=20"))
                .bearer_auth(token)
                .send()
                .await?;
            Ok((id, control::decode::<AssignmentsResponse>(r).await?))
        };
        let resp = tokio::select! {
            _ = cancel.cancelled() => break,
            r = poll => r,
        };
        let (id, resp) = match resp {
            Ok(r) => r,
            Err(e) => {
                if !matches!(e, ControlError::NotSignedIn) {
                    tracing::debug!(error = %e, "assignment poll failed");
                }
                tokio::time::sleep(Duration::from_secs(2)).await;
                continue;
            }
        };
        if s.control.read().device_id != Some(id) {
            continue;
        }
        if last_device != Some(id) {
            seen_cmds.clear();
            last_device = Some(id);
        }
        // Fence anything we run that the control plane no longer lists as valid
        // (held migration destinations do not own a lease yet and are exempt).
        let valid: HashSet<ExecutionRef> = resp.valid.iter().copied().collect();
        let local: Vec<(JobId, Epoch, bool)> = s
            .executor
            .tasks
            .lock()
            .iter()
            .map(|(j, t)| (*j, t.epoch, t.held))
            .collect();
        for (job, epoch, held) in local {
            if !held && !valid.contains(&ExecutionRef { job_id: job, epoch }) {
                tracing::warn!(%job, %epoch, "execution no longer valid (cancelled, migrated or lease lost): stopping");
                s.executor
                    .stop(job, StopReason::Fenced, "fenced by control plane");
            }
        }
        for a in resp.assignments {
            if !s.executor.claim_start(a.job_id) {
                continue;
            }
            let s2 = s.clone();
            tokio::spawn(async move {
                run(
                    s2,
                    a.job_id,
                    a.epoch,
                    a.spec,
                    a.gpu_index,
                    Mode::Granted { restore: a.restore },
                )
                .await
            });
        }
        for c in resp.commands {
            if seen_cmds.insert(c.id) {
                let s2 = s.clone();
                tokio::spawn(async move { handle_command(s2, c).await });
            }
        }
        if seen_cmds.len() > 10_000 {
            seen_cmds.clear();
        }
    }
}

// ---------------------------------------------------------------- admission

/// Why this device will not run a granted job, and whether that may change soon.
#[derive(Debug, Clone)]
struct Refusal {
    reason: String,
    /// A passing condition (no room right now, owner busy, health, sharing paused): the
    /// control plane asks again later instead of excluding this device from the job.
    retry_later: bool,
}

impl Refusal {
    fn later(reason: impl Into<String>) -> Self {
        Self {
            reason: reason.into(),
            retry_later: true,
        }
    }

    fn never(reason: impl Into<String>) -> Self {
        Self {
            reason: reason.into(),
            retry_later: false,
        }
    }
}

async fn admit(
    s: &Shared,
    job: JobId,
    epoch: Epoch,
    spec: &JobSpec,
) -> Result<nc_resources::Reservation, Refusal> {
    if !s.executor.available() {
        return Err(Refusal::later(format!(
            "sandbox unavailable: {}",
            s.executor
                .unavailable_reason()
                .as_deref()
                .unwrap_or("engine not reachable")
        )));
    }
    spec.validate().map_err(Refusal::never)?;
    let policy = s.policy.read().clone();
    if !policy.enabled {
        return Err(Refusal::later("owner has sharing disabled"));
    }
    if !policy
        .availability
        .is_open(chrono::Local::now().naive_local())
    {
        return Err(Refusal::later("outside the owner's availability window"));
    }
    if let Some(why) = crate::control::owner_busy(s) {
        return Err(Refusal::later(why));
    }
    if !policy.workloads.image_allowed(&spec.image) {
        return Err(Refusal::never(format!(
            "image {} not allowed by owner",
            spec.image
        )));
    }
    if spec.network && !policy.workloads.allow_network {
        return Err(Refusal::never("owner does not allow network access"));
    }
    if spec.installs.is_some() && !policy.workloads.allow_package_installs {
        return Err(Refusal::never("owner does not allow package installs"));
    }
    if spec.network || spec.installs.is_some() {
        let sb = s
            .executor
            .sandbox()
            .ok_or_else(|| Refusal::later("sandbox unavailable"))?;
        let installed = sb.image_id(nc_executor::EGRESS_IMAGE).await;
        let expected = s.images.lock.as_ref().and_then(|lock| {
            lock.images
                .iter()
                .find(|image| image.reference == nc_executor::EGRESS_IMAGE)
        });
        if installed.is_none()
            || expected.is_some_and(|image| installed.as_deref() != Some(image.id.as_str()))
        {
            return Err(Refusal::never(
                "network access needs the current egress proxy image",
            ));
        }
    }
    if spec.requires_gpu() && !policy.workloads.allow_gpu {
        return Err(Refusal::never("owner does not allow GPU workloads"));
    }
    let reserve = || -> Result<nc_resources::Reservation, Refusal> {
        let live = s.live.read();
        let l = live
            .as_ref()
            .ok_or_else(|| Refusal::later("no telemetry yet"))?;
        let adm = &l.health.admission;
        if !adm.allow_new_work {
            return Err(Refusal::later(format!(
                "hardware health {} blocks new work",
                l.health.overall
            )));
        }
        if !adm.admits_job(spec) {
            return Err(Refusal::later(
                "health admits only checkpointable or short jobs right now",
            ));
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
                job,
                epoch,
                spec.resources.clone(),
                Utc::now(),
                None,
            )
            // No room right now: other work ends, or the owner's own use drops.
            .map_err(|e| Refusal::later(e.to_string()))
    };
    // Work this computer is stopping (fenced, cancelled, or paused to make room for this very
    // job, ADR-0028) keeps its reservation until its container is gone: wait for that briefly
    // rather than turning the grant down.
    let waiting_since = Instant::now();
    loop {
        match reserve() {
            Err(refusal) if waiting_since.elapsed() < STOPPING_WAIT && s.executor.stopping() => {
                tracing::debug!(%job, reason = %refusal.reason, "waiting for stopping work to free its resources");
                tokio::time::sleep(Duration::from_millis(250)).await;
            }
            r => return r,
        }
    }
}

/// How long a grant waits for work this computer is stopping to free its resources.
const STOPPING_WAIT: Duration = Duration::from_secs(10);

// ---------------------------------------------------------------- execution

#[derive(Debug, Clone)]
enum Mode {
    Granted {
        restore: Option<RestoreSource>,
    },
    Prepared {
        migration_id: uuid::Uuid,
        cmd_id: i64,
        source: RestoreSource,
    },
    /// Pre-warmed destination: start before the source checkpoints; the checkpoint arrives
    /// later through `PrepareRestore`.
    Prewarm {
        migration_id: uuid::Uuid,
        cmd_id: i64,
    },
}

async fn run(
    s: Shared,
    job: JobId,
    epoch: Epoch,
    spec: JobSpec,
    gpu_index: Option<u32>,
    mode: Mode,
) {
    let http = control::client(&s);
    let path = |op: &str| format!("/v1/executions/{job}/{}/{op}", epoch.0);
    let prepared_cmd = match &mode {
        Mode::Prepared { cmd_id, .. } | Mode::Prewarm { cmd_id, .. } => Some(*cmd_id),
        Mode::Granted { .. } => None,
    };

    let admission = admit(&s, job, epoch, &spec).await;
    let policy_update = s.policy_update.lock().await;
    let admission = admission.and_then(|reservation| {
        if s.policy.read().enabled {
            Ok(reservation)
        } else {
            s.ledger.lock().release(reservation.id);
            Err(Refusal::later("owner has sharing disabled"))
        }
    });
    let reservation = match admission {
        Ok(r) => r,
        Err(Refusal {
            reason: why,
            retry_later,
        }) => {
            drop(policy_update);
            tracing::info!(%job, reason = %why, retry_later, "refusing work");
            let _ =
                s.db.audit(
                    "exec.reject",
                    serde_json::json!({ "job": job, "epoch": epoch, "reason": why }),
                )
                .await;
            match prepared_cmd {
                Some(cmd) => {
                    ack(
                        &s,
                        &http,
                        cmd,
                        false,
                        Some(format!("destination refused: {why}")),
                        serde_json::Value::Null,
                    )
                    .await
                }
                None => {
                    let _: Result<serde_json::Value, _> = post_json(
                        &s,
                        &http,
                        &path("reject"),
                        &RejectRequest {
                            reason: why,
                            retry_later,
                        },
                    )
                    .await;
                }
            }
            // Only now: until the control plane has the refusal, its polls still list the
            // grant, and a released claim would admit (and refuse) it again.
            s.executor.starting.lock().remove(&job);
            return;
        }
    };
    let ws = s.executor.work_root.join(format!("{job}-e{}", epoch.0));
    let stop = CancellationToken::new();
    s.executor.tasks.lock().insert(
        job,
        Task {
            epoch,
            name: spec.name.clone(),
            image: spec.image.clone(),
            ws: ws.clone(),
            container_id: None,
            started: Instant::now(),
            started_at: Utc::now(),
            progress: None,
            preparing: None,
            pending_logs: VecDeque::new(),
            pending_metrics: VecDeque::new(),
            next_metric_step: 0,
            stop: stop.clone(),
            stop_reason: None,
            held: prepared_cmd.is_some(),
            release: None,
            restored: None,
            ckpt_waiters: HashMap::new(),
            next_seq: 1,
            paused_seq: None,
            checkpointing: false,
            ckpt_ready: false,
            migratable: spec.checkpoint.adapter.is_migratable(),
            last_ckpt_ms: None,
            restore_waiting: None,
            prewarm_source: None,
            fail_cmd: prepared_cmd,
            service_port: spec.service.map(|svc| svc.port),
            stopping: false,
            team_port: spec.team.filter(|t| t.helps.is_none()).map(|t| t.port),
        },
    );
    s.executor.starting.lock().remove(&job);
    drop(policy_update);
    let outcome = execute(&s, &http, job, epoch, &spec, gpu_index, &mode, &ws, stop).await;
    let (reason, was_held, fail_cmd) = s
        .executor
        .tasks
        .lock()
        .remove(&job)
        .map(|t| (t.stop_reason, t.held, t.fail_cmd))
        .unwrap_or((None, false, prepared_cmd));
    s.ledger.lock().release(reservation.id);
    if std::fs::remove_dir_all(&ws).is_err()
        && ws.exists()
        && let Some(sandbox) = s.executor.sandbox()
    {
        // In the background: the job's end is reported without waiting for this, and no other
        // execution uses the folder.
        let (s, image) = (s.clone(), spec.image.clone());
        tokio::spawn(async move { discard(&sandbox, &s.executor.owner, &image, &ws).await });
    }

    if was_held {
        // Never owned the lease: report only to the migration that asked for it.
        if let (Some(cmd), Err(e)) = (fail_cmd, &outcome) {
            ack(
                &s,
                &http,
                cmd,
                false,
                Some(e.clone()),
                serde_json::Value::Null,
            )
            .await;
        }
        return;
    }
    match (reason, outcome) {
        (Some((StopReason::Fenced, msg)), _) => {
            tracing::warn!(%job, "execution fenced ({msg}); no result reported");
            let _ =
                s.db.audit(
                    "exec.fenced",
                    serde_json::json!({ "job": job, "epoch": epoch, "reason": msg }),
                )
                .await;
        }
        (Some((StopReason::Local | StopReason::Paused, msg)), _) => {
            let _ =
                s.db.audit(
                    "exec.stopped_locally",
                    serde_json::json!({ "job": job, "epoch": epoch, "reason": msg }),
                )
                .await;
            // Every local stop is for a passing reason (critical health, lowered sharing
            // limits, sharing paused, the app closing): the control plane holds this device
            // back for a while and checks its health and capacity again before placing the
            // job here, rather than excluding it from the job for good. A job only this device
            // may run (the computer that installs packages, a pinned job) would otherwise wait
            // forever after one hot or busy moment.
            let _: Result<serde_json::Value, _> = post_json(
                &s,
                &http,
                &path("reject"),
                &RejectRequest {
                    reason: msg,
                    retry_later: true,
                },
            )
            .await;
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
                outputs: Default::default(),
                output_warning: None,
                metrics: vec![],
            };
            let _: Result<serde_json::Value, _> =
                post_json(&s, &http, &path("complete"), &done).await;
        }
    }
}

/// Pull a checkpoint from its holders and materialize it into `ws/ckpt/<seq>`.
async fn materialize_checkpoint(
    s: &Shared,
    src: &RestoreSource,
    ws: &Path,
) -> Result<nc_transfer::FetchStats, String> {
    let fabric = s.fabric.read().clone().ok_or("peer fabric not running")?;
    let stats = nc_transfer::fetch(&fabric, &s.cas, &src.holders, &src.manifest_hash)
        .await
        .map_err(|e| format!("checkpoint transfer: {e}"))?;
    let cas = s.cas.clone();
    let hash = src.manifest_hash.clone();
    let workspace = ws.to_owned();
    let seq = src.seq.to_string();
    tokio::task::spawn_blocking(move || -> Result<(), String> {
        let h = nc_core::Hash32::from_hex(&hash).map_err(|e| e.to_string())?;
        let m = cas.get_manifest(&h).map_err(|e| e.to_string())?;
        cas.verify(&m)
            .map_err(|e| format!("verification failed: {e}"))?;
        let ckpt = open_root(&workspace)
            .and_then(|root| root.open_dir_nofollow("ckpt"))
            .map_err(|e| e.to_string())?;
        ckpt.create_dir(&seq).map_err(|e| e.to_string())?;
        let dest = ckpt.open_dir_nofollow(&seq).map_err(|e| e.to_string())?;
        cas.materialize_into(&m, &dest).map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| e.to_string())??;
    Ok(stats)
}

#[allow(clippy::too_many_arguments)]
async fn execute(
    s: &Shared,
    http: &reqwest::Client,
    job: JobId,
    epoch: Epoch,
    spec: &JobSpec,
    gpu_index: Option<u32>,
    mode: &Mode,
    ws: &Path,
    stop: CancellationToken,
) -> Result<CompleteRequest, String> {
    let sandbox = s.executor.sandbox().ok_or("sandbox unavailable")?;
    let path = |op: &str| format!("/v1/executions/{job}/{}/{op}", epoch.0);

    // 0. Workspace (inputs + control dir).
    nc_executor::prepare_workspace(ws).map_err(|e| e.to_string())?;
    // Take ownership before staging datasets and checkpoints. Large transfers and image
    // pulls can take longer than one execution lease.
    let deadline = Arc::new(Mutex::new(Instant::now() + HOLD_LIMIT));
    let mut renewal = None;
    if matches!(mode, Mode::Granted { .. }) {
        let start_path = path("start");
        let lease: RenewResponse = tokio::select! {
            biased;
            _ = stop.cancelled() => return Err("stopped before taking ownership".into()),
            lease = post_json(s, http, &start_path, &serde_json::Value::Null) => match lease {
                Ok(lease) => lease,
                Err(error) => {
                    s.executor.stop(job, StopReason::Fenced, &format!("start refused: {error}"));
                    return Err(error.to_string());
                }
            },
        };
        let ttl = Duration::from_millis(lease.lease_ttl_ms);
        *deadline.lock() = Instant::now() + ttl.saturating_sub(LEASE_MARGIN);
        write_lease_file(ws, *deadline.lock(), epoch);
        renewal = Some(Renewals::start(&stop, |ending| {
            spawn_renewals(s, http, job, epoch, ws, ending, deadline.clone(), ttl)
        }));
    } else {
        write_lease_file(ws, *deadline.lock(), epoch);
    }
    if spec.project.is_some() {
        tokio::select! {
            _ = stop.cancelled() => return Err("stopped while getting project files".into()),
            result = crate::workspaces::materialize(s, http, job, ws) => result?,
        }
    }
    for (rel, content) in &spec.inline_files {
        let p = ws.join("in").join(rel);
        if let Some(parent) = p.parent() {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        std::fs::write(&p, content).map_err(|e| e.to_string())?;
    }
    // Pipelines: the results of the jobs it runs after, as /nc/in/after/<job id>.json.
    if !spec.after.is_empty() {
        tokio::select! {
            _ = stop.cancelled() => return Err("stopped while getting earlier results".into()),
            r = fetch_after_results(s, http, job, ws) => r?,
        }
    }
    // Object inputs (Phase 12) and the job's packages (ADR-0029): fetched from their holders,
    // mounted read-only under /nc/in.
    let mut packages = None;
    let mut large = Vec::new();
    if !spec.objects.is_empty() || spec.packages.is_some() {
        let t = Instant::now();
        let fetched;
        (fetched, packages, large) = tokio::select! {
            _ = stop.cancelled() => return Err("stopped while fetching object inputs".into()),
            r = fetch_object_inputs(s, http, job, ws) => r?,
        };
        tracing::info!(%job, objects = spec.objects.len(), bytes_on_wire = fetched, ms = t.elapsed().as_millis() as u64, "object inputs ready");
    }

    // 2. Restore source (re-grant after failure, or migration destination).
    let mut restore = match mode {
        Mode::Granted { restore } => restore.clone(),
        Mode::Prepared { source, .. } => Some(source.clone()),
        Mode::Prewarm { .. } => None,
    };
    let mut transfer_stats = None;
    let mut env = spec.env.clone();
    if let Some(p) = &spec.packages {
        use nc_core::environment::EnvironmentKind;
        match p.kind {
            EnvironmentKind::Python => prepend_path(&mut env, "PYTHONPATH", "/nc/in/env"),
            EnvironmentKind::Node => prepend_path(&mut env, "NODE_PATH", "/nc/in/node_modules"),
        }
    }
    if spec.project.is_some() {
        prepend_path(&mut env, "PYTHONPATH", "/nc/in/project");
    }
    if spec.team.as_ref().is_some_and(|t| t.helps.is_some()) {
        // The training says who works with it.
        env.insert("NC_DEVICE_NAME".into(), s.config.device_name.clone());
    }
    if let Some(src) = &restore {
        let t = Instant::now();
        let st = tokio::select! {
            _ = stop.cancelled() => return Err("stopped during checkpoint transfer".into()),
            r = materialize_checkpoint(s, src, ws) => r?,
        };
        tracing::info!(%job, seq = src.seq, fetched = st.chunks_fetched, present = st.chunks_already_present, bytes = st.bytes_on_wire, ms = t.elapsed().as_millis() as u64, "checkpoint restored into workspace");
        transfer_stats = Some(st);
        env.insert("NC_RESTORE_SEQ".into(), src.seq.to_string());
        if let Some(t) = s.executor.tasks.lock().get_mut(&job) {
            t.next_seq = src.seq + 1;
        }
    }
    let (waiting_tx, waiting_rx) = oneshot::channel();
    let (source_tx, source_rx) = oneshot::channel();
    match mode {
        Mode::Prepared { .. } => {
            env.insert("NC_HOLD".into(), "1".into());
        }
        Mode::Prewarm { .. } => {
            env.insert("NC_HOLD".into(), "1".into());
            env.insert("NC_RESTORE_WAIT".into(), "1".into());
            if let Some(t) = s.executor.tasks.lock().get_mut(&job) {
                t.restore_waiting = Some(waiting_tx);
                t.prewarm_source = Some(source_tx);
            }
        }
        Mode::Granted { .. } => {}
    }

    // 3. Image + launch.
    let pinned = s.images.lock.as_ref().and_then(|lock| {
        lock.images
            .iter()
            .find(|image| image.reference == spec.image)
    });
    if spec.image == PYTORCH_CUDA_IMAGE && s.engine.is_some() && pinned.is_none() {
        return Err("This app build does not have a pinned PyTorch GPU environment.".into());
    }
    if let Some(image) = pinned {
        if sandbox.image_id(&spec.image).await.as_deref() != Some(image.id.as_str()) {
            s.images.wake.notify_one();
            return Err(format!(
                "The verified {} environment is still preparing.",
                spec.image
            ));
        }
    } else if !sandbox.has_image(&spec.image).await {
        if spec.image.starts_with(STANDARD_IMAGES) {
            return Err(format!(
                "This computer does not have the {} environment.",
                spec.image
            ));
        }
        tracing::info!(image = %spec.image, "pulling allow-listed image");
        tokio::select! {
            _ = stop.cancelled() => return Err("stopped while pulling image".into()),
            r = sandbox.pull(&spec.image) => r.map_err(|e| e.to_string())?,
        }
    }
    let launch_image = pinned.map_or(spec.image.as_str(), |image| image.id.as_str());
    // The packages, unpacked once on this computer (ADR-0033). Kept until this function ends.
    let packages = match packages {
        None => None,
        Some((mount, hash)) => {
            std::fs::create_dir_all(ws.join("in").join(mount)).map_err(|e| e.to_string())?;
            let env = tokio::select! {
                _ = stop.cancelled() => return Err("stopped while unpacking the packages".into()),
                r = acquire(s, &sandbox, launch_image, Content::Packages, &hash) => r?,
            };
            Some((mount, env))
        }
    };
    // Large objects, kept on the engine's disk (ADR-0035). The way through the job's folder is
    // slower but always works, so a copy that fails is no reason to fail the job.
    let mut objects = Vec::new();
    for (name, hash) in large {
        let t = Instant::now();
        let dest = ws.join("in").join("objects").join(&name);
        let kept = tokio::select! {
            _ = stop.cancelled() => return Err("stopped while getting object inputs ready".into()),
            r = acquire(s, &sandbox, launch_image, Content::Object, &hash) => r,
        };
        match kept {
            Ok(volume) => {
                std::fs::create_dir_all(&dest).map_err(|e| e.to_string())?;
                tracing::info!(%job, object = %name, ms = t.elapsed().as_millis() as u64, "object ready on the engine's disk");
                objects.push((name, volume));
            }
            Err(error) => {
                tracing::warn!(%job, object = %name, %error, "using the job's folder for this object");
                materialize_object(s, &hash, dest).await?;
            }
        }
    }
    s.executor.known_images.lock().insert(spec.image.clone());
    if let Mode::Prewarm { cmd_id, .. } = mode
        && sandbox
            .image_label(launch_image, nc_executor::LABEL_PREWARM)
            .await
            .as_deref()
            != Some("1")
    {
        // An older SDK would not wait in restore() and would start the work from scratch.
        // Decline; the migration continues cold (PrepareRestore starts the sandbox later).
        if let Some(t) = s.executor.tasks.lock().get_mut(&job) {
            t.fail_cmd = None;
        }
        ack(s, http, *cmd_id, true, None, serde_json::json!({
            "warm": false, "reason": format!("image {} does not support pre-warming", spec.image),
        }))
        .await;
        return Err("pre-warming declined: image does not support it".into());
    }
    let gpu_uuid = gpu_index.and_then(|i| {
        s.inventory
            .read()
            .gpus
            .iter()
            .find(|g| g.index == i)
            .map(|g| g.uuid.clone())
    });
    let mut args = spec.command.clone();
    if let Some(entry) = spec.project.as_ref().and_then(|p| p.entry.as_deref()) {
        args.insert(0, format!("/nc/in/project/{entry}"));
    } else if args.is_empty() {
        args.push("/nc/in/main.py".into());
    }
    let (restored_tx, restored_rx) = oneshot::channel();
    if let Some(t) = s.executor.tasks.lock().get_mut(&job) {
        t.restored = Some(restored_tx);
    }
    if stop.is_cancelled() {
        return Err("stopped before launching the workload".into());
    }
    let t_launch = Instant::now();
    let network = network_access(spec, &s.policy.read().workloads);
    // The owner's limit on graphics memory. A card runs one job at a time, so this is also the
    // job's limit (what it asked for only decides where it fits).
    let gpu_memory_fraction = gpu_index.and_then(|i| {
        let inventory = s.inventory.read();
        let card = inventory.gpus.iter().find(|g| g.index == i)?;
        let shared = s.policy.read().gpu_share(&card.uuid)?.max_vram_bytes;
        (shared < card.vram_total_bytes).then(|| shared as f64 / card.vram_total_bytes as f64)
    });
    let mut task = sandbox
        .launch(&SandboxSpec {
            name: format!("nc-{job}-e{}", epoch.0),
            image: launch_image.to_owned(),
            args,
            env,
            job_id: job.to_string(),
            epoch: epoch.0,
            cpu_millicores: spec.resources.cpu_millicores,
            memory_bytes: spec.resources.memory_bytes,
            pids_limit: 256,
            gpu_uuid,
            gpu_memory_fraction,
            network,
            workspace: ws.to_path_buf(),
            volumes: packages
                .iter()
                .map(|(mount, env)| nc_executor::VolumeMount {
                    volume: env.volume.clone(),
                    target: format!("/nc/in/{mount}"),
                })
                .chain(objects.iter().map(|(name, kept)| nc_executor::VolumeMount {
                    volume: kept.volume.clone(),
                    target: format!("/nc/in/objects/{name}"),
                }))
                .collect(),
            scratch: spec.installs.is_some(),
            owner: s.executor.owner.clone(),
        })
        .await
        .map_err(|e| e.to_string())?;
    let cid = task.container_id.clone();
    if let Some(t) = s.executor.tasks.lock().get_mut(&job) {
        t.container_id = Some(cid.clone());
    }
    let _ = s.db.audit("exec.start", serde_json::json!({ "job": job, "epoch": epoch, "container": cid, "image": spec.image, "restore_seq": restore.as_ref().map(|r| r.seq) })).await;

    // Pump events in the background so the restore/hold handshakes can await them.
    let (exit_tx, exit_rx) = oneshot::channel::<()>();
    // Also observable while waiting for handshakes: a workload that dies before reaching
    // restore() (say, CUDA unavailable) must fail the step at once, not after a timeout.
    let (exited_tx, exited_rx) = tokio::sync::watch::channel(false);
    {
        let s = s.clone();
        tokio::spawn(async move {
            while let Some(ev) = task.events.recv().await {
                record(&s, job, epoch, ev);
            }
            let _ = exited_tx.send(true);
            let _ = exit_tx.send(());
        });
    }
    let exited = || {
        let mut rx = exited_rx.clone();
        async move {
            let _ = rx.wait_for(|e| *e).await;
        }
    };

    // 4a. Pre-warmed destination: report warm once the workload waits in restore(), then
    //     receive the checkpoint, materialize it and hand it over.
    let mut restore_started = t_launch;
    let mut ready_cmd = match mode {
        Mode::Prepared { cmd_id, .. } | Mode::Prewarm { cmd_id, .. } => Some(*cmd_id),
        Mode::Granted { .. } => None,
    };
    if let Mode::Prewarm {
        cmd_id,
        migration_id,
    } = mode
    {
        let warm = tokio::select! {
            _ = stop.cancelled() => false,
            _ = exited() => {
                let _ = sandbox.remove(&cid).await;
                return Err(format!("workload exited before reaching restore(): {}", last_output(s, job)));
            }
            r = tokio::time::timeout(CHECKPOINT_TIMEOUT, waiting_rx) => matches!(r, Ok(Ok(()))),
        };
        if !warm {
            let _ = sandbox.remove(&cid).await;
            return Err(stopped_because(s, job).unwrap_or_else(|| {
                "workload did not reach restore() (does it call Checkpointer.restore()?)".into()
            }));
        }
        let warm_ms = t_launch.elapsed().as_millis() as u64;
        tracing::info!(%job, warm_ms, "migration destination warm; waiting for the checkpoint");
        ack(
            s,
            http,
            *cmd_id,
            true,
            None,
            serde_json::json!({ "warm": true, "warm_ms": warm_ms, "migration_id": migration_id }),
        )
        .await;
        let got = tokio::select! {
            _ = stop.cancelled() => None,
            r = tokio::time::timeout(HOLD_LIMIT, source_rx) => r.ok().and_then(|x| x.ok()),
        };
        let Some((restore_cmd, src)) = got else {
            let _ = sandbox.remove(&cid).await;
            return Err(stopped_because(s, job).unwrap_or_else(|| {
                "migration aborted or timed out before the checkpoint arrived".into()
            }));
        };
        if let Some(t) = s.executor.tasks.lock().get_mut(&job) {
            t.fail_cmd = Some(restore_cmd);
            t.next_seq = src.seq + 1;
        }
        ready_cmd = Some(restore_cmd);
        restore_started = Instant::now();
        let st = tokio::select! {
            _ = stop.cancelled() => Err("stopped during checkpoint transfer".to_string()),
            r = materialize_checkpoint(s, &src, ws) => r,
        };
        let st = match st {
            Ok(st) => st,
            Err(e) => {
                let _ = sandbox.remove(&cid).await;
                return Err(e);
            }
        };
        tracing::info!(%job, seq = src.seq, fetched = st.chunks_fetched, present = st.chunks_already_present, ms = restore_started.elapsed().as_millis() as u64, "checkpoint delivered to the warm destination");
        transfer_stats = Some(st);
        write_json_atomic(
            &ws.join("control"),
            "restore.json",
            &serde_json::json!({ "seq": src.seq }),
        );
        restore = Some(src);
    }

    // 4. Restore handshake: the workload verifies its state and reports the digest.
    let mut restore_ms = 0;
    if let Some(src) = &restore {
        let got = tokio::select! {
            _ = stop.cancelled() => None,
            _ = exited() => {
                let _ = sandbox.remove(&cid).await;
                return Err(format!("workload exited before restoring: {}", last_output(s, job)));
            }
            r = tokio::time::timeout(CHECKPOINT_TIMEOUT, restored_rx) => r.ok().and_then(|x| x.ok()),
        };
        let Some((seq, digest)) = got else {
            let _ = sandbox.remove(&cid).await;
            return Err("workload did not report a restored state".into());
        };
        if seq != src.seq || (src.state_digest.is_some() && digest != src.state_digest) {
            let _ = sandbox.remove(&cid).await;
            return Err(format!(
                "restored state mismatch: seq {seq}, digest {digest:?} ≠ {:?}",
                src.state_digest
            ));
        }
        restore_ms = restore_started.elapsed().as_millis() as u64;
    }

    // 5. Prepared destination: report ready, then wait for ownership (Resume).
    let prepared = match mode {
        Mode::Prepared { migration_id, .. } | Mode::Prewarm { migration_id, .. } => {
            Some(*migration_id)
        }
        Mode::Granted { .. } => None,
    };
    if let (Some(migration_id), Some(cmd_id), Some(source)) = (prepared, ready_cmd, &restore) {
        let (rel_tx, rel_rx) = oneshot::channel();
        if let Some(t) = s.executor.tasks.lock().get_mut(&job) {
            t.release = Some(rel_tx);
        }
        ack(s, http, cmd_id, true, None, serde_json::json!({
            "transfer": transfer_stats, "restore_ms": restore_ms, "state_digest": source.state_digest, "migration_id": migration_id,
            "prewarmed": matches!(mode, Mode::Prewarm { .. }),
        }))
        .await;
        let released = tokio::select! {
            _ = stop.cancelled() => false,
            r = tokio::time::timeout(HOLD_LIMIT, rel_rx) => matches!(r, Ok(Ok(()))),
        };
        if !released {
            let _ = sandbox.remove(&cid).await;
            return Err("migration aborted or timed out before ownership transfer".into());
        }
        // We own the lease now (the control plane set it at ownership transfer). The first
        // renewal (immediate) replaces this conservative deadline with the real one.
        *deadline.lock() = Instant::now() + Duration::from_secs(8);
        write_lease_file(ws, *deadline.lock(), epoch);
        write_json_atomic(
            &ws.join("control"),
            "resume.json",
            &serde_json::json!({ "release": true }),
        );
    }

    // 6. Lease renewals + local-deadline watchdog.
    let renewal = renewal.unwrap_or_else(|| {
        Renewals::start(&stop, |ending| {
            let ttl = Duration::from_secs(6);
            spawn_renewals(s, http, job, epoch, ws, ending, deadline.clone(), ttl)
        })
    });
    // 7. Periodic checkpoints.
    let periodic = spec.checkpoint.interval_seconds.filter(|_| spec.checkpoint.adapter.is_migratable()).map(|secs| {
        let (s, stop) = (s.clone(), stop.clone());
        tokio::spawn(async move {
            let every = Duration::from_secs(u64::from(secs.max(5)));
            loop {
                tokio::select! { _ = stop.cancelled() => break, _ = tokio::time::sleep(every) => {} }
                if let Err(e) = checkpoint_now(&s, job, false).await {
                    tracing::debug!(%job, error = %e, "periodic checkpoint skipped");
                }
            }
        })
    });

    // A helper: connected to its training for as long as it runs.
    let _link = spec.team.filter(|t| t.helps.is_some()).map(|team| {
        AbortOnDropHandle::new(tokio::spawn(crate::teams::link(
            s.clone(),
            job,
            cid.clone(),
            team.port,
        )))
    });

    // 8. Run until exit or stop.
    tokio::select! {
        _ = exit_rx => {}
        _ = stop.cancelled() => { let _ = sandbox.stop(&cid, 5).await; }
    }
    let exit = sandbox.wait(&cid).await.map_err(|e| e.to_string())?;
    if let Some(p) = periodic {
        p.abort();
    }
    if Instant::now() >= *deadline.lock() {
        s.notify(
            Severity::Warning,
            format!("job {job}: lease could not be renewed; workload stopped (self-fencing)"),
        );
        s.executor.stop(
            job,
            StopReason::Fenced,
            "lease deadline passed without renewal",
        );
    }
    // Objects the workload left in /nc/out/objects/<name>/ are published before completion
    // is reported, so consumers never see a finished producer without its objects.
    let mut exit = exit;
    let stopped_service = s
        .executor
        .tasks
        .lock()
        .get(&job)
        .is_some_and(|t| t.stopping && t.stop_reason.is_none());
    if stopped_service && !exit.oom_killed {
        // Asked to stop and keep its files: however the server ended on SIGTERM.
        exit.exit_code = 0;
        exit.error = None;
    }
    // What cannot be opened is named below, by whatever needs to read it.
    if let Err(e) = sandbox
        .open_results(&s.executor.owner, &spec.image, ws)
        .await
    {
        tracing::warn!(%job, error = %e, "could not open all the job's files to this agent");
    }
    if exit.exit_code == 0
        && !exit.oom_killed
        && let Err(e) = publish_objects(s, http, job, epoch, ws).await
    {
        exit.exit_code = 1;
        exit.error = Some(format!("could not publish objects: {e}"));
    }
    let result = crate::workspaces::read_result(ws);
    let _ = sandbox.remove(&cid).await;
    let (outputs, output_warning) = if spec.collect_outputs {
        let ws = ws.to_owned();
        match tokio::task::spawn_blocking(move || crate::workspaces::collect(&ws)).await {
            Ok(files) => files,
            Err(e) => (
                Default::default(),
                Some(format!("Could not collect outputs: {e}")),
            ),
        }
    } else {
        Default::default()
    };
    // Nothing more is recorded: what the last renewal carried is with the host or waits here.
    renewal.finish().await;
    let (pending, metrics): (Vec<String>, Vec<MetricPoint>) = s
        .executor
        .tasks
        .lock()
        .get_mut(&job)
        .map(|t| {
            (
                newest_lines(&mut t.pending_logs),
                t.pending_metrics.drain(..).collect(),
            )
        })
        .unwrap_or_default();
    Ok(CompleteRequest {
        exit_code: exit.exit_code,
        oom_killed: exit.oom_killed,
        error: exit.error,
        result,
        log_lines: pending,
        duration_ms: t_launch.elapsed().as_millis() as u64,
        outputs,
        output_warning,
        metrics,
    })
}

/// How long a service has to end after SIGTERM when asked to stop, before SIGKILL.
const SERVICE_STOP_GRACE_S: i64 = 30;

/// A service job was asked to stop and keep its files: SIGTERM its workload (SIGKILL after
/// the grace). Its exit is then reported as a success.
fn stop_service(s: &Shared, job: JobId) {
    let cid = {
        let mut tasks = s.executor.tasks.lock();
        let Some(t) = tasks.get_mut(&job) else { return };
        if t.stopping || t.service_port.is_none() {
            return;
        }
        t.stopping = true;
        t.container_id.clone()
    };
    let Some(cid) = cid else { return };
    tracing::info!(%job, "service asked to stop: ending its workload, keeping its files");
    let s = s.clone();
    tokio::spawn(async move {
        if let Some(sandbox) = s.executor.sandbox()
            && let Err(e) = sandbox.stop(&cid, SERVICE_STOP_GRACE_S).await
        {
            tracing::warn!(%job, error = %e, "could not stop the service's workload");
        }
    });
}

/// The container and port of a job this device runs that others connect to: a service, or a
/// training that takes helpers.
pub fn service_target(s: &Shared, job: JobId) -> Option<(String, u16)> {
    let tasks = s.executor.tasks.lock();
    let t = tasks.get(&job)?;
    if t.stopping || t.stop_reason.is_some() || t.held {
        return None;
    }
    Some((t.container_id.clone()?, t.service_port.or(t.team_port)?))
}

/// Whether the job is a training that takes helpers.
pub fn is_team(s: &Shared, job: JobId) -> bool {
    let tasks = s.executor.tasks.lock();
    tasks.get(&job).is_some_and(|t| t.team_port.is_some())
}

/// Log lines kept for the next renewal, and the most one sends (the host keeps the last 100).
const MAX_PENDING_LOGS: usize = 500;
const LOGS_PER_RENEWAL: usize = 100;

/// Take the waiting log lines; of more than one renewal sends, the newest.
fn newest_lines(pending: &mut VecDeque<String>) -> Vec<String> {
    let old = pending.len().saturating_sub(LOGS_PER_RENEWAL);
    pending.drain(..).skip(old).collect()
}

/// Put back, in front, what a renewal could not deliver; of more than `max`, the newest stay.
fn put_back<T>(pending: &mut VecDeque<T>, unsent: Vec<T>, max: usize) {
    for item in unsent.into_iter().rev() {
        if pending.len() >= max {
            break;
        }
        pending.push_front(item);
    }
}

/// Metrics kept for the next renewal, and the most one renewal sends.
const MAX_PENDING_METRICS: usize = 5_000;
const METRICS_PER_RENEWAL: usize = 1_000;

/// The lease renewals of one execution. Dropped, they end at once.
struct Renewals {
    ending: CancellationToken,
    task: AbortOnDropHandle<()>,
}

impl Renewals {
    /// `spawn` gets the token that ends the loop between two renewals.
    fn start(
        stop: &CancellationToken,
        spawn: impl FnOnce(CancellationToken) -> tokio::task::JoinHandle<()>,
    ) -> Self {
        let ending = stop.child_token();
        Self {
            task: AbortOnDropHandle::new(spawn(ending.clone())),
            ending,
        }
    }

    /// Stop renewing, but let a renewal on its way arrive (its request has a time limit): cut
    /// off, the log lines and metrics it carries would be lost with it.
    async fn finish(self) {
        self.ending.cancel();
        let _ = self.task.await;
    }
}

/// How soon a failed lease renewal is tried again.
const RENEW_RETRY: Duration = Duration::from_secs(1);

#[allow(clippy::too_many_arguments)]
fn spawn_renewals(
    s: &Shared,
    http: &reqwest::Client,
    job: JobId,
    epoch: Epoch,
    ws: &Path,
    stop: CancellationToken,
    deadline: Arc<Mutex<Instant>>,
    lease_ttl: Duration,
) -> tokio::task::JoinHandle<()> {
    let (s, http, ws) = (s.clone(), http.clone(), ws.to_path_buf());
    tokio::spawn(async move {
        // Renew at a third of the server-reported TTL (updated on every response); the first
        // attempt happens immediately so a destination learns the real TTL right away.
        let mut every =
            Duration::from_millis((lease_ttl.as_millis() as u64 / 3).clamp(1000, 10_000));
        let mut last_attempt = Instant::now()
            .checked_sub(every)
            .unwrap_or_else(Instant::now);
        // After a failed renewal (control plane restarting, network blip), try again every
        // second: waiting a full third of the TTL could miss a control plane that is back in
        // time, and the worker would fence itself although the lease could still be renewed.
        let mut failing = false;
        loop {
            tokio::select! {
                _ = stop.cancelled() => break,
                _ = tokio::time::sleep(Duration::from_millis(500)) => {}
            }
            if Instant::now() >= *deadline.lock() {
                s.notify(
                    Severity::Warning,
                    format!("job {job}: lease could not be renewed; stopping (self-fencing)"),
                );
                s.executor.stop(
                    job,
                    StopReason::Fenced,
                    "lease deadline passed without renewal",
                );
                break;
            }
            if last_attempt.elapsed() < if failing { RENEW_RETRY } else { every } {
                continue;
            }
            last_attempt = Instant::now();
            let (progress, logs, metrics, preparing) = {
                let mut t = s.executor.tasks.lock();
                match t.get_mut(&job) {
                    Some(task) => {
                        let n = task.pending_metrics.len().min(METRICS_PER_RENEWAL);
                        (
                            task.progress.clone(),
                            newest_lines(&mut task.pending_logs),
                            task.pending_metrics.drain(..n).collect::<Vec<_>>(),
                            task.preparing.clone(),
                        )
                    }
                    None => break,
                }
            };
            let request = RenewRequest {
                progress,
                log_lines: logs,
                metrics,
                preparing,
            };
            let sent = Instant::now();
            match post_json::<_, RenewResponse>(
                &s,
                &http,
                &format!("/v1/executions/{job}/{}/renew", epoch.0),
                &request,
            )
            .await
            {
                Ok(r) => {
                    let d =
                        sent + Duration::from_millis(r.lease_ttl_ms).saturating_sub(LEASE_MARGIN);
                    *deadline.lock() = d;
                    write_lease_file(&ws, d, epoch);
                    every = Duration::from_millis((r.lease_ttl_ms / 3).clamp(1000, 10_000));
                    failing = false;
                    if r.stop {
                        stop_service(&s, job);
                    }
                }
                Err(ControlError::Api { status: 409, .. }) => {
                    s.executor.stop(
                        job,
                        StopReason::Fenced,
                        "lease renewal refused (stale epoch)",
                    );
                    break;
                }
                Err(e) => {
                    failing = true;
                    tracing::debug!(%job, error = %e, "lease renewal failed; retrying");
                    if let Some(task) = s.executor.tasks.lock().get_mut(&job) {
                        task.unsent(request);
                    }
                }
            }
        }
    })
}

fn record(s: &Shared, job: JobId, epoch: Epoch, ev: TaskEvent) {
    let mut auto_register: Option<(PathBuf, Saved)> = None;
    {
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
            TaskEvent::Workload(WorkloadEvent::Metric { values, step }) => {
                if !values.is_empty() {
                    let step = step.unwrap_or(t.next_metric_step);
                    t.next_metric_step = t.next_metric_step.max(step.saturating_add(1));
                    t.pending_metrics.push_back(MetricPoint {
                        step,
                        values,
                        at: Utc::now(),
                    });
                    // A workload recording faster than renewals send keeps its latest points.
                    while t.pending_metrics.len() > MAX_PENDING_METRICS {
                        t.pending_metrics.pop_front();
                    }
                }
                None
            }
            TaskEvent::Workload(WorkloadEvent::Checkpoint {
                seq,
                step,
                state_digest,
            }) => {
                let saved = Saved {
                    seq,
                    step,
                    state_digest,
                    create_ms: 0,
                };
                t.next_seq = t.next_seq.max(seq + 1);
                match t.ckpt_waiters.remove(&seq) {
                    Some(w) => {
                        let _ = w.send(saved);
                    }
                    None if !t.checkpointing => auto_register = Some((t.ws.clone(), saved)),
                    None => {}
                }
                Some(format!("[checkpoint] seq {seq} saved"))
            }
            TaskEvent::Workload(WorkloadEvent::CheckpointReady {}) => {
                t.ckpt_ready = true;
                None
            }
            TaskEvent::Workload(WorkloadEvent::RestoreWaiting {}) => {
                if let Some(tx) = t.restore_waiting.take() {
                    let _ = tx.send(());
                }
                Some("[restore] set up; waiting for the checkpoint (pre-warmed)".into())
            }
            TaskEvent::Workload(WorkloadEvent::Restored { seq, state_digest }) => {
                if let Some(tx) = t.restored.take() {
                    let _ = tx.send((seq, state_digest));
                }
                Some(format!("[restore] resumed from checkpoint seq {seq}"))
            }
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
            t.pending_logs.push_back(l);
            while t.pending_logs.len() > MAX_PENDING_LOGS {
                t.pending_logs.pop_front();
            }
        }
    }
    // Workload-initiated checkpoint (its own cadence): ingest + register it too.
    if let Some((ws, saved)) = auto_register {
        let s = s.clone();
        tokio::spawn(async move {
            if let Err(e) = ingest_and_register(&s, job, epoch, &ws, &saved).await {
                tracing::warn!(%job, error = %e, "could not register workload checkpoint");
            }
        });
    }
}

// ---------------------------------------------------------------- checkpoints

/// Ingest `ws/ckpt/<seq>` into the CAS and register it (conditional on our epoch).
async fn ingest_and_register(
    s: &Shared,
    job: JobId,
    epoch: Epoch,
    ws: &Path,
    saved: &Saved,
) -> Result<CheckpointView, String> {
    let meta = serde_json::json!({ "job": job, "epoch": epoch.0, "seq": saved.seq, "step": saved.step, "state_digest": saved.state_digest, "created_at": Utc::now() });
    let t = Instant::now();
    let ingest = || {
        let (workspace, seq) = (ws.to_owned(), saved.seq.to_string());
        let (cas, meta) = (s.cas.clone(), meta.clone());
        tokio::task::spawn_blocking(move || -> Result<_, CasError> {
            let dir = open_root(&workspace)?
                .open_dir_nofollow("ckpt")?
                .open_dir_nofollow(&seq)?;
            let (m, stats) = cas.ingest_open_dir(&dir, meta)?;
            Ok((cas.put_manifest(&m)?, stats))
        })
    };
    let mut ingested = ingest().await.map_err(|e| e.to_string())?;
    if matches!(&ingested, Err(CasError::Io(e)) if e.kind() == std::io::ErrorKind::PermissionDenied)
    {
        // The workload made these files for its own user only.
        let image = s.executor.tasks.lock().get(&job).map(|t| t.image.clone());
        if let (Some(sandbox), Some(image)) = (s.executor.sandbox(), image) {
            sandbox
                .open_folders(&s.executor.owner, &image, ws, &["ckpt"])
                .await
                .map_err(|e| e.to_string())?;
            ingested = ingest().await.map_err(|e| e.to_string())?;
        }
    }
    let (hash, stats) = ingested.map_err(|e| e.to_string())?;
    let ingest_ms = t.elapsed().as_millis() as u64;
    let http = control::client(s);
    let body = CheckpointRegistration {
        seq: saved.seq,
        manifest_hash: hash.to_hex(),
        size_bytes: stats.logical_bytes,
        new_bytes: stats.new_stored_bytes,
        step: saved.step,
        state_digest: saved.state_digest.clone(),
        create_ms: saved.create_ms,
        ingest_ms,
    };
    let path = format!("/v1/executions/{job}/{}/checkpoints", epoch.0);
    // The checkpoint is safely in the CAS; only its registration remains. Retry it through
    // a control-plane outage or restart (a migration in flight waits for it), but never a
    // refusal such as a stale epoch. Registration is idempotent per (job, epoch, seq).
    let deadline = Instant::now() + REGISTER_RETRY_FOR;
    let mut wait = Duration::from_millis(250);
    let view: CheckpointView = loop {
        match post_json(s, &http, &path, &body).await {
            Ok(v) => break v,
            Err(e) if retryable(&e) && Instant::now() + wait < deadline => {
                tracing::info!(%job, seq = saved.seq, error = %e, "checkpoint registration: control plane unreachable, retrying");
                tokio::time::sleep(wait).await;
                wait = (wait * 2).min(Duration::from_secs(4));
            }
            Err(e) => return Err(e.to_string()),
        }
    };
    tracing::info!(%job, seq = saved.seq, bytes = stats.logical_bytes, new = stats.new_stored_bytes, ingest_ms, "checkpoint registered");
    Ok(view)
}

/// Ask the workload to checkpoint now (optionally pausing afterwards), then register it.
async fn checkpoint_now(s: &Shared, job: JobId, pause: bool) -> Result<serde_json::Value, String> {
    // Never signal before the workload installed its handler (SIGUSR1's default action
    // terminates the process). Wait briefly for readiness, e.g. while it imports PyTorch.
    let ready_by = Instant::now() + Duration::from_secs(30);
    loop {
        match s.executor.tasks.lock().get(&job).map(|t| t.ckpt_ready) {
            None => return Err("job not running here".into()),
            Some(true) => break,
            Some(false) if Instant::now() >= ready_by => {
                return Err("workload has not enabled checkpointing (no Checkpointer)".into());
            }
            Some(false) => {}
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    let (epoch, ws, _container, seq, rx) = {
        let mut tasks = s.executor.tasks.lock();
        let t = tasks.get_mut(&job).ok_or("job not running here")?;
        if t.held {
            return Err("execution is a held migration destination".into());
        }
        if t.checkpointing {
            return Err("a checkpoint is already in progress".into());
        }
        let cid = t.container_id.clone().ok_or("sandbox not started yet")?;
        let seq = t.next_seq;
        t.next_seq += 1;
        t.checkpointing = true;
        let (tx, rx) = oneshot::channel();
        t.ckpt_waiters.insert(seq, tx);
        (t.epoch, t.ws.clone(), cid, seq, rx)
    };
    let result = async {
        let t0 = Instant::now();
        // The request is a control file the workload polls at safe points. No signal is
        // sent: SIGUSR1's default action terminates a process that has not (yet, or any
        // longer — e.g. during interpreter shutdown) installed a handler (measured: exit 138).
        write_json_atomic(&ws.join("control"), "checkpoint.json", &serde_json::json!({ "seq": seq, "pause": pause }));
        let mut saved = tokio::time::timeout(CHECKPOINT_TIMEOUT, rx)
            .await
            .map_err(|_| "workload did not checkpoint in time (does it call Checkpointer.should_checkpoint()?)".to_string())?
            .map_err(|_| "execution ended before checkpointing".to_string())?;
        saved.create_ms = t0.elapsed().as_millis() as u64;
        if let Some(t) = s.executor.tasks.lock().get_mut(&job) {
            t.last_ckpt_ms = Some(saved.create_ms);
            if pause {
                t.paused_seq = Some(seq);
            }
        }
        let view = ingest_and_register(s, job, epoch, &ws, &saved).await?;
        Ok::<_, String>(serde_json::json!({
            "checkpoint_id": view.id, "seq": seq, "manifest_hash": view.manifest_hash, "size_bytes": view.size_bytes,
            "new_bytes": view.new_bytes, "create_ms": saved.create_ms, "paused": pause, "step": saved.step,
        }))
    }
    .await;
    if let Some(t) = s.executor.tasks.lock().get_mut(&job) {
        t.checkpointing = false;
        t.ckpt_waiters.remove(&seq);
    }
    result
}

// ---------------------------------------------------------------- commands

async fn handle_command(s: Shared, c: CommandEnvelope) {
    let http = control::client(&s);
    match c.command {
        DeviceCommand::Checkpoint {
            job_id,
            epoch,
            pause,
            migration_id,
        } => {
            let current = s.executor.tasks.lock().get(&job_id).map(|t| t.epoch);
            if current != Some(epoch) {
                return ack(
                    &s,
                    &http,
                    c.id,
                    false,
                    Some("execution not running here".into()),
                    serde_json::Value::Null,
                )
                .await;
            }
            tracing::info!(%job_id, pause, ?migration_id, "checkpoint requested");
            match checkpoint_now(&s, job_id, pause).await {
                Ok(data) => ack(&s, &http, c.id, true, None, data).await,
                Err(e) => ack(&s, &http, c.id, false, Some(e), serde_json::Value::Null).await,
            }
        }
        DeviceCommand::Prewarm {
            migration_id,
            job_id,
            target_epoch,
            spec,
            gpu_index,
        } => {
            if s.executor.tasks.lock().contains_key(&job_id) {
                return ack(
                    &s,
                    &http,
                    c.id,
                    false,
                    Some("job already running on this device".into()),
                    serde_json::Value::Null,
                )
                .await;
            }
            tracing::info!(%job_id, %target_epoch, "pre-warming migration destination");
            run(
                s,
                job_id,
                target_epoch,
                *spec,
                gpu_index,
                Mode::Prewarm {
                    migration_id,
                    cmd_id: c.id,
                },
            )
            .await;
        }
        DeviceCommand::PrepareRestore {
            migration_id,
            job_id,
            target_epoch,
            spec,
            source,
            gpu_index,
        } => {
            // A pre-warmed sandbox of this job takes the checkpoint; it acks when restored.
            let warm = {
                let mut tasks = s.executor.tasks.lock();
                match tasks.get_mut(&job_id) {
                    Some(t) if t.held && t.epoch == target_epoch => t.prewarm_source.take(),
                    _ => None,
                }
            };
            if let Some(tx) = warm {
                if let Err((_, source)) = tx.send((c.id, source)) {
                    tracing::warn!(%job_id, seq = source.seq, "pre-warmed sandbox went away");
                    ack(
                        &s,
                        &http,
                        c.id,
                        false,
                        Some("pre-warmed destination ended".into()),
                        serde_json::Value::Null,
                    )
                    .await;
                }
                return;
            }
            if s.executor.tasks.lock().contains_key(&job_id) {
                return ack(
                    &s,
                    &http,
                    c.id,
                    false,
                    Some("job already running on this device".into()),
                    serde_json::Value::Null,
                )
                .await;
            }
            tracing::info!(%job_id, %target_epoch, seq = source.seq, "preparing migration destination");
            run(
                s,
                job_id,
                target_epoch,
                *spec,
                gpu_index,
                Mode::Prepared {
                    migration_id,
                    cmd_id: c.id,
                    source,
                },
            )
            .await;
        }
        DeviceCommand::Resume { job_id, epoch, .. } => {
            let (released, paused_ws) = {
                let mut tasks = s.executor.tasks.lock();
                match tasks.get_mut(&job_id) {
                    Some(t) if t.epoch == epoch && t.held => {
                        t.held = false;
                        t.epoch = epoch;
                        (
                            t.release
                                .take()
                                .map(|r| r.send(()).is_ok())
                                .unwrap_or(false),
                            None,
                        )
                    }
                    Some(t) if t.epoch == epoch && t.paused_seq.is_some() => {
                        let seq = t.paused_seq.take();
                        (true, Some((t.ws.clone(), seq)))
                    }
                    _ => (false, None),
                }
            };
            if let Some((ws, seq)) = paused_ws {
                write_json_atomic(
                    &ws.join("control"),
                    "resume.json",
                    &serde_json::json!({ "seq": seq }),
                );
            }
            if released {
                ack(
                    &s,
                    &http,
                    c.id,
                    true,
                    None,
                    serde_json::json!({ "resumed_at": Utc::now() }),
                )
                .await;
            } else {
                ack(
                    &s,
                    &http,
                    c.id,
                    false,
                    Some("nothing to resume".into()),
                    serde_json::Value::Null,
                )
                .await;
            }
        }
        DeviceCommand::AbortPrepare { job_id, .. } => {
            let held = s.executor.tasks.lock().get(&job_id).is_some_and(|t| t.held);
            if held {
                s.executor
                    .stop(job_id, StopReason::Fenced, "migration aborted");
            }
            ack(&s, &http, c.id, true, None, serde_json::Value::Null).await;
        }
        DeviceCommand::ReplicateObject {
            manifest_hash,
            holders,
            ..
        } => {
            let fabric = s.fabric.read().clone();
            let r = match fabric {
                Some(f) => nc_transfer::fetch(&f, &s.cas, &holders, &manifest_hash)
                    .await
                    .map_err(|e| e.to_string()),
                None => Err("peer fabric not running".into()),
            };
            match r {
                Ok(st) => {
                    ack(
                        &s,
                        &http,
                        c.id,
                        true,
                        None,
                        serde_json::to_value(st).unwrap_or_default(),
                    )
                    .await
                }
                Err(e) => ack(&s, &http, c.id, false, Some(e), serde_json::Value::Null).await,
            }
        }
        DeviceCommand::Replicate {
            manifest_hash,
            from,
            ..
        } => {
            let fabric = s.fabric.read().clone();
            let r = match fabric {
                Some(f) => nc_transfer::fetch(&f, &s.cas, &[from], &manifest_hash)
                    .await
                    .map_err(|e| e.to_string()),
                None => Err("peer fabric not running".into()),
            };
            match r {
                Ok(st) => {
                    ack(
                        &s,
                        &http,
                        c.id,
                        true,
                        None,
                        serde_json::to_value(st).unwrap_or_default(),
                    )
                    .await
                }
                Err(e) => ack(&s, &http, c.id, false, Some(e), serde_json::Value::Null).await,
            }
        }
    }
}

/// What the workload may reach: nothing, or the outside through this computer's egress proxy.
/// Jobs that use the network (allowed by `allow_network`) and jobs that install a group's
/// packages (allowed by `allow_package_installs`) get the proxy.
fn network_access(
    spec: &JobSpec,
    w: &nc_core::policy::WorkloadPermissions,
) -> nc_executor::NetworkAccess {
    if spec.network || spec.installs.is_some() {
        nc_executor::NetworkAccess::Proxied {
            allow: proxy_allow(w),
        }
    } else {
        nc_executor::NetworkAccess::None
    }
}

/// The proxy's allow-list. There is one proxy per computer, recreated when its list changes,
/// so the list depends on the owner's settings only, never on the job: two jobs with
/// different lists would replace it under each other and cut their downloads.
/// - Network allowed to anywhere (`egress_allow` empty): anywhere.
/// - Network allowed to some hosts: those, plus the package registries when installs are
///   allowed.
/// - Only package installs allowed: the package registries (PyPI, npm).
fn proxy_allow(w: &nc_core::policy::WorkloadPermissions) -> Vec<String> {
    use nc_core::environment::{NODE_REGISTRY_HOSTS, PYTHON_REGISTRY_HOSTS};
    let registries = || {
        PYTHON_REGISTRY_HOSTS
            .iter()
            .chain(NODE_REGISTRY_HOSTS.iter())
            .map(|h| h.to_string())
    };
    if w.allow_network {
        if w.egress_allow.is_empty() {
            return Vec::new();
        }
        let mut allow = w.egress_allow.clone();
        if w.allow_package_installs {
            allow.extend(registries().filter(|h| !w.egress_allow.contains(h)));
        }
        allow
    } else {
        registries().collect()
    }
}

/// Write the results of the jobs this one runs after to `in/after/<job id>.json`.
async fn fetch_after_results(
    s: &Shared,
    http: &reqwest::Client,
    job: JobId,
    ws: &Path,
) -> Result<(), String> {
    let (base, _, token) = control::device_ctx(s, http)
        .await
        .map_err(|e| e.to_string())?;
    let r = http
        .get(format!("{base}/v1/jobs/{job}/after-results"))
        .bearer_auth(token)
        .send()
        .await
        .map_err(|e| e.to_string())?;
    let results: std::collections::BTreeMap<uuid::Uuid, serde_json::Value> = control::decode(r)
        .await
        .map_err(|e| format!("results of earlier steps: {e}"))?;
    let dir = ws.join("in").join(nc_core::job::AFTER_DIR);
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    for (id, value) in results {
        // Keys are parsed as UUIDs, so a file name never leaves the directory.
        let bytes = serde_json::to_vec(&value).map_err(|e| e.to_string())?;
        std::fs::write(dir.join(format!("{id}.json")), bytes).map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// A job's package environment: its folder under `/nc/in` and the manifest of its archive.
type PackageInput = (&'static str, String);
/// An object that goes to the engine's disk: its name and manifest.
type LargeObject = (String, String);

/// Copy an object of the local store into a job's folder.
async fn materialize_object(s: &Shared, hash: &str, dest: PathBuf) -> Result<(), String> {
    let (cas, hash) = (s.cas.clone(), hash.to_string());
    tokio::task::spawn_blocking(move || {
        let h = nc_core::Hash32::from_hex(&hash).map_err(|e| e.to_string())?;
        let m = cas.get_manifest(&h).map_err(|e| e.to_string())?;
        cas.materialize(&m, &dest).map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| e.to_string())?
}

/// "Copying model: 1.2 GB of 3.1 GB (38%)": the app reads the amounts and the share from it.
fn copying(what: &str, (done, total): (u64, u64)) -> String {
    let gb = |b: u64| format!("{:.1} GB", b as f64 / 1e9);
    let share = (done as f64 / total.max(1) as f64 * 100.0) as u64;
    if total < 1_000_000_000 {
        let mb = |b: u64| format!("{} MB", b / 1_000_000);
        return format!("Copying {what}: {} of {} ({share}%)", mb(done), mb(total));
    }
    format!("Copying {what}: {} of {} ({share}%)", gb(done), gb(total))
}

fn set_preparing(s: &Shared, job: JobId, what: Option<String>) {
    if let Some(t) = s.executor.tasks.lock().get_mut(&job) {
        t.preparing = what;
    }
}

/// Fetch every object input of `job` from its holders into the local store and copy it to
/// `ws/in/objects/<name>`, except large ones that are kept on the engine's disk (ADR-0035):
/// those are returned. A job's package environment (ADR-0029) stays an archive in the store
/// and is returned; this computer then counts as a holder of it, so the group's next job here
/// needs no transfer. Also returns the bytes that crossed the network.
async fn fetch_object_inputs(
    s: &Shared,
    http: &reqwest::Client,
    job: JobId,
    ws: &Path,
) -> Result<(u64, Option<PackageInput>, Vec<LargeObject>), String> {
    let (base, _, token) = control::device_ctx(s, http)
        .await
        .map_err(|e| e.to_string())?;
    let r = http
        .get(format!("{base}/v1/jobs/{job}/inputs"))
        .bearer_auth(token)
        .send()
        .await
        .map_err(|e| e.to_string())?;
    let objects: Vec<nc_api::control::ObjectView> = control::decode(r)
        .await
        .map_err(|e| format!("object inputs: {e}"))?;
    let fabric = s.fabric.read().clone().ok_or("peer fabric not running")?;
    let mut wire = 0;
    let mut packages = None;
    let mut large = Vec::new();
    for o in objects {
        let progress = Arc::new(nc_transfer::FetchProgress::default());
        let st = {
            let fetch = nc_transfer::fetch_tracked(
                &fabric,
                &s.cas,
                &o.holders,
                &o.manifest_hash,
                progress.clone(),
            );
            tokio::pin!(fetch);
            loop {
                tokio::select! {
                    r = &mut fetch => break r,
                    _ = tokio::time::sleep(Duration::from_secs(1)) => {
                        let what = if o.mount.is_some() { "packages" } else { &o.name };
                        set_preparing(s, job, progress.bytes().map(|b| copying(what, b)));
                    }
                }
            }
        };
        set_preparing(s, job, None);
        let st = st.map_err(|e| format!("object {}: {e}", o.name))?;
        wire += st.bytes_on_wire;
        if let Some(m) = o.mount.as_deref() {
            use nc_core::environment::{NODE_MOUNT, PYTHON_MOUNT};
            let mount = [PYTHON_MOUNT, NODE_MOUNT]
                .into_iter()
                .find(|k| *k == m)
                .ok_or_else(|| format!("object {}: unexpected mount {m:?}", o.name))?;
            // Best effort: without it this computer simply fetches the environment again.
            let r: Result<nc_api::control::ObjectView, _> = post_json(
                s,
                http,
                &format!("/v1/objects/{}/held", o.id),
                &nc_api::control::ObjectHeld {
                    manifest_hash: o.manifest_hash.clone(),
                },
            )
            .await;
            if let Err(e) = r {
                tracing::warn!(%job, object = %o.id, error = %e, "could not register as a holder of the environment");
            }
            packages = Some((mount, o.manifest_hash));
            continue;
        }
        let h = nc_core::Hash32::from_hex(&o.manifest_hash).map_err(|e| e.to_string())?;
        let m = s.cas.get_manifest(&h).map_err(|e| e.to_string())?;
        if crate::environments::suits(s, &m).await {
            large.push((o.name, o.manifest_hash));
            continue;
        }
        let dest = ws.join("in").join("objects").join(&o.name);
        materialize_object(s, &o.manifest_hash, dest).await?;
    }
    Ok((wire, packages, large))
}

/// Publish each directory under `ws/out/objects/` as a named object.
async fn publish_objects(
    s: &Shared,
    http: &reqwest::Client,
    job: JobId,
    epoch: Epoch,
    ws: &Path,
) -> Result<(), String> {
    let output = open_root(ws)
        .and_then(|root| root.open_dir_nofollow("out"))
        .map_err(|e| e.to_string())?;
    let root = match output.open_dir_nofollow("objects") {
        Ok(root) => root,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(format!("invalid object output directory: {e}")),
    };
    let entries = root.entries().map_err(|e| e.to_string())?;
    let mut names: Vec<String> = entries
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    for name in names {
        if !nc_core::job::valid_object_name(&name) {
            return Err(format!(
                "{name:?} is not a valid object name (a-z 0-9 . _ -)"
            ));
        }
        let (cas, dir) = (
            s.cas.clone(),
            root.open_dir_nofollow(&name).map_err(|e| e.to_string())?,
        );
        let meta = serde_json::json!({ "object": name, "job": job, "epoch": epoch.0, "created_at": Utc::now() });
        let (hash, size) = tokio::task::spawn_blocking(move || -> Result<_, String> {
            let (m, stats) = cas.ingest_open_dir(&dir, meta).map_err(|e| e.to_string())?;
            Ok((
                cas.put_manifest(&m).map_err(|e| e.to_string())?,
                stats.logical_bytes,
            ))
        })
        .await
        .map_err(|e| e.to_string())??;
        let _: nc_api::control::ObjectView = post_json(
            s,
            http,
            &format!("/v1/executions/{job}/{}/objects", epoch.0),
            &nc_api::control::ObjectRegistration {
                name: name.clone(),
                manifest_hash: hash.to_hex(),
                size_bytes: size,
            },
        )
        .await
        .map_err(|e| format!("{name}: {e}"))?;
        tracing::info!(%job, object = %name, bytes = size, "object published");
    }
    Ok(())
}

/// The workload's last output line (for errors that end an execution early).
fn last_output(s: &Shared, job: JobId) -> String {
    s.executor
        .tasks
        .lock()
        .get(&job)
        .and_then(|t| t.pending_logs.back().cloned())
        .unwrap_or_else(|| "no output".into())
}

/// Why the task was stopped, if it was (owner revocation, abort, fencing).
fn stopped_because(s: &Shared, job: JobId) -> Option<String> {
    s.executor.tasks.lock().get(&job).and_then(|t| {
        t.stop_reason
            .as_ref()
            .map(|(_, why)| format!("destination stopped: {why}"))
    })
}

// ---------------------------------------------------------------- files

/// Put `dir` first on a colon-separated search path in the workload's environment.
fn prepend_path(env: &mut std::collections::BTreeMap<String, String>, var: &str, dir: &str) {
    let path = env.entry(var.into()).or_default();
    if !path.is_empty() {
        path.insert(0, ':');
    }
    path.insert_str(0, dir);
}

fn write_json_atomic(dir: &Path, name: &str, v: &serde_json::Value) {
    let tmp = dir.join(format!("{name}.tmp"));
    if std::fs::write(&tmp, v.to_string()).is_ok() {
        let _ = std::fs::rename(&tmp, dir.join(name));
    }
}

/// Publish the lease deadline to the in-sandbox supervisor (`/nc/control/lease.json`).
fn write_lease_file(ws: &Path, deadline: Instant, epoch: Epoch) {
    let remaining = deadline
        .saturating_duration_since(Instant::now())
        .as_secs_f64();
    let unix_now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0);
    write_json_atomic(
        &ws.join("control"),
        "lease.json",
        &serde_json::json!({ "deadline_unix": unix_now + remaining, "epoch": epoch.0 }),
    );
}

/// Periodically sample container usage into the `utilized` capacity layer.
pub async fn usage_loop(s: Shared, cancel: CancellationToken) {
    loop {
        tokio::select! {
            _ = cancel.cancelled() => break,
            _ = tokio::time::sleep(Duration::from_secs(10)) => {}
        }
        let Some(sb) = s.executor.sandbox() else {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn says_how_much_of_a_file_is_here() {
        assert_eq!(
            copying("model", (1_200_000_000, 3_098_972_056)),
            "Copying model: 1.2 GB of 3.1 GB (38%)"
        );
        assert_eq!(
            copying("packages", (55_000_000, 222_095_360)),
            "Copying packages: 55 MB of 222 MB (24%)"
        );
        assert_eq!(copying("empty", (0, 0)), "Copying empty: 0 MB of 0 MB (0%)");
    }

    /// A host that restarts (an update, its computer asleep) leaves no hole in a job's log and
    /// charts: what a failed renewal carried is sent again, in order, the newest first to stay.
    #[test]
    fn what_a_failed_renewal_carried_is_kept() {
        let line = |i: usize| i.to_string();
        let mut logs: VecDeque<String> = (0..130).map(line).collect();
        let sent = newest_lines(&mut logs);
        assert_eq!(sent.len(), LOGS_PER_RENEWAL);
        assert_eq!((sent[0].as_str(), sent[99].as_str()), ("30", "129"));
        assert!(logs.is_empty());

        logs.extend((130..133).map(line));
        put_back(&mut logs, sent, MAX_PENDING_LOGS);
        assert!(
            logs.iter()
                .eq((30..133).map(line).collect::<Vec<_>>().iter())
        );

        let mut few: VecDeque<u32> = (5..9).collect();
        put_back(&mut few, (0..5).collect(), 6);
        assert_eq!(few, [3, 4, 5, 6, 7, 8]);
    }

    /// A job that ends while a renewal is on its way keeps the last points of its charts.
    #[tokio::test]
    async fn a_renewal_on_its_way_arrives_before_the_job_reports_its_end() {
        let arrived = Arc::new(Mutex::new(Vec::new()));
        let on_its_way = Arc::new(tokio::sync::Notify::new());
        let stop = CancellationToken::new();
        let renewals = Renewals::start(&stop, |ending| {
            let (arrived, on_its_way) = (arrived.clone(), on_its_way.clone());
            tokio::spawn(async move {
                for n in 0.. {
                    if ending.is_cancelled() {
                        break;
                    }
                    // The request: what it carries is in nobody's queue meanwhile.
                    on_its_way.notify_one();
                    tokio::time::sleep(Duration::from_millis(200)).await;
                    arrived.lock().push(n);
                }
            })
        });
        on_its_way.notified().await;
        renewals.finish().await;
        assert_eq!(*arrived.lock(), [0], "the one on its way, and no other");
        assert!(!stop.is_cancelled(), "the job itself was not stopped");
    }

    /// A grant seen by two polls before its admission finished starts once: the second poll
    /// finds the claim (the job is in neither `tasks` nor running yet).
    #[test]
    fn a_grant_is_claimed_for_starting_once() {
        let dir = tempfile::tempdir().unwrap();
        let e = Executor::new(dir.path(), "owner".into(), "test");
        let job = JobId::new();
        assert!(e.claim_start(job), "first poll starts it");
        assert!(
            !e.claim_start(job),
            "a second poll during admission does not"
        );
        // Admission refused it: the claim ends and a later grant may start it again.
        e.starting.lock().remove(&job);
        assert!(e.claim_start(job));
    }

    /// The proxy's allow-list follows the owner's settings, not the job, so a package install
    /// and a network job running together share one proxy without replacing it.
    /// On Linux the folders a job made belong to the sandbox user, and [`clear_dir`] alone
    /// leaves them on the disk. Runs a real job: skipped, with a message, without Docker or the
    /// Python environment (CI builds it).
    #[tokio::test]
    async fn folders_that_earlier_jobs_left_are_deleted_when_the_agent_starts() {
        const IMAGE: &str = "ncompute/worker-python:3.12-cpu";
        let sandbox = match Sandbox::connect().await {
            Ok(s) if s.has_image(IMAGE).await => s,
            _ => {
                eprintln!("skipping: Docker or {IMAGE} is missing");
                return;
            }
        };
        let data = tempfile::tempdir().unwrap();
        let owner = format!("nc-agent-tests-left-{}", std::process::id());
        let executor = Executor::new(data.path(), owner.clone(), "starting");
        let folders = ["a-e1", "b-e2"].map(|name| executor.work_root.join(name));
        for (n, ws) in folders.iter().enumerate() {
            nc_executor::prepare_workspace(ws).unwrap();
            let script = "import os\nos.makedirs('/nc/out/objects/model')\n\
                          open('/nc/out/objects/model/weights', 'w').write('left')\n";
            std::fs::write(ws.join("in").join("main.py"), script).unwrap();
            let task = sandbox
                .launch(&SandboxSpec {
                    name: format!("{owner}-{n}"),
                    image: IMAGE.into(),
                    args: vec!["/nc/in/main.py".into()],
                    env: Default::default(),
                    job_id: format!("left-{n}"),
                    epoch: 1,
                    cpu_millicores: 1000,
                    memory_bytes: 256 << 20,
                    pids_limit: 64,
                    gpu_uuid: None,
                    gpu_memory_fraction: None,
                    network: nc_executor::NetworkAccess::None,
                    workspace: ws.clone(),
                    volumes: vec![],
                    scratch: false,
                    owner: owner.clone(),
                })
                .await
                .unwrap();
            let exit = sandbox.wait(&task.container_id).await.unwrap();
            sandbox.remove(&task.container_id).await.unwrap();
            assert_eq!(exit.exit_code, 0);
            assert!(ws.join("out/objects/model/weights").is_file());
        }
        #[cfg(target_os = "linux")]
        {
            use std::os::unix::fs::MetadataExt;
            // Root deletes everything.
            if std::fs::metadata(data.path()).unwrap().uid() != 0 {
                clear_dir(&executor.work_root);
                assert!(folders.iter().all(|ws| ws.exists()));
            }
        }

        executor.attach(sandbox.clone()).await;
        for _ in 0..300 {
            if folders.iter().all(|ws| !ws.exists()) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        assert!(folders.iter().all(|ws| !ws.exists()));
        assert!(executor.work_root.is_dir() && executor.available());
        assert!(sandbox.list_managed(&owner).await.unwrap().is_empty());
    }

    #[test]
    fn the_proxy_allow_list_depends_on_the_owner_only() {
        let mut w = nc_core::policy::SharingPolicy::default().workloads;
        let registries = ["pypi.org", "files.pythonhosted.org", "registry.npmjs.org"];
        w.allow_package_installs = true;
        assert_eq!(proxy_allow(&w), registries);
        w.allow_network = true;
        assert!(
            proxy_allow(&w).is_empty(),
            "network to anywhere stays anywhere"
        );
        w.egress_allow = vec!["huggingface.co".into(), "pypi.org".into()];
        assert_eq!(
            proxy_allow(&w),
            [
                "huggingface.co",
                "pypi.org",
                "files.pythonhosted.org",
                "registry.npmjs.org"
            ]
        );
        w.allow_package_installs = false;
        assert_eq!(proxy_allow(&w), ["huggingface.co", "pypi.org"]);
    }
}
