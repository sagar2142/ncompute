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
- `MIGRATABLE`: a flag, not a placement. It means the job has a checkpoint adapter, which
  qualifies it for WARM devices and for rebalancing.

Target: p95 placement latency < 10 ms for pools ≤ 64 devices (bench: `nc-scheduler/benches`).

## 4. Adaptive load balancer

Implemented as the control plane's **rebalancer** (`services/nc-control-plane/src/rebalance.rs`,
policy in `nc-migration::policy`, decision record in ADR-0012). Implemented triggers:
sustained THROTTLING, predicted critical, low battery. Utilization imbalance, memory
pressure and link congestion are not triggers yet. Every outcome change is recorded in
`rebalance_decisions` and shown on the desktop Migration page.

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
