//! Workload placement (`docs/architecture/06-scheduling.md` §3).
//!
//! Two stages: **hard filters** (any failure removes a device, with a reason), then
//! **scoring** by estimated completion time (ECT) times penalty factors. Every decision
//! carries a full explanation: why each device was filtered, and every score term of every
//! eligible device. Pure and deterministic; the control plane supplies a snapshot.

use chrono::NaiveDateTime;
use nc_core::DeviceId;
use nc_core::health::{AdmissionPolicy, Confidence, HealthState};
use nc_core::job::{ExecutionMode, JobSpec, STANDARD_IMAGES};
use nc_core::net::LinkEstimate;
use nc_core::policy::SharingPolicy;
use nc_core::resources::{CapacityView, FitFailure};
use serde::Serialize;

/// Conservative bandwidth assumption when no link has been measured yet (Mbit/s).
pub const FALLBACK_MBPS: f32 = 20.0;
/// Assumed container start time when the image is not known to be cached (s).
pub const COLD_START_S: f64 = 8.0;
pub const WARM_START_S: f64 = 1.0;
/// Devices closer than this to their critical temperature receive no work (hard filter).
pub const MIN_HEADROOM_C: f32 = 10.0;
/// Below this headroom the thermal penalty grows linearly to `MAX_HEADROOM_PENALTY`.
pub const COMFORT_HEADROOM_C: f32 = 25.0;
pub const MAX_HEADROOM_PENALTY: f64 = 0.5;

/// Distance to the critical temperature per subsystem (°C), from the device's heartbeat.
/// Empty = no temperatures exposed (the confidence penalty covers that case).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Headroom {
    pub cpu_c: Option<f32>,
    pub gpus_c: Vec<(u32, f32)>,
}

impl Headroom {
    /// Headroom that matters for a job: the CPU, and the GPU it would get.
    pub fn relevant(&self, gpu: Option<u32>) -> Option<f32> {
        let g = gpu.and_then(|i| self.gpus_c.iter().find(|(x, _)| *x == i).map(|(_, h)| *h));
        match (self.cpu_c, g) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        }
    }
}

/// One device as the scheduler sees it.
#[derive(Debug, Clone)]
pub struct Candidate {
    pub device_id: DeviceId,
    pub name: String,
    /// Its processor type, as it reported it ("x86_64", "aarch64").
    pub arch: String,
    pub online: bool,
    pub health: HealthState,
    pub confidence: Confidence,
    /// What the device's health admits, as the device reported it (None: an older agent; the
    /// health state alone decides).
    pub admission: Option<AdmissionPolicy>,
    pub policy: SharingPolicy,
    /// Capacity with `reserved` = resources of work already granted to this device.
    pub capacity: CapacityView,
    pub sandbox_available: bool,
    pub job_workspaces: bool,
    /// Its agent can connect a helper job to the training it helps.
    pub teams: bool,
    pub image_cached: Option<bool>,
    pub on_battery: bool,
    /// The owner is using the computer and game mode or share-only-while-away holds back
    /// shared work: the reason the device reported.
    pub owner_busy: Option<String>,
    /// Measured link from the job's data (its checkpoint holders) to this device, as
    /// reported by this device's probes and transfers. `None` = not measured.
    pub link: Option<LinkEstimate>,
    /// This device already holds the job's data (e.g. a checkpoint replica): no transfer.
    pub holds_inputs: bool,
    /// Relative speed for this workload class (1.0 = reference). `None` = unknown.
    pub relative_speed: Option<f64>,
    /// Fraction of recent executions that ended without infrastructure failure (0..=1).
    pub reliability: f32,
    /// Set when the device recently lost a lease and has not been heard from since.
    pub suspect: Option<String>,
    /// Set when the packages the job lists are not there for this device's processor type.
    pub packages_missing: Option<String>,
    /// Set when this device turned this job down a moment ago for a passing reason (no room
    /// right now, owner busy): it is asked again once the back-off ends.
    pub declined: Option<String>,
    /// Executions currently granted to this device.
    pub active_jobs: u32,
    /// Device-local wall clock, for availability windows.
    pub local_time: NaiveDateTime,
    /// Thermal headroom (Phase 10: temperature-aware placement).
    pub headroom: Headroom,
}

#[derive(Debug, Clone)]
pub struct JobRequest<'a> {
    pub spec: &'a JobSpec,
    /// Devices this job must not use (previous rejections or failures).
    pub excluded: &'a [DeviceId],
    /// Device that submitted the job (LOCAL / REMOTE semantics).
    pub submitter_device: Option<DeviceId>,
    /// Bytes of data (inputs or the checkpoint to restore) that must reach the executing
    /// device unless it already holds them.
    pub input_bytes: u64,
}

