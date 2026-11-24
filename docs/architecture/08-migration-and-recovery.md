# 08 — Migration, Leases and Failure Recovery

## 1. Leases and fencing ([ADR-0007](../adr/0007-leases-and-fencing.md))

- The control plane owns `jobs.current_epoch` (a `u64`). Granting execution to a device is a
  single conditional update:
  `UPDATE jobs SET current_epoch = e+1, lease_holder = d, lease_expires_at = now()+L WHERE id = j AND current_epoch = e`.
- `L` (lease duration) defaults to 30 s. Heartbeats renew the lease every 5 s. A renewal
  for a stale epoch returns `409 STALE_EPOCH`. The worker must then stop the execution and
  discard uncommitted output.
- **Worker-side deadline.** On each successful renewal the worker records `monotonic_now + L − margin`
  (margin = 5 s, which absorbs clock drift and the request's own RTT). If that deadline passes
  without a renewal, the worker kills the container **itself**. This is why a partitioned
  worker stops before the control plane gives its job to someone else.
- **Reassignment** happens only after `lease_expires_at + grace` (grace = 10 s). Because
  `L − margin < L + grace`, the old worker's local deadline expires before the job can be
  re-granted, so even a silent partition cannot produce two concurrent writers.
- **Commits** (checkpoint registration, final result, progress) carry the epoch and are
  conditional on it. A worker that somehow kept running cannot commit anything.
- **In-sandbox enforcement** ([ADR-0011](../adr/0011-in-sandbox-lease-supervisor.md)). The agent
  mirrors its local deadline into a read-only `/nc/control/lease.json`. A supervisor inside the
  container stops the workload when that deadline passes, so a workload stops even if the agent
  process itself died. Measured: an orphan stopped 10.0 s after its agent was killed, and the job
  was re-granted at 19.2 s (L = 15 s, grace = 5 s).
- **Fast fencing.** The assignments long-poll returns the set of executions the device validly
  holds. The agent stops anything not in it, so cancellation takes effect in about 0.5 s.

## 2. Migration state machine (`nc-migration`, persisted in `migrations` + `migration_events`)

```
REQUESTED
  → AUTHORIZED            requester may manage the job; dest device in room; policies allow
  → DEST_VALIDATED        hard filters (06 §3) pass for the dest; runtime compatible
  → DEST_RESERVED         reservation created on dest (expires if not confirmed)
  → DEST_PREPARING        dest pulls the image, starts the sandbox; the workload imports and
                          builds its model, then waits in restore() (source still running)
  → CHECKPOINTING         source creates a fresh checkpoint (or a recent valid one is chosen)
  → TRANSFERRING          dest fetches missing chunks peer-to-peer (dedup + resume)
  → VERIFYING             dest re-hashes the full manifest
  → RESTORING             dest materializes /nc/ckpt and starts the container in restore mode
  → DEST_READY            workload reports `restored` + state_digest matches the manifest
  → OWNERSHIP_TRANSFERRED epoch bump: lease moves source → dest atomically (CAS on epoch)
  → RESUMED               dest workload unpaused (it waited at a barrier for the go signal)
  → SOURCE_STOPPED        source container stopped (it is already fenced)
  → COMPLETED             (source reservation released with the fenced execution)
Any state → FAILED(reason) → ROLLED_BACK
```

The source workload **pauses** at the checkpoint barrier (control-file request → checkpoint →
block on `/nc/control/resume`). Pausing means no progress happens after the checkpoint that the
destination would lose. Interruption runs from that pause to `RESUMED`. It is measured, and
it is not zero.

**Pre-warming.** The source is asked to checkpoint only after the destination acknowledges
`Prewarm`: its sandbox runs and the workload waits in `restore()` (`NC_RESTORE_WAIT`). The
checkpoint then goes into the warm sandbox (`/nc/control/restore.json`). This takes container
start, imports and model construction out of the interruption: 0.6–0.8 s measured, versus
5.8–6.5 s cold (`docs/benchmarks/hardening.md`). Images declare support with the label
`com.ncompute.prewarm=1`; for others the destination declines and the migration runs cold. The
job turns `MIGRATING` only when the source pauses; if the source finishes, fails or loses its
lease while the destination is still warming, the migration is abandoned and the destination
released.

**Durable commands.** Device commands live in `device_commands` until acknowledged. Agents
execute each command once and retry its acknowledgement through control-plane outages (up to
5 min), so a control-plane restart mid-migration delays the migration but does not fail it.

### Effects and idempotency

Each transition emits *effects* (send a command to an agent, create a reservation, bump the
epoch). Effects are idempotent and keyed by `(migration_id, state)`. On control-plane restart
the coordinator reloads every non-terminal migration, then re-issues the effects of its
current state. Agents deduplicate them by key.

### Rollback rules

| Failure point | Recovery |
|---|---|
| before OWNERSHIP_TRANSFERRED | release the dest reservation. The source still holds the lease; tell it to resume from where it paused. **No progress lost.** |
| at OWNERSHIP_TRANSFERRED (CAS fails) | someone else changed the epoch (e.g., the lease expired). Abort; standard lease-expiry recovery applies. |
| after OWNERSHIP_TRANSFERRED, dest dies | the dest lease expires. The job goes to LOST and is rescheduled from the **migration checkpoint**, the last registered one. |
| interrupted transfer | resume the same transfer. Already-stored chunks are skipped (bounded retries, 3). |

## 3. When to migrate automatically

> Implemented in Phase 11 (ADR-0012). Implemented triggers: sustained THROTTLING
> (configurable, default 60 s), `seconds_to_critical < 120`, battery below the owner's
> floor (or on battery when the owner disallows it), memory pressure (≥ 90% for 30 s), and a
> faster compatible device (imbalance, from measured speeds). Owner revocation and CRITICAL
> take the device-side drain path below. The owner lowering limits takes the drain path too.

Triggers: sustained THROTTLING (≥ 60 s), `seconds_to_critical < 120`, the owner lowering
limits below current use, battery below `min_battery_pct`, memory forecast exceeding
available, or a healthier compatible device becoming available while the job runs degraded.

Benefit model, evaluated per candidate destination:

```
cost    = t_ckpt + bytes_missing/throughput + rtt_overhead + t_restore + t_prewarm_remaining
gain    = remaining_work × (1/rate_src − 1/rate_dst)
migrate ⇔ gain > 1.25 × cost  ∧  dest thermal headroom ≥ 10 °C  ∧  dest passes hard filters
```

Overrides:

- **CRITICAL:** stop immediately. A checkpoint is taken only if the workload's last measured
  checkpoint took under 5 s; the request also pauses the workload, which cuts its heat at once. We never start a transfer while the device is critical. The
  job resumes elsewhere from its last registered checkpoint.
- **Owner revocation:** the device stops within a bounded time (default 10 s), with a
  checkpoint if one fits in that window. It then migrates if a destination exists, otherwise
  the job is queued.

## 4. Failure handling matrix

| Failure | Detection | Response |
|---|---|---|
| Device shutdown or crash | heartbeat stops → lease expiry | reschedule from last checkpoint after expiry + grace |
| Network disconnection | QUIC idle timeout; lease renewals fail | worker self-stops at its local deadline; control plane reschedules after grace |
| Worker (container) crash | Docker `wait` exit ≠ 0 | bounded retries (default 3, exponential backoff), then FAILED |
| GPU failure / Xid | NVML errors, CUDA error event from the workload | mark GPU UNAVAILABLE, restart the job on another GPU or device from its checkpoint |
| Memory exhaustion | container OOM-kill (`OOMKilled=true`) | do not retry on the same device with the same limits; reschedule to a device with more memory |
| Critical temperature | health engine | see §3 |
| Interrupted checkpoint transfer | stream reset or timeout | resume via have/want |
| Migration failure | state machine | rollback per §2 |
| Control plane restart | agents see API errors | agents keep running **within their current leases**, retry with backoff, and stop at their local deadline if the outage outlasts the lease |
| Owner revocation | local policy change | §3 |
