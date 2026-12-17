# 06 — Resource Model, Scheduler and Load Balancer

## 1. Five capacity layers

For every resource kind (`cpu_millicores`, `memory_bytes`, `gpu[i].vram_bytes`, `gpu[i]`
slot, `storage_bytes`, `net_mbps`) the resource manager keeps five numbers:

| Layer | Meaning | Source |
|---|---|---|
| `physical` | what the hardware has | inventory |
| `available` | physical minus what the OS and the owner's own apps use right now | telemetry |
| `contributed` | owner-authorized ceiling for Ncompute | sharing policy |
| `reserved` | held by accepted reservations and running work | ledger |
| `utilized` | actually consumed by Ncompute workloads | container stats |

**Schedulable = min(contributed, available + utilized) − reserved.** `available` is measured
*after* our own workloads' usage, so `utilized` is added back before subtracting
reservations. Otherwise every running job would be counted twice. Two consequences:

- When the owner's own work grows, `available` shrinks, and Ncompute gives way. It never takes
  back resources the owner is using.
- Reservations never exceed `contributed`, even when the machine is idle.
- Background processor load (up to 10% of the computer, at most one core) is not taken off
  `available`; the allowance fades above that, so the owner's own work counts in full. No computer is ever fully idle, so a job for every shared core could otherwise
  never start on a computer that shares all its cores. Memory has no such allowance.

## 2. Sharing policy (owner-controlled, stored on the device)

```jsonc
{
  "version": 7,
  "enabled": true,
  "cpu": { "max_cores": 6, "max_utilization_pct": 70 },
  "memory": { "max_bytes": 12884901888 },
  "gpus": [{ "uuid": "GPU-…", "shared": true, "max_vram_bytes": 3221225472, "max_power_w": 60 }],
  "storage": { "max_bytes": 21474836480 },
  "network": { "max_upload_mbps": 50, "allow_relay": true },
  "thermal": { "max_cpu_temp_c": null, "max_gpu_temp_c": 78 },
  "power": { "allow_on_battery": false, "min_battery_pct": 40 },
  "availability": { "windows": [{ "days": "Mon-Fri", "from": "22:00", "to": "07:00" }] },
  "workloads": { "allow_gpu": true, "allowed_images": ["ncompute/worker-python:*"], "allow_network": false }
}
```

Policy changes take effect locally at once. Lowering a limit below current usage triggers
the **revocation path**: checkpoint if cheap, then migrate or stop (see 08).

## 3. Placement: hard filters, then scoring

### Hard filters (any failure removes the candidate, with a reason)

1. Authorization: the device is in the job's room, its policy is enabled, and the current time
   falls inside an availability window.
2. Policy fit: image allow-listed; GPU and network allowed if requested.
3. Runtime compatibility: OS and arch, sandbox runtime present, CUDA compute capability ≥
   required, driver CUDA version ≥ required.
4. Capacity: request ≤ schedulable on every resource kind.
5. Health: the subsystem the job needs is not `THROTTLING`, `CRITICAL` or `UNAVAILABLE`.
   `WARM` admits only checkpointable or short jobs.
6. Power: on battery → reject unless the policy allows it and battery ≥ `min_battery_pct`.
7. Reliability floor: devices whose recent failure rate exceeds 50% are excluded.

### Estimated completion time (ECT)

```
ECT(d) = queue_wait(d)
       + transfer(d)          = Σ missing_input_bytes / throughput(src→d) + rtts × rtt(src→d)
       + startup(d)           = image_cached(d) ? ~1 s : image_pull_estimate
       + compute(d)           = work_units / throughput_estimate(d, kind)
       + ckpt_overhead(d)     = expected checkpoints × checkpoint_cost
```

`throughput_estimate` comes from measured history for this workload class when available.
Otherwise it uses the device's calibration benchmark (`nc-native` CPU GEMM and GPU
calibration), with confidence lowered accordingly.

