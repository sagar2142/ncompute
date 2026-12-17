use super::*;
use chrono::NaiveDate;
use nc_core::job::{CheckpointAdapterKind, CheckpointSpec, PlacementHints, WorkEstimate};
use nc_core::resources::{GpuCapacity, GpuRequirement, Layers, ResourceRequest};
use std::collections::BTreeMap;

fn layers(contributed: u64, reserved: u64) -> Layers {
    Layers {
        physical: contributed * 2,
        available: contributed * 2,
        contributed,
        reserved,
        utilized: 0,
    }
}

fn candidate(name: &str) -> Candidate {
    let policy = SharingPolicy {
        enabled: true,
        ..Default::default()
    };
    Candidate {
        device_id: DeviceId::new(),
        name: name.into(),
        arch: "x86_64".into(),
        online: true,
        health: HealthState::Healthy,
        confidence: Confidence::High,
        policy,
        capacity: CapacityView {
            cpu_millicores: layers(8000, 0),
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
        local_time: NaiveDate::from_ymd_opt(2026, 11, 23)
            .unwrap()
            .and_hms_opt(12, 0, 0)
            .unwrap(),
        headroom: Headroom::default(),
    }
}

fn spec() -> JobSpec {
    JobSpec {
        name: "t".into(),
        image: "ncompute/worker-python:3.12-cpu".into(),
        command: vec![],
        env: BTreeMap::new(),
        resources: ResourceRequest {
            cpu_millicores: 2000,
            memory_bytes: 1 << 30,
            ..Default::default()
        },
        checkpoint: CheckpointSpec::default(),
        inputs: vec![],
        mode: ExecutionMode::Auto,
        placement: PlacementHints::default(),
        estimate: WorkEstimate::default(),
        max_retries: 1,
        network: false,
        partitions: None,
        reduce: false,
        objects: vec![],
        inline_files: BTreeMap::new(),
        project: None,
        plan: None,
        max_partitions: None,
        collect_outputs: false,
        priority: Default::default(),
        packages: None,
        installs: None,
        after: vec![],
        service: None,
        team: None,
    }
}

fn req(spec: &JobSpec) -> JobRequest<'_> {
    JobRequest {
        spec,
        excluded: &[],
        submitter_device: None,
        input_bytes: 0,
    }
}

#[test]
fn filters_explain_every_rejection() {
    let mut off = candidate("off");
    off.policy.enabled = false;
    let mut hot = candidate("hot");
    hot.health = HealthState::Throttling;
    let mut small = candidate("small");
    small.capacity.cpu_millicores = layers(1000, 0);
    let mut nodocker = candidate("nodocker");
    nodocker.sandbox_available = false;
    let ok = candidate("ok");
    let s = spec();
    let d = place(&req(&s), &[off, hot, small, nodocker, ok.clone()]);
    assert_eq!(d.chosen, Some(ok.device_id));
    let why = |n: &str| {
        d.candidates
            .iter()
            .find(|c| c.name == n)
            .unwrap()
            .rejections
            .join("; ")
    };
    assert!(why("off").contains("sharing disabled"));
    assert!(why("hot").contains("THROTTLING"));
    assert!(why("small").contains("cpu"));
    assert!(why("nodocker").contains("sandbox"));
}

/// Ncompute's own job environments come from the group or the release page, so a computer has to
/// have them first. Any other image is fetched when the job starts.
#[test]
fn a_job_environment_must_be_there() {
    let mut without = candidate("without");
    without.image_cached = Some(false);
    without.policy.workloads.allowed_images = vec!["*".into()];
    let mut s = spec();
    let d = place(&req(&s), std::slice::from_ref(&without));
    assert_eq!(
        d.candidates[0].rejections,
        ["job environment ncompute/worker-python:3.12-cpu is not ready"]
    );
    let with = candidate("with");
    let d = place(&req(&s), &[without.clone(), with.clone()]);
    assert_eq!(d.chosen, Some(with.device_id));
    s.image = "python:3.12-slim".into();
    assert_eq!(
        place(&req(&s), &[without.clone()]).chosen,
        Some(without.device_id)
    );
}

