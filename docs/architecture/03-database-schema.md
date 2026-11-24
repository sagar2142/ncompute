# 03 — Database Schema

The authoritative DDL lives in migrations:

- Control plane (PostgreSQL 16+): `services/nc-control-plane/migrations/*.sql`
- Agent (SQLite, WAL mode): `services/nc-agent/migrations/*.sql`

This document explains the model. If it disagrees with the migrations, the migrations
win; fix this document.

## 1. Control plane (PostgreSQL)

```
accounts ─┬─< sessions
          ├─< devices ─┬─< device_snapshots   (latest inventory + telemetry summary)
          │            └─< sharing_policies    (1:1, versioned)
          ├─< rooms ───┬─< room_members  >── accounts
          │            ├─< room_devices  >── devices
          │            └─< room_invites
          └─< jobs ────┬─< job_executions      (one row per epoch; holds the lease)
                       ├─< reservations  >── devices
                       ├─< checkpoints   ──< checkpoint_replicas >── devices
                       ├─< migrations    ──< migration_events
                       └─< scheduler_decisions
audit_log (hash-chained, append-only)
peer_links (latest measured RTT/throughput between device pairs)
```

### Key tables

| Table | Notable columns | Constraints / notes |
|---|---|---|
| `accounts` | `id uuid`, `email citext unique`, `password_hash` (Argon2id PHC string) | |
| `sessions` | `token_hash bytea` (BLAKE3), `expires_at` | the token itself is never stored |
| `devices` | `id uuid`, `owner_id`, `spki_fingerprint bytea unique`, `cert_der`, `os`, `arch`, `agent_version`, `last_seen_at`, `revoked_at` | revoked devices fail authentication immediately |
| `sharing_policies` | `device_id pk`, `version bigint`, `policy jsonb` | the agent is the writer; `version` only increases |
| `rooms` / `room_members` | `role` ∈ owner/admin/member/viewer | |
| `room_devices` | `(room_id, device_id)` pk, `added_by` | a device may serve several rooms; one policy limits all of them |
| `jobs` | `state`, `spec jsonb`, `current_epoch bigint`, `lease_holder uuid null`, `lease_expires_at`, `progress jsonb`, `kind` (`single`/`group`/`partition`/`reduce`), `parent_id`, `partition` | **fencing:** epoch updates use `UPDATE … WHERE current_epoch = $expected`. A `group` row (DISTRIBUTED job) is never leased; its stages are ordinary rows with `parent_id` |
| `device_speeds` | `device_id`, `class`, `speed`, `samples` | measured speed index per workload class (placement ECT, migration cost) |
| `objects`, `object_replicas` | `scope_job`, `name`, `manifest_hash`, `size_bytes`, producer job/epoch; holders per manifest | distributed object memory (Phase 12); unique `(scope_job, name)` |
| `job_executions` | `(job_id, epoch)` pk, `device_id`, `state`, `started_at`, `ended_at`, `exit` | history of every attempt |
| `reservations` | `device_id`, `job_id`, `resources jsonb`, `state`, `expires_at` | reservations expire if not confirmed |
| `checkpoints` | `job_id`, `epoch`, `seq`, `manifest_hash bytea`, `size_bytes`, `adapter`, `step`, `validated_at` | unique `(job_id, seq)`; insert requires `epoch = jobs.current_epoch` |
| `migrations` | `job_id`, `source_device`, `dest_device`, `state`, `reason`, `checkpoint_id`, `from_epoch`, `to_epoch`, `metrics jsonb` | partial unique index: at most one **active** migration per job |
| `migration_events` | `migration_id`, `seq`, `from_state`, `to_state`, `detail jsonb`, `at` | durable transition log, so recovery replays from it |
| `scheduler_decisions` | `job_id`, `decision jsonb` (candidates, filter reasons, scores), `latency_us` | feeds the Performance page |
| `audit_log` | `seq bigserial`, `actor_account`, `actor_device`, `action`, `target`, `detail jsonb`, `prev_hash`, `hash` | `hash = blake3(prev_hash ‖ canonical(row))`; append-only (no UPDATE or DELETE grant) |

### Job state machine (column `jobs.state`)

```
PENDING → SCHEDULED → RUNNING ⇄ CHECKPOINTING
                         │  ↘ MIGRATING → RUNNING (new epoch)
                         ├→ SUCCEEDED
                         ├→ FAILED (retries exhausted)
                         ├→ CANCELLED
                         └→ LOST (lease expired) → SCHEDULED (new epoch, from last valid checkpoint)
```

## 2. Agent (SQLite)

The agent persists only what it needs to survive a crash or reboot and to enforce policy
while offline.

| Table | Purpose |
|---|---|
| `identity` | device id, control-plane URL, registration state (the private key lives in a separate file; see the threat model) |
| `sharing_policy` | current owner policy + version |
| `local_executions` | `(job_id, epoch)`, container id, state, lease deadline (wall-clock *and* recorded monotonic offset), workspace path |
| `cas_objects` | `hash`, `size`, `stored_len`, `compression`, `refcount`, `pinned`, `last_access` — drives eviction |
| `checkpoint_index` | `job_id`, `seq`, `manifest_hash`, `epoch`, `state` (staging/committed/registered) |
| `audit_local` | local security-relevant events (sharing changes, emergency stops, rejected requests) |
| `net_samples` | recent per-peer RTT/throughput aggregates (bounded) |

At startup, the agent reconciles `local_executions` against the Docker daemon. Containers it
no longer holds a valid lease for are stopped **before** the agent reports itself ready.
