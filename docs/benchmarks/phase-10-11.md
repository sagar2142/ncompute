# Phases 10–11 results: temperature-aware balancing, automatic migration — 2026-11-22

Environment: Device A (see [phase-1.md](phase-1.md)), Docker Desktop (WSL2), debug builds, on AC power. Two agents on one
laptop with separate identities and data dirs (HEMANTH = Device A identity, `agent-b`). Checkpoints move peer-to-peer
over pinned-mTLS QUIC on loopback, so transfer times exclude WAN latency. Leases L = 15 s, grace 5 s.

Test settings, shortened from the defaults: rebalancer every **3 s** (default 15 s), throttling must last **15 s**
(default 60 s). Hourly budget floor 10 for the repeat run (default 1; see run 2).

Workload: the deterministic PyTorch training job from [phase-7-8.md](phase-7-8.md) (`tests/e2e/train.py`, 400 steps),
paced at 0.25 s/step so it runs long enough. Pacing changes wall-clock time only. **Correctness oracle:** an
uninterrupted run ends with model digest `b989d899…` and loss `0.20755415`.

**Honesty note:** throttling and critical temperatures are **SIMULATED** with the fault-injection harness
(`--enable-fault-injection`; every overridden field is labelled). The laptop was not heated. "Firmware passive cooling
50%" is reported but does not actually slow the workload, so the measured interruption and transfer numbers are real,
but the "gain" is the cost model's estimate from the reported 50% limit.

## Automatic migration from sustained throttling (`10-auto-migration.mjs`)

A job runs on A. At step 40 (≈ 16 s), A starts reporting firmware passive cooling at 50%. Nobody requests a migration.

| | Run 1 | Run 2 | Run 3 |
|---|---|---|---|
| Outcome | moved A → agent-b | **held**: "hourly automatic-migration budget used up" | moved A → agent-b |
| Throttle onset → migration started | 27.6 s | — | 28.7 s |
| Rebalancer reason | cpu THROTTLING for 22 s; gain 34.2 s > 1.25 × cost 5.8 s | | cpu THROTTLING for 23 s; gain 34.2 s > 1.25 × cost 5.6 s |
| Checkpoint (measured, previous checkpoint) | 0.33 s | | 0.29 s |
| Transfer | 0 B (2/2 chunks already replicated) | | 0 B (2/2 chunks already replicated) |
| Restore (container start → verified state) | 5,008 ms | | 4,669 ms |
| **Interruption, upper bound** (pause → resumed) | **5.8 s** | | **5.2 s** |
| Destination thermal headroom | 37 °C | | 42 °C |
| Result | job SUCCEEDED; digest check not reached (script error, fixed) | job finished on A | **bitwise identical**, resumed at step 154 |

Run 2 started 4 minutes after run 1, with one running job, so the hourly budget was max(1, 20% × 1) = 1 and it was
already used. The guard held the move and logged why. The floor is now configurable
(`--migration-budget-min-per-hour`) and run 3 used 10.

**Where the 28 s go:** ≈ 3 s for the health engine to escalate (3 samples), 15 s sustain window, and three
consecutive rebalancer confirmations 3 s apart (6 s after the first), plus up to one heartbeat interval (5 s). With the
defaults (60 s sustain, 15 s evaluations) expect ≈ 95–100 s. That is deliberate: throttling that lasts seconds
should not move work.

**Cost model inputs, run 3** (each value records its basis):

| Input | Value | Basis |
|---|---|---|
| checkpoint | 0.29 s | latest checkpoint (measured) |
| transfer | 0 s | latest checkpoint already replicated to the destination |
| restore | 5.36 s | mean of recent restores on this destination |
| remaining work at source | 68.4 s | rate observed on the source since the trigger began |
| slowdown factor | 0.5 | reported CPU performance limit (SIMULATED) |
| remaining work at destination | 34.2 s | remaining × slowdown (relative device speed not measured: 1.0) |

Decision log for run 3 (`GET /v1/rooms/{id}/rebalance`; only changes are recorded):
`HOLD waiting for confirmation (1/3 evaluations)` → 7 s later `MIGRATE cpu THROTTLING for 23 s; gain 34.2 s > 1.25 × cost 5.6 s`.

All 13 migration states ran, exactly as for a manual migration. The migration is marked **automatic**
(`requested_by` NULL), audited as `job.auto_migrate`, and the source execution shows `FENCED (migrated)`.

## Saving work before a forced stop (`11-drain.mjs`)

| Scenario | Result |
|---|---|
| CRITICAL CPU temperature (SIMULATED 120 °C; critical 98 °C), periodic checkpoint every 30 s, last one at step 102 (run 1) / 104 (run 2) | 246 ms after CRITICAL the agent had saved a final checkpoint (244 ms / 318 ms), paused, and stopped. The job resumed on agent-b at **step 170 / 175** instead of 102 / 104, which kept 68 / 71 steps of work. **Bitwise identical** both times |
| Owner disables sharing on A at step ~130; the job has **no** periodic checkpoints | 274 ms after the policy change A had saved a final checkpoint (272 ms, step 131) and stopped. The job was rejected with that reason, ran on agent-b 1.1 s later, and resumed at **step 131**. Before this change it would have restarted from step 0. **Bitwise identical** |

The revocation run first came out "not exercised": the job had been placed on agent-b because A had just
de-escalated from THROTTLING locally and the control plane, one heartbeat behind, still saw A as THROTTLING with 0
schedulable CPU. Fix: the agent now sends a heartbeat as soon as its overall health changes (both directions), so the
control plane no longer lags by up to one heartbeat interval (5 s). The scripts now wait for the control plane's view
and report "NOT EXERCISED" instead of a verdict when a trigger never fired.

## Temperature-aware placement (unit-tested)

- A device with < 10 °C to its critical threshold is filtered ("thermal headroom 6 °C < 10 °C to critical").
- Of two otherwise equal devices, the one with 40 °C headroom wins over the one with 12 °C (penalty 0.43).
- The GPU headroom only counts for the GPU the job would get.

## Automated coverage added

- `nc-migration::policy`: sustained vs short throttling, relevant subsystems only, prediction outranks throttling,
  CRITICAL never migrates, battery floor, rate estimate, cost model (safety override, hot destination, unknown work),
  guards (cooldown, confirmations, busy, budget).
- `nc-scheduler`: cooler device wins; near-critical device filtered; per-GPU headroom.
- `nc-control-plane/tests/rebalance.rs` (real Postgres, HTTP): hold logged while no destination exists → automatic
  migration once one appears, through the shared state machine, with the cost model stored; the source receives the
  checkpoint-and-pause command; a job without a checkpoint adapter is never moved.