#[derive(Debug, Clone, Default, Serialize, PartialEq)]
pub struct ScoreTerms {
    pub queue_s: f64,
    pub transfer_s: f64,
    pub startup_s: f64,
    pub compute_s: f64,
    pub ect_s: f64,
    pub thermal_penalty: f64,
    pub utilization_penalty: f64,
    pub reliability_penalty: f64,
    pub confidence_penalty: f64,
    pub preference_bonus: f64,
    pub score: f64,
    /// The transfer term used a measured link (otherwise the fallback assumption).
    pub link_measured: bool,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct CandidateEval {
    pub device_id: DeviceId,
    pub name: String,
    pub eligible: bool,
    /// Hard-filter failures (empty when eligible).
    pub rejections: Vec<String>,
    pub gpu_index: Option<u32>,
    pub terms: Option<ScoreTerms>,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Decision {
    pub chosen: Option<DeviceId>,
    pub gpu_index: Option<u32>,
    pub mode: ExecutionMode,
    pub summary: String,
    pub candidates: Vec<CandidateEval>,
}

/// Work a WARM device may still take (`04-telemetry-and-health.md` §3): checkpointable,
/// or estimated to finish within `WARM_MAX_MINUTES`.
pub const WARM_MAX_MINUTES: u64 = 10;

pub fn warm_admissible(spec: &JobSpec) -> bool {
    spec.checkpoint.adapter.is_migratable()
        || spec
            .estimate
            .reference_runtime_s
            .is_some_and(|s| s <= WARM_MAX_MINUTES * 60)
}

/// What the job itself rules out: the computers its submitter chose or avoids, its mode, the
/// processor type it needs.
fn unwanted(req: &JobRequest<'_>, c: &Candidate) -> Vec<String> {
    let spec = req.spec;
    let mut why = Vec::new();
    let only = &spec.placement.only_devices;
    if !only.is_empty() && !only.contains(&c.device_id) {
        why.push("not one of the computers chosen for this job".into());
    } else if spec.placement.avoid_devices.contains(&c.device_id) {
        why.push("avoided by submitter".into());
    }
    if let Some(pin) = spec.placement.pin_device
        && pin != c.device_id
    {
        why.push("job is pinned to another device".into());
    }
    match spec.mode {
        ExecutionMode::Local if req.submitter_device != Some(c.device_id) => {
            why.push("LOCAL mode: not the submitting device".into())
        }
        ExecutionMode::Remote if req.submitter_device == Some(c.device_id) => {
            why.push("REMOTE mode: submitting device excluded".into())
        }
        _ => {}
    }
    if let Some(arch) = &spec.placement.arch
        && *arch != c.arch
    {
        why.push(format!("needs {} processor", arch_label(arch)));
    }
    why
}

/// A processor type in words, with its article: "an ARM".
pub fn arch_label(arch: &str) -> String {
    match arch {
        "x86_64" => "an Intel or AMD".into(),
        "aarch64" => "an ARM".into(),
        other => format!("a {other}"),
    }
}

/// Whether this device could run the job at some point, whatever it is doing now: nothing in
/// the job rules it out and it has the kind of hardware the job needs.
pub fn could_run(req: &JobRequest<'_>, c: &Candidate) -> bool {
    unwanted(req, c).is_empty()
        && !req.excluded.contains(&c.device_id)
        && (!req.spec.requires_gpu() || !c.capacity.gpus.is_empty())
}

/// Hard filters. Returns the GPU index to use when a GPU is requested.
fn filter(req: &JobRequest<'_>, c: &Candidate) -> Result<Option<u32>, Vec<String>> {
    let spec = req.spec;
    let p = &c.policy;
    let mut why = Vec::new();
    if let Some(why_suspect) = &c.suspect {
        why.push(why_suspect.clone());
    }
    if !c.online {
        why.push("offline".into());
    }
    if req.excluded.contains(&c.device_id) {
        why.push("excluded after a previous rejection or failure".into());
    }
    if let Some(declined) = &c.declined {
        why.push(declined.clone());
    }
    why.extend(unwanted(req, c));
    if let Some(missing) = &c.packages_missing {
        why.push(missing.clone());
    }
    if !p.enabled {
        why.push("owner has sharing disabled".into());
    } else if !p.availability.is_open(c.local_time) {
        why.push("outside the owner's availability window".into());
    }
    if !p.workloads.image_allowed(&spec.image) {
        why.push(format!("image {} not in owner allow-list", spec.image));
    }
    // A computer gets these from the group or its owner, not on the way to a job.
    if spec.image.starts_with(STANDARD_IMAGES) && c.image_cached != Some(true) {
        why.push(format!("job environment {} is not ready", spec.image));
    }
    if spec.network && !p.workloads.allow_network {
        why.push("owner does not allow network access".into());
    }
    // Only this setting: an agent from before package environments never reports it, and
    // would run the install without the egress proxy.
    if spec.installs.is_some() && !p.workloads.allow_package_installs {
        why.push("owner does not allow package installs".into());
    }
    if spec.requires_gpu() && !p.workloads.allow_gpu {
        why.push("owner does not allow GPU workloads".into());
    }
    if !c.sandbox_available {
        why.push("sandbox runtime (Docker) unavailable".into());
    }
    if (spec.project.is_some() || spec.collect_outputs) && !c.job_workspaces {
        why.push("update this computer to use job workspaces".into());
    }
    // A device that reports its own rule is held to that rule, not to its worst part: a hot
    // graphics card takes no GPU work (`blocked_gpus`) and leaves processor work alone.
    let admits = match &c.admission {
        Some(a) => a.allow_new_work,
        None => c.health.admits_new_work(),
    };
    if !admits {
        why.push(format!("health {}", c.health));
    } else if let Some(a) = &c.admission {
        // What it would refuse when the grant arrives.
        if !a.admits_job(spec) {
            why.push(match a.max_new_job_minutes {
                Some(m) => {
                    format!("health admits only checkpointable or short (< {m} min) jobs right now")
                }
                None => "health admits only checkpointable jobs right now".into(),
            });
        }
    } else if c.health == HealthState::Warm && !warm_admissible(spec) {
        why.push("WARM device admits only checkpointable or short (< 10 min) jobs".into());
    }
    if let Some(busy) = &c.owner_busy {
        why.push(busy.clone());
    }
    if c.on_battery && !p.power.allow_on_battery {
        why.push("on battery; owner disallows".into());
    }
    if c.reliability < 0.5 {
        why.push(format!(
            "reliability {:.0}% below 50% floor",
            c.reliability * 100.0
        ));
    }
    let gpu = match c.capacity.fits(&spec.resources) {
        Ok(g) => g,
        // A card its health rule holds back is reported as not shared for now.
        Err(FitFailure::GpuNotShared { index })
            if c.admission
                .as_ref()
                .is_some_and(|a| a.blocked_gpus.contains(&index)) =>
        {
            // With `allow_new_work` off, the reason is there already.
            if admits {
                why.push(format!("gpu{index} held back by its health"));
            }
            None
        }
        Err(f) => {
            why.push(f.to_string());
            None
        }
    };
    if let Some(h) = c.headroom.relevant(gpu)
        && h < MIN_HEADROOM_C
    {
        why.push(format!(
            "thermal headroom {h:.0} °C < {MIN_HEADROOM_C:.0} °C to critical"
        ));
    }
    if why.is_empty() { Ok(gpu) } else { Err(why) }
}

fn score(req: &JobRequest<'_>, c: &Candidate, gpu: Option<u32>) -> ScoreTerms {
    let spec = req.spec;
    let reference = spec.estimate.reference_runtime_s.map(|s| s as f64);
    let speed = c.relative_speed.unwrap_or(1.0).max(0.05);
    let compute_s = reference.map_or(0.0, |r| r / speed);
    let queue_s = f64::from(c.active_jobs) * reference.unwrap_or(30.0) * 0.5;
    let is_local = req.submitter_device == Some(c.device_id);
    let link_measured = c.link.is_some_and(|l| l.throughput_mbps.is_some());
    let transfer_s = if is_local || c.holds_inputs || req.input_bytes == 0 {
        0.0
    } else {
        c.link
            .unwrap_or(LinkEstimate {
                rtt_ms: 100.0,
                ..LinkEstimate::LOCAL
            })
            .transfer_seconds(req.input_bytes, 3, FALLBACK_MBPS)
    };
    let startup_s = if c.image_cached == Some(true) {
        WARM_START_S
    } else {
        COLD_START_S
    };
    let ect_s = queue_s + transfer_s + startup_s + compute_s;

    // Temperature-aware: WARM costs a fixed 0.25; low headroom costs up to 0.5, so of two
    // otherwise equal devices the cooler one wins.
    let state_penalty: f64 = match c.health {
        HealthState::Warm => 0.25,
        _ => 0.0,
    };
    let headroom_penalty = c.headroom.relevant(gpu).map_or(0.0, |h| {
        f64::from(
            ((COMFORT_HEADROOM_C - h) / (COMFORT_HEADROOM_C - MIN_HEADROOM_C)).clamp(0.0, 1.0),
        ) * MAX_HEADROOM_PENALTY
    });
    let thermal_penalty = state_penalty.max(headroom_penalty);
    let cpu = &c.capacity.cpu_millicores;
    let utilization_penalty = if cpu.contributed > 0 {
        0.5 * (cpu.reserved as f64 / cpu.contributed as f64).min(1.0)
    } else {
        0.5
    };
    let reliability_penalty = f64::from(1.0 - c.reliability.clamp(0.0, 1.0));
    let confidence_penalty = match c.confidence {
        Confidence::High | Confidence::Medium => 0.0,
        Confidence::Low => 0.15,
        Confidence::None => 0.3,
    };
    let preference_bonus = if spec.placement.prefer_device == Some(c.device_id) {
        0.3
    } else {
        0.0
    };
    let factor =
        (1.0 + thermal_penalty + utilization_penalty + reliability_penalty + confidence_penalty
            - preference_bonus)
            .max(0.1);
    ScoreTerms {
        queue_s,
        transfer_s,
        startup_s,
        compute_s,
        ect_s,
        thermal_penalty,
        utilization_penalty,
        reliability_penalty,
        confidence_penalty,
        preference_bonus,
        score: ect_s.max(0.1) * factor,
        link_measured,
    }
}

/// Place one job. Lower score wins; ties break on more free CPU, then device id.
pub fn place(req: &JobRequest<'_>, candidates: &[Candidate]) -> Decision {
    let mode = req.spec.mode;
    if mode == ExecutionMode::Distributed || req.spec.partitions.is_some_and(|p| p > 1) {
        return Decision {
            chosen: None,
            gpu_index: None,
            mode: ExecutionMode::Distributed,
            summary: "a DISTRIBUTED job is not placed itself: it runs as partition jobs".into(),
            candidates: Vec::new(),
        };
    }
    let mut evals: Vec<CandidateEval> = candidates
        .iter()
        .map(|c| match filter(req, c) {
            Ok(gpu) => CandidateEval {
                device_id: c.device_id,
                name: c.name.clone(),
                eligible: true,
                rejections: Vec::new(),
                gpu_index: gpu,
                terms: Some(score(req, c, gpu)),
            },
            Err(why) => CandidateEval {
                device_id: c.device_id,
                name: c.name.clone(),
                eligible: false,
                rejections: why,
                gpu_index: None,
                terms: None,
            },
        })
        .collect();
    let free_cpu = |id: DeviceId| {
        candidates
            .iter()
            .find(|c| c.device_id == id)
            .map_or(0, |c| c.capacity.cpu_millicores.schedulable())
    };
    evals.sort_by(|a, b| match (&a.terms, &b.terms) {
        (Some(x), Some(y)) => x
            .score
            .total_cmp(&y.score)
            .then_with(|| free_cpu(b.device_id).cmp(&free_cpu(a.device_id)))
            .then_with(|| a.device_id.cmp(&b.device_id)),
        (Some(_), None) => std::cmp::Ordering::Less,
        (None, Some(_)) => std::cmp::Ordering::Greater,
        (None, None) => a.name.cmp(&b.name),
    });
    let best = evals.first().filter(|e| e.eligible).cloned();
    let eligible = evals.iter().filter(|e| e.eligible).count();
    let summary = match &best {
        Some(b) => {
            let t = b.terms.as_ref().map_or(0.0, |t| t.ect_s);
            let local = req.submitter_device == Some(b.device_id);
            format!(
                "{} on {} (ECT {:.1} s; {} of {} devices eligible)",
                if local { "LOCAL" } else { "REMOTE" },
                b.name,
                t,
                eligible,
                evals.len()
            )
        }
        None => {
            // Name why, for the first few devices: "no eligible device among 2: a (offline);
            // b (health THROTTLING)". The full list is in `candidates`. Devices the job itself
            // rules out are only counted, unless there is no other; online ones come first.
            let of = |e: &CandidateEval| candidates.iter().find(|c| c.device_id == e.device_id);
            let mut named: Vec<&CandidateEval> = evals
                .iter()
                .filter(|e| of(e).is_some_and(|c| unwanted(req, c).is_empty()))
                .collect();
            if named.is_empty() {
                named = evals.iter().collect();
            }
            named.sort_by_key(|e| !of(e).is_some_and(|c| c.online));
            named.truncate(3);
            let mut why: Vec<String> = named
                .iter()
                .map(|e| format!("{} ({})", e.name, e.rejections.join("; ")))
                .collect();
            if evals.len() > named.len() {
                why.push(format!("{} more", evals.len() - named.len()));
            }
            if why.is_empty() {
                "no eligible device among 0".to_string()
            } else {
                format!(
                    "no eligible device among {}: {}",
                    evals.len(),
                    why.join("; ")
                )
            }
        }
    };
    let resolved_mode = match &best {
        Some(b) if req.submitter_device == Some(b.device_id) => ExecutionMode::Local,
        Some(_) => ExecutionMode::Remote,
        None => mode,
    };
    Decision {
        chosen: best.as_ref().map(|b| b.device_id),
        gpu_index: best.and_then(|b| b.gpu_index),
        mode: resolved_mode,
        summary,
        candidates: evals,
    }
}

mod split;
pub use split::{PER_PARTITION_S, SPLIT_MARGIN, SplitChoice, choose_partitions};

#[cfg(test)]
mod tests;
