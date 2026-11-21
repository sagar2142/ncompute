# 00 — System Overview: Ncompute Elastic Compute

Status: **Living document** · Owners: platform-leads

## 1. What the system is

Elastic Compute lets a set of computers whose owners explicitly opted in pool their
*schedulable capabilities*: CPU cores, RAM, GPUs, VRAM, storage and bandwidth. A workload
submitted to a **compute room** runs on one or more of those computers inside an isolated
sandbox. Supported workloads can be checkpointed and moved to another computer without
restarting from zero.

What the system is **not**:

- Not remote desktop and not remote OS control. A participant can only submit workloads
  that run inside a sandbox, within quotas the owner set.
- Not a "virtual giant computer". Remote RAM is a slower storage tier, remote VRAM is
  only reachable through frameworks that ship tensors explicitly (PyTorch Distributed /
  NCCL), and arbitrary processes cannot migrate.

## 2. Topology

```
                        ┌─────────────────────────────────────────┐
                        │      nc-control-plane (Axum, Postgres)  │
                        │  accounts · devices · rooms · policies  │
                        │  jobs · leases/epochs · reservations    │
                        │  migrations · scheduler log · audit     │
                        │  STUN/relay rendezvous                  │
                        └───────▲───────────────────────▲─────────┘
                    HTTPS/JSON  │  (low rate: register, │  heartbeats w/ lease renew,
                    + long poll │  telemetry summaries, │  state commits w/ epoch)
                                │                       │
     ┌──────────────────────────┴───┐             ┌─────┴────────────────────────┐
     │ Device A                     │             │ Device B                     │
     │ ┌──────────┐  loopback HTTP  │             │                              │
     │ │ Desktop  │◄──────────────► │             │                              │
     │ │ (Tauri)  │  token-guarded  │             │                              │
     │ └──────────┘                 │   QUIC/TLS1.3 mutual auth (pinned device     │
     │ ┌──────────────────────────┐ │   certs), direct or hole-punched, relay      │
     │ │ nc-agent                 │◄├────────────fallback────────────────────────►│ nc-agent
     │ │ telemetry · health       │ │  channels: control · heartbeat · dispatch ·  │
     │ │ resource ledger          │ │  telemetry/logs · artifacts · checkpoints    │
     │ │ executor (sandbox)       │ │                                              │
     │ │ CAS store · checkpoints  │ │                                              │
     │ │ SQLite (local durable)   │ │                                              │
     │ └─────────┬────────────────┘ │                                              │
     │           │ Docker API       │                                              │
     │   ┌───────▼────────────────┐ │                                              │
     │   │ WSL2 VM / Linux kernel │ │                                              │
     │   │  workload containers   │ │                                              │
     │   │  (--gpus when granted) │ │                                              │
     │   └────────────────────────┘ │                                              │
     └──────────────────────────────┘             └──────────────────────────────┘
```

### Planes

| Plane | Carries | Path | Rate |
|---|---|---|---|
| Management | login, registration, room membership, policies, job submission | Agent ⇄ control plane (HTTPS) | human-scale |
| Coordination | lease grants/renewals, epoch commits, migration state, scheduler decisions | Agent ⇄ control plane | ~1 per heartbeat interval per job |
| Data | dispatch payloads, artifacts, checkpoint chunks, logs, peer telemetry, RTT probes | Agent ⇄ Agent (QUIC) | bulk |

**The control plane is never in the per-computation critical path.** It decides *who owns
what*; the bytes move peer-to-peer.

## 3. Core invariants

These are enforced in code and tested. Any change to them needs an ADR.

1. **Explicit consent.** No device executes a remote workload unless its owner shared it into
   the room and the workload fits the owner's sharing policy (`docs/architecture/06-scheduling.md`).
2. **Single writer per execution.** Every job has a monotonically increasing *execution epoch*
   owned by the control plane. Output, checkpoint and state commits carry the epoch; commits
   with a stale epoch are rejected ([ADR-0007](../adr/0007-leases-and-fencing.md)).
3. **Leases, not liveness guesses.** A disconnected worker is never assumed stopped. Its job
   is reassigned only after the lease expires plus a safety margin. The worker stops itself
   when it cannot renew before *its own* monotonic-clock deadline.
4. **Sandboxed execution.** Workloads run in OCI containers with dropped capabilities, no host
   mounts except the job workspace, CPU/RAM/PID quotas, and network off by default
   ([ADR-0004](../adr/0004-workload-isolation.md)).
5. **Hardware safety beats throughput.** The health engine can only *restrict* admission. It
   never overrides OS or firmware power and thermal management. Missing telemetry yields
   `UNAVAILABLE` or low confidence, and that means conservative scheduling.
6. **Integrity by content address.** Artifacts and checkpoint chunks are addressed by BLAKE3
   hash and verified on receipt and before restore.
7. **Truthful UI.** Every number in the desktop app traces to a measurement or a durable state
   record. Unknown is shown as unknown.

## 4. Document map

| Doc | Contents |
|---|---|
| [01-component-boundaries](01-component-boundaries.md) | crates, binaries, dependency rules, interfaces |
| [02-protocols](02-protocols.md) | REST APIs, peer channels, framing, versioning |
| [03-database-schema](03-database-schema.md) | Postgres (control plane) and SQLite (agent) schemas |
| [04-telemetry-and-health](04-telemetry-and-health.md) | sensors per OS, health states, hysteresis |
| [05-network-transport](05-network-transport.md) | QUIC fabric, NAT traversal, relay, network monitor |
| [06-scheduling](06-scheduling.md) | resource model, scheduler, load balancer |
| [07-storage-and-checkpoints](07-storage-and-checkpoints.md) | CAS, distributed objects, checkpoint engine |
| [08-migration-and-recovery](08-migration-and-recovery.md) | migration state machine, leases, failure recovery |
| [../security/threat-model](../security/threat-model.md) | assets, adversaries, mitigations |
| [../testing/test-strategy](../testing/test-strategy.md) | test pyramid, fault injection, benchmarks |
| [../capabilities](../capabilities.md) | what is supported today, and what is not |
| [../roadmap](../roadmap.md) | phases and their status |