> Implemented: `compute(d) = reference_runtime_s / speed(d, class)`. The rebalancer samples
> every running job's progress; once a minute each execution yields a speed sample
> (progress rate × the submitter's reference runtime, 1.0 = as fast as the reference) for
> its device and workload class, unless that device is throttling. Samples are averaged
> (EWMA, α = 0.3) in `device_speeds` and trusted after 3. Without a trusted speed the
> device counts as 1.0. Calibration benchmarks do not exist yet.

### Score

`score = ECT × (1 + thermal_penalty + utilization_penalty + reliability_penalty + confidence_penalty − preference_bonus)`.
Lower is better. Each term is reported.

**Network-aware transfer term (Phase 9).** The data a job needs is its newest checkpoint
(re-grants, migrations). A candidate holding a replica pays no transfer. Otherwise the
transfer term uses the best link from any holder to the candidate as measured by the
candidate's probes and transfers (heartbeat `links`). Only unmeasured links fall back to
20 Mbit/s and 100 ms RTT, and each score records whether its link was measured
(`link_measured`). The rebalancer's transfer cost uses the same link.

**Temperature-aware placement (Phase 10).** Heartbeats carry each subsystem's distance to
its critical threshold (`headroom = critical − current`, CPU plus the GPU the job would
get). A device with < 10 °C of headroom is filtered out ("thermal headroom 6 °C < 10 °C to
critical"). Above that, `thermal_penalty = max(0.25 if WARM, 0.5 × (25 − headroom) / 15)`,
clamped to [0, 0.5]. So of two otherwise equal devices the cooler one wins, and a device
running close to its limit gets new work only when nothing cooler fits. A device that
exposes no temperatures gets no headroom penalty; the confidence penalty covers it. The **explanation** lists every filtered device
with its reason and the top three candidates with every score term, and it is stored in
`scheduler_decisions`.

### LOCAL, REMOTE, DISTRIBUTED, MIGRATABLE

- `LOCAL`: the submitting device, if it passes filters and has the best ECT.
- `REMOTE`: the best single remote device.
- `DISTRIBUTED`: only for jobs that declare a partitionable shape (`map` over shards, or
  data-parallel training). For `k` workers:
  `ECT_k = max_i(compute_i / k-share) + scatter + gather + per-step allreduce × steps`.
  Choose `k > 1` only if `ECT_k < 0.8 × ECT_1`. The 20% margin absorbs estimation error, which
  is why a single remote machine is preferred when communication would dominate.

  > Implemented (Phase 5): **map over partitions with optional reduce.** The submitter declares
  > `partitions: k` (2..256). The job becomes a `group` (never placed) and `k` partition jobs,
  > each an ordinary job (placed, leased, fenced, retried, checkpointed, migrated) with
  > `NC_PARTITION` / `NC_PARTITIONS`; the scheduler's load term spreads them over the room. When
  > all succeed the group's result is the ordered list of partition results, or, with `reduce`,
  > the result of a reduce job that gets them as `/nc/in/partials.json`. A partition that fails
  > for good fails the group and cancels the rest (`services/nc-control-plane/src/groups.rs`).
  > **Automatic `k`** (`max_partitions`, `nc-scheduler/src/split.rs`): a DISTRIBUTED job may
  > leave `partitions` out and give `max_partitions` and its expected time
  > (`reference_runtime_s`). At submission the control plane evaluates `k = 2..=max`: each of
  > the k equal parts goes to the eligible computer where it would finish first, given that
  > computer's queueing, transfer and startup terms, its measured speed and how many parts its
  > free capacity runs at once (later parts queue behind earlier ones). `ECT_k` is the last
  > finish plus 0.5 s per partition (each is a job of its own) and the reduce stage's startup.
  > The lowest `ECT_k` is taken only if it is under `0.8 × ECT_1` (the best single computer);
  > otherwise the job runs as one partition. With no computer free it splits one per computer
  > in the group. The choice is stored in the job (`partitions`) and as the group's decision.
  > Not implemented: data-parallel training. It needs workers to exchange tensors every
  > step, which requires network between sandboxes; workloads are isolated from each other by
  > design (ADR-0015).
- `MIGRATABLE`: a flag, not a placement. It means the job has a checkpoint adapter, which
  qualifies it for WARM devices and for rebalancing.

Target: p95 placement latency < 10 ms for pools ≤ 64 devices (bench: `nc-scheduler/benches`).

## 4. Adaptive load balancer

Implemented as the control plane's **rebalancer** (`services/nc-control-plane/src/rebalance.rs`,
policy in `nc-migration::policy`, decision record in ADR-0012). Implemented triggers:
sustained THROTTLING, predicted critical, low battery, **memory pressure** (memory WARM,
≥ 90% used, for 30 s; a safety trigger) and **imbalance** (the job runs at less than ⅔ of the
speed another healthy room device has measured for its workload class; a performance trigger,
so confirmations, cooldown, budget and the benefit margin apply, with the destination's
measured speed in the cost model). Link congestion is not a trigger: a single-device job does
not use the network while it runs, and the migration cost already uses the measured link.
Every outcome change is recorded in `rebalance_decisions` and shown on the desktop Migration
page.

Runs every 15 s on the control plane over a cluster snapshot. It detects utilization
imbalance (CPU/GPU spread > 40 points), memory pressure > 90%, THROTTLING, link
congestion (loss > 2% or RTT p95 > 3 × baseline), overloaded workers (queue > 2 × slots),
idle devices, and disconnections.

Actions, in order of cost:

1. **Re-place queued or unstarted work.** Cheap, and always considered first.
2. **Migrate running work.** Only for MIGRATABLE jobs, and only if the migration benefit
   model in 08 says it pays off.

Safeguards against thrashing:

- Per-job cooldown: no second migration within 10 min, unless forced by a safety trigger
  (CRITICAL, owner revocation).
- Global budget: at most 1 concurrent migration per device and 20% of running jobs per hour.
- Hysteresis: an imbalance must persist for 3 consecutive evaluations.
- Benefit margin: expected gain must exceed migration cost by 25%.
- Every action is recorded with its reason. The Performance page shows them.
