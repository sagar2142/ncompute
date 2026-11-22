# 01 — Component Boundaries

## 1. Deployables

| Binary | Runs on | Responsibility |
|---|---|---|
| `nc-agent` (`services/nc-agent`) | every participating device | hardware discovery, telemetry, health engine, resource ledger, sandboxed execution, CAS store, checkpoint handling, peer transport, local API for the desktop app |
| `nc-control-plane` (`services/nc-control-plane`) | hosted (one per deployment) | accounts, device registry, rooms, sharing policies, job and execution state, leases/epochs, reservations, migration ownership, scheduler decision log, audit log, rendezvous |
| `nc-desktop` (`apps/desktop`) | user devices | UI only; every call goes through the **local** agent |

There are exactly two backend binaries. Adding a third requires an ADR showing why an
existing binary cannot host the responsibility ([ADR-0002](../adr/0002-modular-monorepo.md)).

## 2. Library crates and the dependency rule

```
                     nc-core  (pure domain types, no IO)
                        ▲
     ┌──────────┬───────┼─────────┬───────────┬───────────┬──────────┐
 nc-health  nc-resources │   nc-scheduler  nc-migration  nc-api     nc-proto
 (pure)     (pure)       │   (pure)        (pure)        (DTOs+client)(prost)
     ▲          ▲        │        ▲            ▲            ▲          ▲
 nc-telemetry   │    nc-cas   nc-checkpoint    │        nc-identity   │
 (OS/NVML IO)   │    (fs IO)  (uses nc-cas)    │        (keys,rustls) │
     ▲          │        ▲        ▲            │            ▲         │
     │          │        │        │            │       nc-transport ──┘
     │          │        │        │            │       (quinn)
     │          │        └──── nc-transfer ────┼────────────┘
     │          │        (multi-source fetch, probes; nc-cas + nc-transport)
     │      nc-executor (Docker/bollard, quotas, stdout protocol)
     │          ▲        ▲        ▲            ▲            ▲
     └──────────┴──── services/nc-agent ───────┴────────────┘
                     services/nc-control-plane → nc-core, nc-api, nc-scheduler,
                                                 nc-migration, nc-identity
```

Rules:

1. `nc-core` depends on no internal crate. It holds IDs, resource vectors, health and job
   enums, and workload specs.
2. Decision logic stays **pure** (`nc-health`, `nc-resources`, `nc-scheduler`, `nc-migration`)
   and does no IO, which makes it deterministic and unit-testable. IO lives in adapters
   (`nc-telemetry`, `nc-executor`, `nc-transport`, `nc-cas`, `nc-transfer`, the services).
3. Services own persistence. Libraries take state in and return decisions or effects out.
4. The desktop app never links backend crates. Its contract is the local agent API defined in
   `nc-api::local` ([ADR-0003](../adr/0003-desktop-local-agent-api.md)).

## 3. Key interfaces

| Interface | Crate | Shape |
|---|---|---|
| `TelemetrySource` | nc-telemetry | `fn discover() -> HardwareInventory`, `fn sample(&mut self) -> TelemetrySample` |
| `HealthEngine` | nc-health | `fn observe(&mut self, &TelemetrySample, &DeviceLimits) -> HealthReport` |
| `ResourceLedger` | nc-resources | `reserve(ResourceRequest) -> Reservation`, `release(id)`, `view() -> CapacityView` (5 layers) |
| `Scheduler` | nc-scheduler | `fn place(&JobRequest, &[CandidateDevice]) -> PlacementDecision` (incl. explanation) |
| `Rebalancer` | nc-scheduler | `fn evaluate(&ClusterSnapshot, &History) -> Vec<RebalanceAction>` |
| `Sandbox` | nc-executor | `launch(SandboxSpec) -> RunningTask`, `signal`, `wait`, `kill`, event stream |
| `CheckpointAdapter` | nc-checkpoint | `prepare / create / validate / restore / verify_restored` |
| `ContentStore` | nc-cas | `put_chunked(path) -> Manifest`, `has(hash)`, `get(hash)`, `missing(&[Hash])` |
| `PeerFabric` | nc-transport | `connect(DeviceId, candidates)`, typed channels, `NetworkStats` |
| `MigrationMachine` | nc-migration | `fn on_event(State, Event) -> Result<(State, Vec<Effect>)>` |

## 4. Data ownership

| Data | Source of truth | Cached by |
|---|---|---|
| Device registry, rooms, policies (authoritative copy) | control plane | agent (last-known, for offline enforcement) |
| Sharing limits for *this* device | **owner, on that device**; synced up to the control plane | control plane (for scheduling only) |
| Job state, execution epochs, leases | control plane | agent (holds lease, enforces deadline locally) |
| Live telemetry | agent | control plane (summaries), desktop (via local API) |
| Artifacts and checkpoint chunks | agents' CAS stores (replicated by policy) | — |
| Checkpoint *registrations* (manifest hash + epoch) | control plane | agent |

The owner's local sharing limits always win. If the control plane believes a device offers 8
cores and the owner lowers that to 2 locally, the agent rejects or evicts work above 2
immediately and reports the change. It does not wait for the control plane to agree.