#[test]
fn installing_packages_needs_the_owners_permission() {
    let plain = candidate("plain");
    let mut installs = candidate("installs");
    installs.policy.workloads.allow_package_installs = true;
    let mut network = candidate("network");
    network.policy.workloads.allow_network = true;
    let mut s = spec();
    s.installs = Some(nc_core::environment::EnvironmentKind::Python);
    let d = place(&req(&s), &[plain.clone(), installs.clone()]);
    assert_eq!(d.chosen, Some(installs.device_id));
    let why = d
        .candidates
        .iter()
        .find(|c| c.name == "plain")
        .unwrap()
        .rejections
        .join("; ");
    assert!(why.contains("does not allow package installs"), "{why}");
    // General network access does not: an older agent with it would install without the proxy.
    assert_eq!(
        place(&req(&s), &[plain.clone(), network.clone()]).chosen,
        None
    );
    // A job that only uses packages needs neither.
    s.installs = None;
    assert!(
        place(&req(&s), std::slice::from_ref(&plain))
            .chosen
            .is_some()
    );
}

#[test]
fn game_mode_holds_back_new_work() {
    let mut gaming = candidate("gaming");
    gaming.owner_busy = Some(nc_core::policy::OWNER_ACTIVE.into());
    let ok = candidate("ok");
    let s = spec();
    let d = place(&req(&s), &[gaming.clone(), ok.clone()]);
    assert_eq!(d.chosen, Some(ok.device_id));
    let rejected = d.candidates.iter().find(|c| c.name == "gaming").unwrap();
    assert!(!rejected.eligible);
    assert_eq!(
        rejected.rejections,
        vec![nc_core::policy::OWNER_ACTIVE.to_string()]
    );

    let d = place(&req(&s), &[gaming]);
    assert_eq!(d.chosen, None);
    assert!(d.summary.contains("owner is using"), "{}", d.summary);
}

#[test]
fn prefers_less_loaded_and_healthier_devices() {
    let mut busy = candidate("busy");
    busy.capacity.cpu_millicores = layers(8000, 6000);
    let idle = candidate("idle");
    let s = spec();
    assert_eq!(
        place(&req(&s), &[busy, idle.clone()]).chosen,
        Some(idle.device_id)
    );

    let mut warm = candidate("warm");
    warm.health = HealthState::Warm;
    let mut ck = spec();
    ck.checkpoint.adapter = CheckpointAdapterKind::Pytorch;
    let cool = candidate("cool");
    assert_eq!(
        place(&req(&ck), &[warm.clone(), cool.clone()]).chosen,
        Some(cool.device_id)
    );
    // A WARM device alone is acceptable for a checkpointable job or a short one,
    // not for a plain job of unknown length.
    assert_eq!(
        place(&req(&ck), std::slice::from_ref(&warm)).chosen,
        Some(warm.device_id)
    );
    assert_eq!(place(&req(&s), std::slice::from_ref(&warm)).chosen, None);
    let mut short = spec();
    short.estimate.reference_runtime_s = Some(120);
    assert_eq!(
        place(&req(&short), std::slice::from_ref(&warm)).chosen,
        Some(warm.device_id)
    );
    short.estimate.reference_runtime_s = Some(3600);
    assert_eq!(
        place(&req(&short), std::slice::from_ref(&warm)).chosen,
        None
    );
}

