# Phases 3–4 results: sandboxed remote execution, leases, scheduling — 2026-11-21

Environment: Device A (see [phase-1.md](phase-1.md)), Docker Desktop 29.5.3 (WSL2 engine), debug builds of the
agent and control plane, PostgreSQL 17 in Docker. Two agents (HEMANTH = Device A identity, `agent-b`) on the same
laptop with separate identities, accounts and data dirs. Control plane leases: **L = 15 s, grace = 5 s** for these
runs (production default 30 s / 10 s). The laptop was **on battery (93%)** for all runs. The device owners allowed
work on battery only while charge stays ≥ 40% (otherwise power health is CRITICAL), so power health was WARM and
only short (≤ 10 min declared) or checkpointable jobs were admitted.

## Sandbox hardening, verified from inside the container (`nc-executor` tests, real Docker)

| Property | Observed inside the workload |
|---|---|
| Runs as non-root | uid **65534** |
| Root filesystem | read-only (write to `/etc` fails) |
| Inputs `/nc/in` | read-only |
| Network | none (connect to 1.1.1.1:53 fails) |
| Capabilities | `CapEff = 0000000000000000` |
| no-new-privileges | `NoNewPrivs = 1` |
| Memory limit | 96 MiB cap → **OOM-killed**, reported `oom_killed=true` |
| Stop / reconcile by label | ✅ |

## End-to-end scenarios (scripts in the session's e2e harness; numbers are observed)

| Scenario | Result |
|---|---|
| REMOTE job submitted on A, runs on B | ✅ placed on agent-b with the full explanation; ran as uid 65534 in a container; SHA-256 of 400k integers **matched independent recomputation**; 17.8 s end to end (≈16 s of it waiting for health hysteresis after the battery-policy change) |
| **Device failure** (agent-b killed mid-job at 20%) | orphaned container stopped by the in-sandbox supervisor **10.0 s** after the kill; lease reaped and job **re-granted to HEMANTH under epoch 2 at 19.2 s**; completed with `{"epoch": 2}`. **Executions never overlapped**; the orphan stopped before the new grant |
| **Owner revocation** (B disables sharing while running) | container gone **0.4 s** later; execution `REJECTED (owner reduced sharing limits)`; re-placed on A as epoch 2 within ~1 s; succeeded |
| **User cancellation** | container gone **0.5 s** after cancel (long-poll wake-up; the worker's `valid` set no longer listed it) |
| **Memory pressure** on A (SIMULATED: 98% used via fault injection) | A → CRITICAL; scheduler excluded A with that reason and placed the job on B; owner notified "memory is CRITICAL: memory 98.0% used" |
| **Short control-plane outage** (5 s) | running job undisturbed; completed in epoch 1 |
| **Long control-plane outage** (25 s) | worker self-fenced at **10.8 s** into the outage; after recovery the expired lease was reaped and the job re-placed (epoch 2) within 1.2 s; completed |
| Laptop unplugged, owner policy "no sharing on battery" | scheduler refused every device: "health THROTTLING; on battery; owner disallows" (correct) |

A **partition of one worker while the control plane stays up** is scenario `13-partition.mjs` (TCP-level cut of
the worker's control-plane traffic on one machine; see `docs/benchmarks/hardening.md`). A partition between two
physical machines still needs Device B.

## Automated tests added

- `nc-executor`: 6 (protocol parsing, hardening, OOM, stop/reconcile) against real Docker
- `nc-scheduler`: 5 (filters with reasons, load/thermal preference, pin/LOCAL/REMOTE, exclusion, data locality)
- `nc-control-plane/tests/leases.rs`: grant → start → renew → complete; double-complete fenced; lease expiry →
  LOST → re-grant at epoch 2 with the stale epoch unable to renew or commit; `valid` set; cancellation fencing;
  rejection → PENDING + exclusion; audit chain intact
- Python SDK: protocol, result size limit, supervisor exit codes, **expired lease stops workload** (run in Linux)

## Scheduler placement latency (`cargo test -p nc-scheduler --release -- --ignored --nocapture placement_latency`)

| Candidates | p50 | p95 | p99 |
|---|---|---|---|
| 8 | 0.0026 ms | 0.0029 ms | 0.0030 ms |
| 64 | 0.0123 ms | **0.0134 ms** | 0.0204 ms |
| 256 | 0.1353 ms | 0.1795 ms | 0.3625 ms |

**Target (< 10 ms p95 for small pools): met.** These numbers cover the pure decision. The control plane's
end-to-end placement also runs about four SQL queries; `scheduler_decisions.latency_us` records the decision time
for every placement.
