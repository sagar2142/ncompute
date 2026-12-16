use super::*;
use chrono::{Duration, TimeZone};
use nc_core::hardware::*;

fn t0() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 11, 21, 12, 0, 0).unwrap()
}

fn inventory() -> HardwareInventory {
    HardwareInventory {
        collected_at: t0(),
        os: OsInfo {
            family: OsFamily::Windows,
            name: "Windows".into(),
            version: None,
            kernel: None,
            arch: "x86_64".into(),
            hostname: None,
        },
        cpu: CpuInfo {
            brand: "test".into(),
            vendor: "test".into(),
            physical_cores: Some(12),
            logical_cores: 16,
            base_mhz: Some(2500),
        },
        memory: MemoryInfo {
            total_bytes: 32 << 30,
            swap_total_bytes: 0,
        },
        gpus: vec![GpuInfo {
            index: 0,
            uuid: "GPU-test".into(),
            name: "RTX 3050 Laptop".into(),
            vendor: GpuVendor::Nvidia,
            vram_total_bytes: 4 << 30,
            compute_capability: Some(ComputeCapability { major: 8, minor: 6 }),
            driver_version: None,
            cuda_driver_version: None,
            pci_bus_id: None,
            power_limit_w: Some(75.0),
            thermal_limits: GpuThermalLimits {
                slowdown_c: Some(97.0),
                shutdown_c: Some(100.0),
                target_c: Some(87.0),
                max_operating_c: Some(105.0),
            },
            max_graphics_clock_mhz: None,
            max_memory_clock_mhz: None,
            fan_count: None,
        }],
        disks: vec![],
        power: PowerInfo { has_battery: true },
        sensors: SensorAvailability::default(),
    }
}

fn sample(seq: u64, gpu_temp: f32) -> TelemetrySample {
    TelemetrySample {
        seq,
        at: t0() + Duration::seconds(2 * seq as i64),
        interval_ms: 2000,
        sampler_lag_ms: 1.0,
        cpu: CpuSample {
            utilization_pct: 10.0,
            performance_limit_pct: Some(100.0),
            ..Default::default()
        },
        memory: MemorySample {
            total_bytes: 32 << 30,
            used_bytes: 8 << 30,
            available_bytes: 24 << 30,
            ..Default::default()
        },
        gpus: vec![GpuSample {
            index: 0,
            uuid: "GPU-test".into(),
            temperature_c: Some(gpu_temp),
            ..Default::default()
        }],
        power: PowerSample {
            battery_present: true,
            on_ac: Some(true),
            battery_pct: Some(90),
            battery_saver: Some(false),
        },
        thermal_zones: vec![ThermalZoneSample {
            name: "TZ01".into(),
            temperature_c: 50.0,
            passive_limit_pct: Some(100.0),
        }],
        storage: StorageSample::default(),
        agent: AgentProcessSample::default(),
        simulated_fields: vec![],
    }
}

fn gpu_state(r: &HealthReport) -> HealthState {
    r.subsystems
        .iter()
        .find(|s| matches!(s.subsystem, Subsystem::Gpu { .. }))
        .unwrap()
        .state
}

fn policy() -> SharingPolicy {
    SharingPolicy {
        enabled: true,
        ..Default::default()
    }
}

#[test]
fn escalation_requires_sustained_samples() {
    let mut e = HealthEngine::new(HealthConfig::default(), &inventory());
    let p = policy();
    // warm threshold for this GPU is 77 °C
    assert_eq!(gpu_state(&e.observe(&sample(0, 78.0), &p)), Healthy);
    assert_eq!(gpu_state(&e.observe(&sample(1, 78.0), &p)), Healthy);
    let r = e.observe(&sample(2, 78.0), &p);
    assert_eq!(gpu_state(&r), Warm);
    assert!(
        r.actions
            .iter()
            .any(|a| matches!(a, HealthAction::ReduceConcurrency { .. }))
    );
}

#[test]
fn single_spike_does_not_escalate() {
    let mut e = HealthEngine::new(HealthConfig::default(), &inventory());
    let p = policy();
    e.observe(&sample(0, 78.0), &p);
    e.observe(&sample(1, 60.0), &p);
    e.observe(&sample(2, 78.0), &p);
    assert_eq!(gpu_state(&e.observe(&sample(3, 60.0), &p)), Healthy);
}