#[test]
fn a_gpu_in_trouble_leaves_processor_work_alone() {
    // The graphics card is held back, so the device's worst part is THROTTLING; its own rule
    // still takes processor work.
    let mut c = candidate("laptop");
    c.policy.workloads.allow_gpu = true;
    c.health = HealthState::Throttling;
    c.capacity.gpus = vec![GpuCapacity {
        index: 0,
        uuid: "GPU-test".into(),
        name: "RTX 4060 Laptop".into(),
        shared: false,
        compute_capability: None,
        cuda_driver_version: None,
        slot: layers(0, 0),
        vram_bytes: layers(0, 0),
    }];
    c.admission = Some(nc_core::health::AdmissionPolicy {
        allow_new_work: true,
        max_fraction_of_contribution: 1.0,
        only_checkpointable: false,
        max_new_job_minutes: None,
        concurrency_reduction: 0,
        blocked_gpus: vec![0],
    });
    let cpu = spec();
    assert_eq!(
        place(&req(&cpu), std::slice::from_ref(&c)).chosen,
        Some(c.device_id)
    );
    let mut gpu = spec();
    gpu.resources.gpu = Some(GpuRequirement {
        vram_bytes: 1 << 30,
        min_compute_capability: None,
        min_cuda_driver: None,
    });
    let d = place(&req(&gpu), std::slice::from_ref(&c));
    assert_eq!(d.chosen, None);
    assert_eq!(
        d.candidates[0].rejections,
        vec!["gpu0 held back by its health".to_string()]
    );

    // Trouble that stops everything is still named by the state, once.
    c.admission.as_mut().unwrap().allow_new_work = false;
    let d = place(&req(&gpu), std::slice::from_ref(&c));
    assert_eq!(
        d.candidates[0].rejections,
        vec!["health THROTTLING".to_string()]
    );
    assert_eq!(place(&req(&cpu), std::slice::from_ref(&c)).chosen, None);
}

#[test]
fn the_devices_own_admission_rule_decides_what_it_is_offered() {
    // HEALTHY, but its CPU temperature cannot be read: the agent takes only checkpointable work
    // and says so. Placement must not grant it a plain job it would only refuse.
    let mut blind = candidate("blind");
    blind.confidence = Confidence::None;
    blind.admission = Some(nc_core::health::AdmissionPolicy {
        allow_new_work: true,
        max_fraction_of_contribution: 0.5,
        only_checkpointable: true,
        max_new_job_minutes: None,
        concurrency_reduction: 0,
        blocked_gpus: vec![],
    });
    let mut plain = spec();
    plain.estimate.reference_runtime_s = Some(60);
    let d = place(&req(&plain), std::slice::from_ref(&blind));
    assert_eq!(d.chosen, None);
    assert_eq!(
        d.candidates[0].rejections,
        vec!["health admits only checkpointable jobs right now".to_string()]
    );
    let mut ck = spec();
    ck.checkpoint.adapter = CheckpointAdapterKind::Pytorch;
    assert_eq!(
        place(&req(&ck), std::slice::from_ref(&blind)).chosen,
        Some(blind.device_id)
    );

    // A limit on minutes admits short plain jobs, and the reason names the limit.
    blind.admission.as_mut().unwrap().max_new_job_minutes = Some(10);
    assert_eq!(
        place(&req(&plain), std::slice::from_ref(&blind)).chosen,
        Some(blind.device_id)
    );
    plain.estimate.reference_runtime_s = Some(3600);
    let d = place(&req(&plain), std::slice::from_ref(&blind));
    assert_eq!(
        d.candidates[0].rejections,
        vec!["health admits only checkpointable or short (< 10 min) jobs right now".to_string()]
    );

    // A reported policy replaces the WARM fallback: this WARM device admits everything.
    let mut warm = candidate("warm");
    warm.health = HealthState::Warm;
    warm.admission = Some(nc_core::health::AdmissionPolicy {
        only_checkpointable: false,
        ..blind.admission.clone().unwrap()
    });
    assert_eq!(
        place(&req(&plain), std::slice::from_ref(&warm)).chosen,
        Some(warm.device_id)
    );
}

#[test]
fn a_waiting_job_says_first_what_holds_back_the_computers_it_may_use() {
    let mut all: Vec<Candidate> = ["a", "b", "c", "d", "e"].map(candidate).into();
    all[3].online = false;
    let mut s = spec();
    s.placement.only_devices = vec![all[3].device_id, all[4].device_id];
    let failed_before = [all[4].device_id];
    let mut r = req(&s);
    r.excluded = &failed_before;
    assert_eq!(
        place(&r, &all).summary,
        "no eligible device among 5: e (excluded after a previous rejection or failure); \
         d (offline); 3 more"
    );
    // Nobody is left that the job may use: then why, for the others.
    let d = place(&r, &all[..3]);
    assert!(d.summary.contains("a (not one of"), "{}", d.summary);
}

