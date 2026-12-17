use super::*;
use chrono::TimeZone;
use nc_core::hardware::*;
use nc_core::policy::{CpuShare, GpuShare, MemoryShare, StorageShare, WorkloadPermissions};
use nc_core::resources::GpuRequirement;

fn now() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 11, 21, 12, 0, 0).unwrap()
}

fn inventory() -> HardwareInventory {
    HardwareInventory {
        collected_at: now(),
        os: OsInfo {
            family: OsFamily::Windows,
            name: "w".into(),
            version: None,
            kernel: None,
            arch: "x86_64".into(),
            hostname: None,
        },
        cpu: CpuInfo {
            brand: "c".into(),
            vendor: "v".into(),
            physical_cores: Some(12),
            logical_cores: 16,
            base_mhz: None,
        },
        memory: MemoryInfo {
            total_bytes: 32 << 30,
            swap_total_bytes: 0,
        },
        gpus: vec![GpuInfo {
            index: 0,
            uuid: "GPU-a".into(),
            name: "RTX 3050".into(),
            vendor: GpuVendor::Nvidia,
            vram_total_bytes: 4 << 30,
            compute_capability: Some(ComputeCapability { major: 8, minor: 6 }),
            driver_version: None,
            cuda_driver_version: Some("12.8".into()),
            pci_bus_id: None,
            power_limit_w: None,
            thermal_limits: GpuThermalLimits::default(),
            max_graphics_clock_mhz: None,
            max_memory_clock_mhz: None,
            fan_count: None,
        }],
        disks: vec![],
        power: PowerInfo { has_battery: false },
        sensors: SensorAvailability::default(),
    }
}

fn sample(cpu_util: f32) -> TelemetrySample {
    TelemetrySample {
        seq: 1,
        at: now(),
        interval_ms: 2000,
        sampler_lag_ms: 0.0,
        cpu: CpuSample {
            utilization_pct: cpu_util,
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
            uuid: "GPU-a".into(),
            vram_used_bytes: Some(512 << 20),
            vram_total_bytes: Some(4 << 30),
            ..Default::default()
        }],
        power: PowerSample::default(),
        thermal_zones: vec![],
        storage: StorageSample {
            data_volume_total_bytes: 500 << 30,
            data_volume_available_bytes: 100 << 30,
        },
        agent: AgentProcessSample::default(),
        simulated_fields: vec![],
    }
}

fn policy() -> SharingPolicy {
    let base = SharingPolicy::default();
    SharingPolicy {
        enabled: true,
        cpu: CpuShare {
            max_cores: 8,
            max_utilization_pct: 100,
        },
        memory: MemoryShare {
            max_bytes: 12 << 30,
        },
        storage: StorageShare {
            max_bytes: 20 << 30,
        },
        workloads: WorkloadPermissions {
            allow_gpu: true,
            ..base.workloads.clone()
        },
        gpus: vec![GpuShare {
            uuid: "GPU-a".into(),
            shared: true,
            max_vram_bytes: 3 << 30,
            max_power_w: None,
        }],
        ..base
    }
}

fn open() -> AdmissionPolicy {
    AdmissionPolicy {
        allow_new_work: true,
        max_fraction_of_contribution: 1.0,
        only_checkpointable: false,
        max_new_job_minutes: None,
        concurrency_reduction: 0,
        blocked_gpus: vec![],
    }
}

fn req(cpu: u64, mem_gib: u64, vram_gib: Option<u64>) -> ResourceRequest {
    ResourceRequest {
        cpu_millicores: cpu,
        memory_bytes: mem_gib << 30,
        storage_bytes: 0,
        gpu: vram_gib.map(|v| GpuRequirement {
            vram_bytes: v << 30,
            ..Default::default()
        }),
    }
}

#[test]
fn five_layers_are_distinct() {
    let inv = inventory();
    let s = sample(25.0);
    let p = policy();
    let a = open();
    let u = Utilization::default();
    let l = ResourceLedger::new();
    let v = l.view(CapacityInputs {
        inventory: &inv,
        sample: Some(&s),
        policy: &p,
        admission: &a,
        utilized: &u,
    });
    assert_eq!(v.cpu_millicores.physical, 16_000);
    assert_eq!(v.cpu_millicores.available, 12_000);
    assert_eq!(v.cpu_millicores.contributed, 8_000);
    assert_eq!(v.cpu_millicores.schedulable(), 8_000);
    assert_eq!(v.memory_bytes.contributed, 12 << 30);
    assert_eq!(v.gpus[0].vram_bytes.available, (4 << 30) - (512 << 20));
    assert_eq!(v.gpus[0].vram_bytes.contributed, 3 << 30);
}