#[test]
fn critical_is_immediate_and_stops_work() {
    let mut e = HealthEngine::new(HealthConfig::default(), &inventory());
    let r = e.observe(&sample(0, 96.0), &policy());
    assert_eq!(gpu_state(&r), Critical);
    assert!(
        r.actions
            .iter()
            .any(|a| matches!(a, HealthAction::StopWorkloads { .. }))
    );
    assert_eq!(r.admission.blocked_gpus, vec![0]);
}

#[test]
fn de_escalation_needs_margin_count_and_dwell() {
    let mut e = HealthEngine::new(HealthConfig::default(), &inventory());
    let p = policy();
    for i in 0..3 {
        e.observe(&sample(i, 88.0), &p); // ≥ 87 → throttling
    }
    // 85 °C + 3 margin = 88 ≥ 87: still throttling-level when shifted → no de-escalation.
    for i in 3..30 {
        assert_eq!(
            gpu_state(&e.observe(&sample(i, 85.0), &p)),
            Throttling,
            "i={i}"
        );
    }
    // 80 °C + 3 = 83 → shifted Warm. Needs 10 samples (20 s) and 30 s dwell (satisfied).
    let mut state = Throttling;
    let mut steps = 0;
    for i in 30..60 {
        state = gpu_state(&e.observe(&sample(i, 80.0), &p));
        steps += 1;
        if state != Throttling {
            break;
        }
    }
    assert_eq!(state, Warm);
    assert_eq!(steps, 10);
}

#[test]
fn sw_power_cap_is_not_throttling_but_thermal_slowdown_is() {
    let mut e = HealthEngine::new(HealthConfig::default(), &inventory());
    let p = policy();
    for i in 0..5 {
        let mut s = sample(i, 60.0);
        s.gpus[0].throttle_reasons = vec![GpuThrottleReason::SwPowerCap];
        assert_eq!(gpu_state(&e.observe(&s, &p)), Healthy);
    }
    let mut state = Healthy;
    for i in 5..9 {
        let mut s = sample(i, 60.0);
        s.gpus[0].utilization_pct = Some(95);
        s.gpus[0].throttle_reasons = vec![GpuThrottleReason::HwThermalSlowdown];
        state = gpu_state(&e.observe(&s, &p));
    }
    assert_eq!(state, Throttling);
}

/// The GPU state after enough equal samples to pass the escalation window.
fn settled(gpu: GpuSample) -> HealthReport {
    let mut inv = inventory();
    inv.gpus[0].max_graphics_clock_mhz = Some(3105);
    let mut e = HealthEngine::new(HealthConfig::default(), &inv);
    let p = policy();
    let mut last = None;
    for i in 0..6 {
        let mut s = sample(i, 0.0);
        s.gpus[0] = GpuSample {
            index: 0,
            uuid: "GPU-test".into(),
            ..gpu.clone()
        };
        last = Some(e.observe(&s, &p));
    }
    last.unwrap()
}

#[test]
fn a_protective_flag_on_a_cool_idle_gpu_is_not_throttling() {
    // Seen on an RTX 4060 Laptop GPU: no utilization reading, 34 °C, 10 W of 80 W.
    let parked = GpuSample {
        temperature_c: Some(34.0),
        power_w: Some(10.1),
        power_limit_w: Some(80.0),
        throttle_reasons: vec![
            GpuThrottleReason::HwSlowdown,
            GpuThrottleReason::HwPowerBrakeSlowdown,
        ],
        ..Default::default()
    };
    let r = settled(parked.clone());
    assert_eq!(gpu_state(&r), Healthy);
    assert!(r.admission.blocked_gpus.is_empty());
    let gpu = &r.subsystems[1];
    assert!(
        gpu.reasons[0].contains("not held back"),
        "{:?}",
        gpu.reasons
    );
    // The same card an hour later: neither utilization nor a believable power reading, P3, and
    // a clock that moves between 1335 and 1890 MHz.
    for clock in [1335, 1890] {
        let g = GpuSample {
            temperature_c: Some(31.0),
            power_w: None,
            pstate: Some(3),
            graphics_clock_mhz: Some(clock),
            throttle_reasons: vec![
                GpuThrottleReason::SwPowerCap,
                GpuThrottleReason::SwThermalSlowdown,
            ],
            ..parked.clone()
        };
        assert_eq!(gpu_state(&settled(g)), Healthy, "{clock} MHz");
    }

    // Right after a job: still warm, doing nothing. Blocking it would refuse the next job.
    for t in [62.0, 68.0] {
        let warm = GpuSample {
            temperature_c: Some(t),
            power_w: None,
            ..parked.clone()
        };
        assert_eq!(gpu_state(&settled(warm)), Healthy, "{t} °C");
    }
    // Working and warm: the flag counts at any clock.
    let working = GpuSample {
        temperature_c: Some(68.0),
        utilization_pct: Some(95),
        graphics_clock_mhz: Some(2400),
        ..parked.clone()
    };
    assert_eq!(gpu_state(&settled(working)), Throttling);
}