#[test]
fn only_the_chosen_computers_run_the_job() {
    let a = candidate("a");
    let b = candidate("b");
    let c = candidate("c");
    let mut s = spec();
    s.placement.only_devices = vec![b.device_id, c.device_id];
    let d = place(&req(&s), &[a.clone(), b.clone(), c.clone()]);
    assert!(d.chosen == Some(b.device_id) || d.chosen == Some(c.device_id));
    let rejected = d
        .candidates
        .iter()
        .find(|x| x.device_id == a.device_id)
        .unwrap();
    assert!(!rejected.eligible);
    assert_eq!(
        rejected.rejections,
        vec!["not one of the computers chosen for this job".to_string()]
    );
    // Not chosen and also on the avoid list (a fallback older hosts honour): one reason.
    s.placement.avoid_devices = vec![a.device_id];
    let d = place(&req(&s), &[a.clone(), b.clone()]);
    assert_eq!(d.chosen, Some(b.device_id));
    let rejected = d
        .candidates
        .iter()
        .find(|x| x.device_id == a.device_id)
        .unwrap();
    assert_eq!(rejected.rejections.len(), 1);
    // No chosen computer is eligible: the job waits instead of running elsewhere.
    s.placement.only_devices = vec![c.device_id];
    assert_eq!(place(&req(&s), &[a, b]).chosen, None);
}

#[test]
fn pin_and_modes() {
    let a = candidate("a");
    let b = candidate("b");
    let mut s = spec();
    s.placement.pin_device = Some(b.device_id);
    assert_eq!(
        place(&req(&s), &[a.clone(), b.clone()]).chosen,
        Some(b.device_id)
    );

    let s = JobSpec {
        mode: ExecutionMode::Remote,
        ..spec()
    };
    let r = JobRequest {
        submitter_device: Some(a.device_id),
        ..req(&s)
    };
    let d = place(&r, &[a.clone(), b.clone()]);
    assert_eq!(d.chosen, Some(b.device_id));
    assert_eq!(d.mode, ExecutionMode::Remote);

    let s = JobSpec {
        mode: ExecutionMode::Local,
        ..spec()
    };
    let r = JobRequest {
        submitter_device: Some(a.device_id),
        ..req(&s)
    };
    let d = place(&r, &[a.clone(), b]);
    assert_eq!(d.chosen, Some(a.device_id));
    assert_eq!(d.mode, ExecutionMode::Local);
}

#[test]
fn excluded_devices_and_distributed_are_explicit() {
    let a = candidate("a");
    let s = spec();
    let excluded = [a.device_id];
    let r = JobRequest {
        excluded: &excluded,
        ..req(&s)
    };
    assert_eq!(place(&r, std::slice::from_ref(&a)).chosen, None);
    let d = JobSpec {
        partitions: Some(4),
        ..spec()
    };
    let out = place(&req(&d), &[a]);
    assert_eq!(out.chosen, None);
    assert!(out.summary.contains("partition jobs"));
}

#[test]
fn slow_link_makes_local_execution_win_for_large_inputs() {
    let local = candidate("local");
    let mut remote = candidate("remote");
    remote.link = Some(LinkEstimate {
        rtt_ms: 40.0,
        throughput_mbps: Some(10.0),
        ..LinkEstimate::LOCAL
    });
    remote.relative_speed = Some(1.3); // faster, but data is far away
    let mut s = spec();
    s.estimate.reference_runtime_s = Some(60);
    let r = JobRequest {
        submitter_device: Some(local.device_id),
        input_bytes: 500 << 20,
        ..req(&s)
    };
    let d = place(&r, &[local.clone(), remote]);
    assert_eq!(d.chosen, Some(local.device_id), "{}", d.summary);
}

