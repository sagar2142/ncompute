# Phase 5 results: distributed CPU jobs and result aggregation — 2026-11-22

Environment: Device A (see [phase-1.md](phase-1.md)), on battery, Docker Desktop (WSL2), debug builds. Control plane
and agents `agent-a`, `agent-b` on one laptop (`scripts/e2e-up.ps1`), each sharing 4 cores.

## Map-reduce over 4 partitions (`tests/e2e/15-distributed-map.mjs`)

Σ x² for x < 200,000, split with `ncompute.shard_range` into 4 partitions (1 core each), reduce stage sums the partials
(`ncompute.partials()`).

| Stage | Device | Duration (container) |
|---|---|---|
| partition 1/4 | agent-a | 3.4 s |
| partition 2/4 | agent-b | 3.4 s |
| partition 3/4 | agent-a | 3.3 s |
| partition 4/4 | agent-b | 3.3 s |
| reduce | agent-a | — |
| **group, submit → SUCCEEDED** | | **6.9 s** |

- Result `{"total": 2666646666700000, "covered": 200000}`: equal to the closed form (n−1)·n·(2n−1)/6, every element
  covered exactly once.
- Placement spread the partitions 2/2 over the two devices (load term), and all four were running at one moment.
- Each partition ran a 2 s sleep to make the overlap observable, so durations are dominated by it; this run shows
  distribution and aggregation, not a speed-up measurement. Both agents share one laptop's cores, so a speed-up
  measurement needs two machines (Device B).

## Control-plane tests (`services/nc-control-plane/tests/leases.rs`, real PostgreSQL)

- `distributed_job_runs_partitions_then_reduce`: a group of 3 is never leased itself; each partition is placed,
  leased and completed like an ordinary job with `NC_PARTITION`/`NC_PARTITIONS`; the reduce stage receives the results
  in partition order as `/nc/in/partials.json`; the group's result is the reduce result. (This test caught results
  arriving out of order.)
- `a_failed_partition_fails_the_group_and_cancels_the_rest`: a partition failing with no retries left fails the group
  (`partition 1/2 failed: …`), cancels the other partition and fences its worker (its completion is refused, 409).
