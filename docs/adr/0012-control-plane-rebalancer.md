# ADR-0012: Automatic migration is decided by the control plane, from device health digests

- Status: accepted
- Date: 2026-11-22
- Owners: scheduling, runtime

## Context
Phases 10–11 move running work away from devices that throttle, heat up, or run low on
battery. Two designs were possible:

1. **Device-initiated.** The agent notices its own trouble and asks to evacuate.
2. **Control-plane-initiated.** Agents report health; a rebalancer with the cluster view
   decides.

The agent sees its own sensors at full rate, but it knows nothing about the other devices.
Only the control plane can tell whether a healthy destination exists, whether the move
pays for itself, and whether the device or the job is already part of a migration. If
agents decided, the anti-thrashing rules (per-job cooldown, one migration per device, an
hourly budget) would need a second coordination protocol.

## Decision
- Agents put a compact **per-subsystem health digest** in every heartbeat: state, when it
  was entered (after hysteresis), the metric, the effective critical threshold, and the
  trend's seconds-to-critical. They also send a CPU slowdown factor from the OS
  performance limit or the firmware passive-cooling limit. When the health engine asks for
  a migration evaluation, the agent sends a heartbeat at once.
- A **rebalancer** on the control plane evaluates RUNNING, checkpoint-capable jobs every
  15 s. Triggers: THROTTLING sustained for ≥ 60 s on a subsystem the job uses (performance
  trigger); a trend predicted to reach critical within 120 s, or battery below the owner's
  floor (safety triggers).
- Performance moves need: a HEALTHY destination that passes every hard filter, three
  consecutive confirmations, no migration of the job in the last 10 minutes, no active
  migration on either device, an hourly budget of 20% of running jobs (at least one
  per hour, configurable), and
  `gain > 1.25 × cost`. Unknown remaining work never counts as a gain.
- Safety moves skip the cooldown, the budget, the confirmations and the gain requirement.
  They never skip the destination checks: hard filters and ≥ 10 °C of thermal headroom.
- A device that is already **CRITICAL** is never a migration source. The agent stops its
  work there and then. It saves a checkpoint first only if the workload's last checkpoint
  took < 5 s. The job then resumes elsewhere from its last registered checkpoint.
- Automatic and manual migrations share **one start path** (`start_migration`), so both run
  the same validation, the same 13-state machine, the same epoch-CAS ownership transfer,
  and the same rollback.
- Every change in a job's outcome or reason is written to `rebalance_decisions`, including
  holds ("no compatible destination", "cooldown", "gain does not justify cost").
  Automatic migrations keep their cost-model inputs, and the basis of each estimate, in
  `migrations.metrics.rebalance`.

## Consequences
- A trigger is acted on with up to one heartbeat interval (5 s) plus one evaluation
  interval (15 s) of delay, after the sustain window. That is fine for thermal trends,
  which move over tens of seconds. Hard emergencies are handled on the device, not here.
- The control plane never sees raw high-rate telemetry; digests are a few hundred bytes.
- The cost model uses assumptions where nothing has been measured yet: a 20 Mbit/s link
  until Phase 9 measures peer links, an 8 s restore until a destination has completed a
  migration, and a 0.8 slowdown when the platform reports no factor. Each decision records
  which values were measured and which were assumed.
- Relative device speed per workload class is not measured yet, so both sides count as
  1.0. A throttled source is the only speed difference the model sees.