/// Placement latency benchmark (spec §21: < 10 ms p95 for small pools).
/// `cargo test -p nc-scheduler --release -- --ignored --nocapture placement_latency`
#[test]
#[ignore]
#[allow(clippy::print_stdout)] // benchmark report
fn placement_latency() {
    for n in [8usize, 64, 256] {
        let cands: Vec<Candidate> = (0..n)
            .map(|i| {
                let mut c = candidate(&format!("d{i}"));
                c.capacity.cpu_millicores = layers(8000, (i as u64 * 37) % 8000);
                c
            })
            .collect();
        let s = spec();
        let mut lat = Vec::with_capacity(2000);
        for _ in 0..2000 {
            let t = std::time::Instant::now();
            std::hint::black_box(place(&req(&s), &cands));
            lat.push(t.elapsed().as_secs_f64() * 1e3);
        }
        lat.sort_by(f64::total_cmp);
        let q = |p: f64| lat[((p * lat.len() as f64) as usize).min(lat.len() - 1)];
        println!(
            "candidates={n:4}  p50={:.4} ms  p95={:.4} ms  p99={:.4} ms",
            q(0.5),
            q(0.95),
            q(0.99)
        );
    }
}

#[test]
fn cooler_device_wins_when_otherwise_equal() {
    let mut hot = candidate("hot");
    hot.headroom.cpu_c = Some(12.0);
    let mut cool = candidate("cool");
    cool.headroom.cpu_c = Some(40.0);
    let s = spec();
    let d = place(&req(&s), &[hot.clone(), cool.clone()]);
    assert_eq!(d.chosen, Some(cool.device_id));
    let hot_eval = d
        .candidates
        .iter()
        .find(|c| c.device_id == hot.device_id)
        .unwrap();
    let t = hot_eval.terms.as_ref().unwrap();
    assert!(t.thermal_penalty > 0.4, "penalty {}", t.thermal_penalty);
}

#[test]
fn device_near_critical_is_filtered() {
    let mut c = candidate("near-critical");
    c.headroom.cpu_c = Some(6.0);
    let s = spec();
    let d = place(&req(&s), &[c]);
    assert_eq!(d.chosen, None);
    assert!(
        d.candidates[0]
            .rejections
            .iter()
            .any(|r| r.contains("thermal headroom"))
    );
}

#[test]
fn gpu_headroom_counts_only_for_the_granted_gpu() {
    let h = Headroom {
        cpu_c: Some(30.0),
        gpus_c: vec![(0, 8.0), (1, 40.0)],
    };
    assert_eq!(h.relevant(None), Some(30.0));
    assert_eq!(h.relevant(Some(0)), Some(8.0));
    assert_eq!(h.relevant(Some(1)), Some(30.0));
    assert_eq!(Headroom::default().relevant(Some(0)), None);
}

#[test]
fn data_locality_and_measured_links_drive_transfer_time() {
    // 400 MiB checkpoint to restore. One device holds a replica, one has a fast measured
    // link to the holder, one has nothing measured (20 Mbit/s fallback).
    let mut holder = candidate("holder");
    holder.holds_inputs = true;
    holder.capacity.cpu_millicores = layers(8000, 6000); // busier, so locality must win
    let mut fast = candidate("fast-link");
    fast.link = Some(LinkEstimate {
        rtt_ms: 2.0,
        rtt_p95_ms: 3.0,
        jitter_ms: 0.1,
        loss: 0.0,
        throughput_mbps: Some(900.0),
        relayed: false,
        age_s: 10.0,
    });
    let unknown = candidate("unmeasured");
    let s = spec();
    let mut r = req(&s);
    r.input_bytes = 400 << 20;
    let d = place(&r, &[unknown.clone(), fast.clone(), holder.clone()]);
    let t = |id| {
        d.candidates
            .iter()
            .find(|c| c.device_id == id)
            .and_then(|c| c.terms.clone())
            .unwrap()
    };
    assert_eq!(t(holder.device_id).transfer_s, 0.0);
    assert!(t(fast.device_id).link_measured);
    assert!(
        t(fast.device_id).transfer_s < 5.0,
        "{}",
        t(fast.device_id).transfer_s
    );
    assert!(!t(unknown.device_id).link_measured);
    assert!(
        t(unknown.device_id).transfer_s > 150.0,
        "{}",
        t(unknown.device_id).transfer_s
    );
    assert_eq!(d.chosen, Some(holder.device_id));
    // Without the replica, the measured fast link beats the unmeasured device.
    let d = place(&r, &[unknown.clone(), fast.clone()]);
    assert_eq!(d.chosen, Some(fast.device_id));
}

