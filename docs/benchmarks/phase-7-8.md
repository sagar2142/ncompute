# Phases 7–8 results: checkpoints and live workload migration — 2026-11-22

Environment: Device A (see [phase-1.md](phase-1.md)), Docker Desktop (WSL2), debug builds. Three agents on one
laptop with separate identities and data dirs (HEMANTH = Device A identity, `agent-b`, `agent-c`). Checkpoints moved
**peer-to-peer over pinned-mTLS QUIC on loopback**, so transfer times exclude WAN latency. Leases L = 15 s, grace
5 s. Laptop on battery, with owners allowing work only at ≥ 40% charge.

Workload: `ncompute/worker-pytorch:2.5-cpu`, a deterministic PyTorch MLP training job (400 steps, AdamW, cosine LR,
seeded shuffling) using `ncompute.checkpoint.Checkpointer` and `ncompute.torch.save/load_training_state`. Script:
the session's e2e harness, `train.py`.

**Correctness oracle:** an uninterrupted reference run ends with model digest `b989d899…` and loss `0.20755415`.
Every interrupted run must reproduce both **bitwise**. That holds only if weights, optimizer moments, LR scheduler,
RNG streams and sampler position were all restored exactly.

## The spec's "first real-world test" (single machine)

| Step from spec §23 | Observed |
|---|---|
| Start a Python workload on Device A | ✅ PyTorch training job running on HEMANTH, epoch 1 |
| Create a valid checkpoint after partial completion | ✅ checkpoint at step 130–138, digest verified |
| Request migration to Device B | ✅ `POST /v1/jobs/{id}/migrate` |
| Transfer checkpoint data | ✅ destination pulled missing chunks over QUIC |
| Restore the workload on Device B | ✅ held sandbox restored, state digest matched |
| Continue without restarting from zero | ✅ resumed at step 130 / 134 / 138 across runs |
| Complete and return the final result | ✅ |
| Verify checkpoint integrity and execution ownership | ✅ BLAKE3 per chunk + state digest; source execution `FENCED (migrated)`, destination epoch 2 |
| **Bitwise identical to the uninterrupted run** | ✅ in every run (5 of 5 interrupted runs) |

All 13 states, measured in one run (timestamps from `migration_events`):
`REQUESTED → AUTHORIZED → DEST_VALIDATED → DEST_RESERVED → CHECKPOINTING (0.34 s) → TRANSFERRING → VERIFYING →
RESTORING → DEST_READY (5.5 s) → OWNERSHIP_TRANSFERRED → RESUMED (0.13 s) → SOURCE_STOPPED → COMPLETED`.

### Migration cost (on-demand path, `replicas: 1`)

| Metric | Run 1 | Run 2 |
|---|---|---|
| Checkpoint logical size | 46,474 B | 46,474 B |
| New bytes stored after dedup | 36,547 B | 36,539 B |
| Checkpoint create (workload save + rename) | 161 ms | 186 ms |
| Transfer on the wire (zstd), chunks | 36,515 B, 2 fetched | 36,507 B, 2 fetched |
| Transfer time (QUIC, loopback) | 22 ms | 19 ms |
| Restore (container start + torch import + load + verify) | 5,880 ms | 5,177 ms |
| **Interruption, upper bound** (pause → destination resumed) | **6.5 s** | **5.8 s** |

With `replicas: 2` the checkpoint was already replicated to the destination before migration, so the migration
transferred **0 bytes** (2/2 chunks present): replication acts as destination prewarming.

**Where the time goes:** about 90% of the interruption is restore, meaning container cold start plus Python and
PyTorch import. Next optimization: start and import the destination sandbox while the source is still running,
before the checkpoint (pre-warming, spec §17). Not yet done.

## Failure recovery from checkpoints

| Scenario | Result |
|---|---|
| Worker (agent-c) killed at step 210 during periodic checkpointing (5 s interval, replicas 2) | lease reaped; job re-granted to HEMANTH **19.8 s** after the kill; restored from the **replica** (dead holder unreachable) at step 167; bitwise identical |
| Dead device suspected | ✅ agent-c was **not** re-granted the job (before the fix: one wasted grant, +20 s) |
| Migration destination refuses mid-migration (owner disables sharing) | `… → TRANSFERRING → FAILED → ROLLED_BACK`; source resumed from its pause, kept epoch 1; bitwise identical |

## Defects found by these runs and fixed

1. **SIGUSR1 killed workloads** (exit 138), first during PyTorch import (before the handler was installed), then
   during interpreter shutdown (handler already removed). Checkpoint requests now use only the control file the
   workload polls at safe points, plus a `checkpoint_ready` handshake.
2. **Dead device re-granted** right after its lease expired (still inside the online window). Devices that lost a
   lease are "suspected failed" until they heartbeat again.
3. **Restore from an unreachable checkpoint**: restore now prefers the newest checkpoint with an online holder.
4. Re-granted jobs showed the previous execution's progress (reset on grant).

## Automated coverage added

- `nc-cas`: round trip, CDC dedup after edits plus an offset shift (≤ 4 new chunks of a 16 MiB file), corruption
  detection, verified stored transfer, hostile manifest paths rejected.
- `nc-migration`: all 13 happy-path steps, no skipping, failure rules, recovery by ownership, cost model.
- `nc-control-plane/tests/leases.rs`: checkpoint registration fenced by epoch; re-grant carries the latest
  checkpoint as restore source.