/// Found by the nightly run on a 2-core computer: a job for both shared cores waited forever,
/// because the operating system itself always uses a little.
#[test]
fn background_load_does_not_block_a_job_for_every_shared_core() {
    let mut inv = inventory();
    inv.cpu.logical_cores = 2;
    let mut p = policy();
    p.cpu.max_cores = 2;
    p.cpu.max_utilization_pct = 100;
    let a = open();
    let l = ResourceLedger::new();
    let schedulable = |busy_pct: f32, ours: u64| {
        let s = sample(busy_pct);
        let u = Utilization {
            cpu_millicores: ours,
            ..Default::default()
        };
        l.view(CapacityInputs {
            inventory: &inv,
            sample: Some(&s),
            policy: &p,
            admission: &a,
            utilized: &u,
        })
        .cpu_millicores
        .schedulable()
    };
    assert_eq!(schedulable(0.0, 0), 2000);
    assert_eq!(schedulable(3.0, 0), 2000);
    assert_eq!(schedulable(10.0, 0), 2000);
    // The owner's own work counts in full.
    assert_eq!(schedulable(15.0, 0), 1800);
    assert_eq!(schedulable(20.0, 0), 1600);
    assert_eq!(schedulable(50.0, 0), 1000);
    assert_eq!(schedulable(100.0, 0), 0);
    // Our own jobs are not counted twice, with or without background load.
    assert_eq!(schedulable(53.0, 1000), 2000);
    // A stale reading of our jobs above the measured load changes nothing.
    assert_eq!(schedulable(5.0, 1000), 2000);
}

#[test]
fn reserve_until_full_then_explain() {
    let inv = inventory();
    let s = sample(0.0);
    let p = policy();
    let a = open();
    let u = Utilization::default();
    let mut l = ResourceLedger::new();
    let inp = CapacityInputs {
        inventory: &inv,
        sample: Some(&s),
        policy: &p,
        admission: &a,
        utilized: &u,
    };
    l.reserve(
        inp,
        JobId::new(),
        Epoch(1),
        req(4000, 4, Some(2)),
        now(),
        None,
    )
    .unwrap();
    // GPU slot is exclusive → second GPU job fails even though VRAM remains.
    let err = l
        .reserve(
            inp,
            JobId::new(),
            Epoch(1),
            req(1000, 1, Some(1)),
            now(),
            None,
        )
        .unwrap_err();
    assert!(matches!(
        err,
        ReserveError::DoesNotFit(FitFailure::GpuBusy { index: 0 })
    ));
    l.reserve(inp, JobId::new(), Epoch(1), req(4000, 8, None), now(), None)
        .unwrap();
    let err = l
        .reserve(inp, JobId::new(), Epoch(1), req(1, 0, None), now(), None)
        .unwrap_err();
    assert!(matches!(
        err,
        ReserveError::DoesNotFit(FitFailure::Cpu { .. })
    ));
}

#[test]
fn disabled_sharing_and_closed_admission_reject() {
    let inv = inventory();
    let s = sample(0.0);
    let mut p = policy();
    let u = Utilization::default();
    let mut l = ResourceLedger::new();
    let closed = AdmissionPolicy::closed();
    let inp = CapacityInputs {
        inventory: &inv,
        sample: Some(&s),
        policy: &p,
        admission: &closed,
        utilized: &u,
    };
    assert_eq!(
        l.reserve(inp, JobId::new(), Epoch(1), req(1, 0, None), now(), None),
        Err(ReserveError::AdmissionClosed)
    );
    p.enabled = false;
    let a = open();
    let inp = CapacityInputs {
        inventory: &inv,
        sample: Some(&s),
        policy: &p,
        admission: &a,
        utilized: &u,
    };
    assert_eq!(
        l.reserve(inp, JobId::new(), Epoch(1), req(1, 0, None), now(), None),
        Err(ReserveError::SharingDisabled)
    );
}