/// One partition of an automatic split: `secs` is the whole job's time on one computer.
fn auto_split_req(secs: u64) -> JobSpec {
    let mut s = spec(); // 2 cores, 1 GiB: 4 at once on a candidate sharing 8 cores
    s.estimate.reference_runtime_s = Some(secs);
    s
}

#[test]
fn a_long_job_splits_over_every_free_slot() {
    let s = auto_split_req(120);
    let cands = [candidate("a"), candidate("b")];
    let c = choose_partitions(&req(&s), &cands, 8, true);
    // 8 slots (4 per computer): 8 parts of 15 s instead of 120 s on one.
    assert_eq!((c.partitions, c.computers), (8, 2), "{}", c.summary);
    assert!(c.ect_s.unwrap() < SPLIT_MARGIN * c.ect_one_s.unwrap());
    assert!(
        c.summary
            .starts_with("Split into 8 partitions over 2 computers"),
        "{}",
        c.summary
    );
}

#[test]
fn the_maximum_caps_the_split() {
    let s = auto_split_req(1000);
    let cands = [candidate("a"), candidate("b")];
    assert_eq!(choose_partitions(&req(&s), &cands, 3, false).partitions, 3);
}

#[test]
fn a_short_job_is_not_split() {
    // 2 s of work: startup and per-partition costs eat any gain.
    let s = auto_split_req(2);
    let c = choose_partitions(&req(&s), &[candidate("a"), candidate("b")], 8, false);
    assert_eq!(c.partitions, 1, "{}", c.summary);
    assert!(c.summary.starts_with("Not split"), "{}", c.summary);
}

#[test]
fn a_fast_computer_alone_beats_a_split_with_a_slow_one() {
    let s = auto_split_req(120);
    let mut fast = candidate("fast");
    fast.relative_speed = Some(4.0);
    fast.capacity.cpu_millicores = layers(2000, 0); // one partition at a time
    let mut slow = candidate("slow");
    slow.capacity.cpu_millicores = layers(2000, 0);
    let c = choose_partitions(&req(&s), &[fast, slow], 8, false);
    // fast alone ≈ 31.5 s; the best split (≈ 27.5 s) is not 20% faster.
    assert_eq!(c.partitions, 1, "{}", c.summary);
    assert!(c.summary.contains("fast alone"), "{}", c.summary);
}

#[test]
fn with_no_computer_free_it_splits_one_per_computer() {
    let s = auto_split_req(120);
    let mut a = candidate("a");
    a.online = false;
    let mut b = candidate("b");
    b.health = HealthState::Critical;
    let c = choose_partitions(&req(&s), &[a, b], 8, false);
    assert_eq!((c.partitions, c.ect_one_s), (2, None), "{}", c.summary);
}

#[test]
fn a_job_for_one_processor_type_skips_the_others() {
    let pc = candidate("pc");
    let mut pi = candidate("pi");
    pi.arch = "aarch64".into();
    let mut s = spec();
    s.placement.arch = Some("aarch64".into());
    let d = place(&req(&s), &[pc.clone(), pi.clone()]);
    assert_eq!(d.chosen, Some(pi.device_id));
    let why = &d
        .candidates
        .iter()
        .find(|c| c.name == "pc")
        .unwrap()
        .rejections;
    assert_eq!(why, &["needs an ARM processor"]);
    assert!(could_run(&req(&s), &pi) && !could_run(&req(&s), &pc));
    // What passes by itself does not matter to `could_run`; a graphics card it lacks does.
    pi.online = false;
    assert!(could_run(&req(&s), &pi));
    s.resources.gpu = Some(nc_core::resources::GpuRequirement {
        vram_bytes: 1 << 30,
        ..Default::default()
    });
    assert!(!could_run(&req(&s), &pi));
}