#[test]
fn a_card_that_fell_asleep_hot_takes_work_again() {
    let p = policy();
    let run = |reports_use: bool, asleep: fn(&mut GpuSample)| {
        let mut e = HealthEngine::new(HealthConfig::default(), &inventory());
        let hot = |i: u64| {
            let mut s = sample(i, 90.0);
            s.gpus[0].utilization_pct = reports_use.then_some(100);
            s
        };
        for i in 0..10 {
            e.observe(&hot(i), &p);
        }
        let mut seen = Vec::new();
        for i in 10..130 {
            let mut s = hot(i);
            s.gpus[0].utilization_pct = None;
            asleep(&mut s.gpus[0]);
            let r = e.observe(&s, &p);
            seen.push((gpu_state(&r), r.admission.blocked_gpus.len()));
        }
        seen
    };
    // Free again step by step within four minutes of the last real reading, not at once.
    let seen = run(true, |_| {});
    assert_eq!(seen[5], (Throttling, 1));
    assert_eq!(seen[119], (Healthy, 0));
    // A card that works without a utilization reading (it draws power) stays judged by its heat.
    let seen = run(true, |g| {
        (g.power_w, g.power_limit_w) = (Some(60.0), Some(80.0));
    });
    assert_eq!(seen[119].1, 1);
    // A card that never reported utilization gives no hint that it sleeps.
    assert_eq!(run(false, |_| {})[119].1, 1);
}

#[test]
fn a_busy_cool_gpu_is_throttling_only_when_it_is_held_back() {
    let busy = |clock: u32, why: GpuThrottleReason| GpuSample {
        temperature_c: Some(52.0),
        utilization_pct: Some(97),
        pstate: Some(0),
        power_w: Some(60.0),
        power_limit_w: Some(80.0),
        graphics_clock_mhz: Some(clock),
        throttle_reasons: vec![why],
        ..Default::default()
    };
    for why in [
        GpuThrottleReason::HwPowerBrakeSlowdown,
        GpuThrottleReason::SwThermalSlowdown,
    ] {
        // High clocks: the flag is there, the card works normally.
        assert_eq!(gpu_state(&settled(busy(2200, why))), Healthy, "{why:?}");
        // A real slowdown cuts the clock by two or more.
        assert_eq!(gpu_state(&settled(busy(700, why))), Throttling, "{why:?}");
        // No utilization reading: the power says that the card works.
        let blind = GpuSample {
            utilization_pct: None,
            ..busy(700, why)
        };
        assert_eq!(gpu_state(&settled(blind)), Throttling, "{why:?}");
    }
}

#[test]
fn owner_cap_lowers_thresholds() {
    let mut e = HealthEngine::new(HealthConfig::default(), &inventory());
    let mut p = policy();
    p.thermal.max_gpu_temp_c = Some(70.0);
    // critical = min(95, 75) = 75
    assert_eq!(gpu_state(&e.observe(&sample(0, 76.0), &p)), Critical);
}

#[test]
fn missing_gpu_sensor_goes_unavailable_after_stale_window() {
    let mut e = HealthEngine::new(HealthConfig::default(), &inventory());
    let p = policy();
    let mut s = sample(0, 50.0);
    s.gpus[0].temperature_c = None;
    assert_eq!(gpu_state(&e.observe(&s, &p)), Healthy);
    s.seq = 1;
    assert_eq!(gpu_state(&e.observe(&s, &p)), Healthy);
    s.seq = 2;
    let r = e.observe(&s, &p);
    assert_eq!(gpu_state(&r), Unavailable);
    assert_eq!(r.admission.blocked_gpus, vec![0]);
}

#[test]
fn gpu_lost_is_immediately_unavailable() {
    let mut e = HealthEngine::new(HealthConfig::default(), &inventory());
    let mut s = sample(0, 50.0);
    s.gpus[0].error = Some("GpuLost".into());
    assert_eq!(gpu_state(&e.observe(&s, &policy())), Unavailable);
}