#[test]
fn no_telemetry_means_no_capacity() {
    let inv = inventory();
    let p = policy();
    let a = open();
    let u = Utilization::default();
    let mut l = ResourceLedger::new();
    let inp = CapacityInputs {
        inventory: &inv,
        sample: None,
        policy: &p,
        admission: &a,
        utilized: &u,
    };
    assert!(
        l.reserve(inp, JobId::new(), Epoch(1), req(100, 0, None), now(), None)
            .is_err()
    );
}

#[test]
fn pending_reservations_expire() {
    let inv = inventory();
    let s = sample(0.0);
    let p = policy();
    let a = open();
    let u = Utilization::default();
    let mut l = ResourceLedger::new();
    let inp = CapacityInputs {
        inventory: &inv,
        sample: Some(&s),
        policy: &p,
        admission: &a,
        utilized: &u,
    };
    let r = l
        .reserve(
            inp,
            JobId::new(),
            Epoch(1),
            req(1000, 1, None),
            now(),
            Some(chrono::Duration::seconds(30)),
        )
        .unwrap();
    assert!(l.expire(now() + chrono::Duration::seconds(10)).is_empty());
    assert_eq!(l.expire(now() + chrono::Duration::seconds(31)).len(), 1);
    assert!(l.get(r.id).is_none());
}

#[test]
fn owner_revocation_evicts_newest_first_but_thermal_admission_does_not() {
    let inv = inventory();
    let s = sample(0.0);
    let mut p = policy();
    let a = open();
    let u = Utilization::default();
    let mut l = ResourceLedger::new();
    let inp = CapacityInputs {
        inventory: &inv,
        sample: Some(&s),
        policy: &p,
        admission: &a,
        utilized: &u,
    };
    let old = l
        .reserve(inp, JobId::new(), Epoch(1), req(3000, 1, None), now(), None)
        .unwrap();
    let new = l
        .reserve(
            inp,
            JobId::new(),
            Epoch(1),
            req(3000, 1, None),
            now() + chrono::Duration::seconds(5),
            None,
        )
        .unwrap();

    // Thermal admission closed: nothing evicted.
    let closed = AdmissionPolicy::closed();
    let inp_closed = CapacityInputs {
        inventory: &inv,
        sample: Some(&s),
        policy: &p,
        admission: &closed,
        utilized: &u,
    };
    assert!(l.over_contribution(inp_closed).is_empty());

    // Owner lowers to 4 cores → 2 cores excess → newest evicted only.
    p.cpu.max_cores = 4;
    let inp = CapacityInputs {
        inventory: &inv,
        sample: Some(&s),
        policy: &p,
        admission: &a,
        utilized: &u,
    };
    assert_eq!(l.over_contribution(inp), vec![new.id]);

    // Owner disables sharing → everything evicted.
    p.enabled = false;
    let inp = CapacityInputs {
        inventory: &inv,
        sample: Some(&s),
        policy: &p,
        admission: &a,
        utilized: &u,
    };
    let ev = l.over_contribution(inp);
    assert!(ev.contains(&old.id) && ev.contains(&new.id));
}

mod prop {
    use super::*;
    use proptest::prelude::*;

    proptest! {
        #[test]
        fn never_over_reserves(reqs in proptest::collection::vec((0u64..6000, 0u64..8, proptest::option::of(0u64..4)), 1..40)) {
            let inv = inventory();
            let s = sample(10.0);
            let p = policy();
            let a = open();
            let u = Utilization::default();
            let mut l = ResourceLedger::new();
            for (cpu, mem, vram) in reqs {
                let inp = CapacityInputs { inventory: &inv, sample: Some(&s), policy: &p, admission: &a, utilized: &u };
                let _ = l.reserve(inp, JobId::new(), Epoch(1), req(cpu, mem, vram), now(), None);
                let v = l.view(inp);
                prop_assert!(v.cpu_millicores.reserved <= v.cpu_millicores.contributed);
                prop_assert!(v.memory_bytes.reserved <= v.memory_bytes.contributed);
                for g in &v.gpus {
                    prop_assert!(g.vram_bytes.reserved <= g.vram_bytes.contributed);
                    prop_assert!(g.slot.reserved <= 1);
                }
            }
        }
    }
}
