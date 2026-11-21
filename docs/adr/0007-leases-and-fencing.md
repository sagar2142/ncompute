# ADR-0007: Execution leases with epoch fencing tokens

- Status: accepted
- Date: 2026-11-21
- Owners: runtime, control-plane

## Context
Devices disconnect without notice, and a disconnected device may still be running. Naive
rescheduling lets two workers commit conflicting output.

## Decision
- The control plane owns a per-job, monotonically increasing `current_epoch`.
- Execution grants, renewals, migrations and every commit are compare-and-set on the epoch.
- Workers keep a local monotonic deadline of `L − margin` and terminate themselves when they
  cannot renew.
- Reassignment waits for `L + grace`.

## Consequences
Correctness does not depend on synchronized clocks, only on bounded drift in clock *rate*.
Recovery after a crash can be delayed by up to `L + grace` (40 s by default). That delay is a
deliberate trade for safety.
