# Phase 12 results: distributed object memory — 2026-11-23

Environment: Device A (see [phase-1.md](phase-1.md)), on mains power, Docker Desktop (WSL2), debug builds. Control
plane and agents `agent-a`, `agent-b` on one laptop (`scripts/e2e-up.ps1`), pinned-mTLS QUIC on loopback.

## Objects between the stages of a DISTRIBUTED job (`tests/e2e/17-objects.mjs`)

Two partitions each write a 4 MiB object into `ncompute.objects.output_dir("part-<i>")`; the reduce stage reads
both through `ncompute.objects.input_dir(...)`.

| Object | Produced on | Size | Holders after publication |
|---|---|---|---|
| `part-0` | agent-a | 4,194,304 B | 1 |
| `part-1` | agent-b | 4,194,304 B | 1 |

- The reduce stage ran on agent-a, so `part-1` crossed from agent-b peer-to-peer (BLAKE3-verified multi-source
  fetch); `part-0` was already in agent-a's store.
- SHA-256 computed by each producer equals SHA-256 computed by the reduce stage over the mounted files: every byte
  arrived.
- The inputs are mounted read-only: the reduce stage's write attempt failed.
- The group lists both objects with their holders (`JobView.objects`).

## Control-plane test (`services/nc-control-plane/tests/leases.rs`, real PostgreSQL)

`objects_gate_placement_and_flow_into_reduce`: a consumer listing an object that does not exist yet waits
("waiting for object …") and is placed once it is published; publishing is fenced by epoch (stale epoch → 409) and
validates names (400); `GET /v1/jobs/{id}/inputs` returns the holders; partitions publish into their group and the
reduce stage's spec lists every one of their objects.

## Not measured

- Transfer speed of objects over a real network (loopback only here; same transfer path as checkpoints, see
  [phase-9.md](phase-9.md)).
- `pin` (replication to a chosen device) is covered by its API path and the agent's `ReplicateObject` handler, not
  by a system test yet.