#[test]
fn no_cpu_sensors_means_conservative_admission() {
    let mut e = HealthEngine::new(HealthConfig::default(), &inventory());
    let mut s = sample(0, 50.0);
    s.cpu.performance_limit_pct = None;
    s.thermal_zones.clear();
    let r = e.observe(&s, &policy());
    let cpu = r
        .subsystems
        .iter()
        .find(|x| x.subsystem == Subsystem::Cpu)
        .unwrap();
    assert_eq!(cpu.confidence, Confidence::None);
    assert!(r.admission.max_fraction_of_contribution <= 0.5);
    assert!(r.admission.only_checkpointable);
}

#[test]
fn passive_cooling_means_throttling() {
    let mut e = HealthEngine::new(HealthConfig::default(), &inventory());
    let p = policy();
    let mut r = None;
    for i in 0..3 {
        let mut s = sample(i, 50.0);
        s.thermal_zones[0].passive_limit_pct = Some(80.0);
        r = Some(e.observe(&s, &p));
    }
    let r = r.unwrap();
    let cpu = r
        .subsystems
        .iter()
        .find(|x| x.subsystem == Subsystem::Cpu)
        .unwrap();
    assert_eq!(cpu.state, Throttling);
    assert!(!r.admission.allow_new_work);
}

#[test]
fn battery_rules() {
    let mut e = HealthEngine::new(HealthConfig::default(), &inventory());
    let mut p = policy();
    let mut s = sample(0, 50.0);
    s.power.on_ac = Some(false);
    s.power.battery_pct = Some(30); // below default min 40, not allowed on battery
    let r = e.observe(&s, &p);
    let pw = r
        .subsystems
        .iter()
        .find(|x| x.subsystem == Subsystem::Power)
        .unwrap();
    assert_eq!(pw.state, Critical);

    let mut e = HealthEngine::new(HealthConfig::default(), &inventory());
    p.power.allow_on_battery = true;
    s.power.battery_pct = Some(80);
    for i in 0..3 {
        s.seq = i;
        s.at = t0() + Duration::seconds(2 * i as i64);
        e.observe(&s, &p);
    }
    s.seq = 3;
    let r = e.observe(&s, &p);
    let pw = r
        .subsystems
        .iter()
        .find(|x| x.subsystem == Subsystem::Power)
        .unwrap();
    assert_eq!(pw.state, Warm);
    assert!(r.admission.allow_new_work);
    assert!(r.admission.max_fraction_of_contribution <= 0.5);
}

#[test]
fn memory_pressure() {
    let mut e = HealthEngine::new(HealthConfig::default(), &inventory());
    let mut s = sample(0, 50.0);
    s.memory.available_bytes = (32u64 << 30) / 100; // 99% used
    let r = e.observe(&s, &policy());
    let m = r
        .subsystems
        .iter()
        .find(|x| x.subsystem == Subsystem::Memory)
        .unwrap();
    assert_eq!(m.state, Critical);
}

#[test]
fn rising_trend_predicts_time_to_critical() {
    let mut e = HealthEngine::new(HealthConfig::default(), &inventory());
    let p = policy();
    let mut last = None;
    // +0.5 °C per 2 s sample = 0.25 °C/s, from 78 °C → reaches 95 in ~68 s.
    for i in 0..12 {
        last = Some(e.observe(&sample(i, 78.0 + 0.5 * i as f32), &p));
    }
    let r = last.unwrap();
    let g = r
        .subsystems
        .iter()
        .find(|x| matches!(x.subsystem, Subsystem::Gpu { .. }))
        .unwrap();
    let stc = g.seconds_to_critical.expect("trend");
    assert!((stc - 46.0).abs() < 2.0, "stc={stc}"); // (95 − 83.5) / 0.25
    // Warm + < 120 s → urgent migration evaluation was emitted at some point.
}

mod prop {
    use super::*;
    use proptest::prelude::*;

    proptest! {
        /// Whatever the temperature sequence, the engine never reports CRITICAL→HEALTHY
        /// in a single step and never de-escalates faster than k_down samples.
        #[test]
        fn never_flaps_down_fast(temps in proptest::collection::vec(40.0f32..100.0, 1..200)) {
            let cfg = HealthConfig::default();
            let k_down = cfg.k_down;
            let mut e = HealthEngine::new(cfg, &inventory());
            let p = policy();
            let mut prev = Healthy;
            let mut since_change = 0u32;
            for (i, t) in temps.iter().enumerate() {
                let st = gpu_state(&e.observe(&sample(i as u64, *t), &p));
                if st < prev {
                    prop_assert!(since_change + 1 >= k_down, "de-escalated after {since_change}");
                }
                if st != prev { since_change = 0; prev = st; } else { since_change += 1; }
            }
        }
    }
}
