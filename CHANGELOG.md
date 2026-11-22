# Changelog

All notable changes are recorded here. Format: [Keep a Changelog](https://keepachangelog.com/),
versioning: SemVer (pre-1.0, minor bumps may break).

## [Unreleased]

### Added — Phase 9, part 2 (NAT traversal)
- `nc-transport`: the fabric owns its UDP socket and demultiplexes it (QUIC with the fixed bit never greased;
  STUN, relay control and punch datagrams on a side channel), STUN client, hole punching, relayed connections
  with end-to-end pinned TLS, `relayed` flag on links.
- `nc-relay` crate (STUN Binding, relay control, signed per-pair tickets, relay server) and the `nc-relay`
  service (`services/nc-relay`): session per device pair, forwarding only between bound sides, rate cap,
  session limit, idle timeout, fixed session port range.
- Control plane: `--relay-addr` / `NC_RELAY_SECRET`; heartbeat responses carry per-peer relay tickets and STUN
  servers (ADR-0014).
- Agent: server-reflexive candidates, punching, relay fallback after 8 s (owner's `allow_relay`), test flag
  `--force-relay`. Desktop shows direct vs relayed links.
- Runbook `docs/runbooks/relay.md`.

### Added — Phase 9, part 1 (measured links, faster transfers)
- `nc-transfer` crate (moved out of the agent, now unit-tested with real QUIC fabrics and CAS stores):
  multi-source fetch with a shared work-stealing queue, per-batch BLAKE3 verification, requeue on corrupt,
  missing, or vanished holders, adaptive batch size, 2 requests in flight per holder.
- Peer protocol: `FetchChunks`, `BandwidthProbe`, `ProbeData` (ADR-0013).
- Agents probe each connected peer (4 MiB, lowest priority, on connect and every 15 min, only while sharing;
  holders rate-limit to one probe per peer per 2 min) and report measured links in heartbeats.
- Placement and migration use measured links: a device holding the checkpoint pays no transfer, others pay
  for the best measured link from a holder (`link_measured` in every score); re-grants count the checkpoint
  size. The rebalancer's transfer cost states its basis (replica, measured link, or fallback).
- e2e `12-links.mjs` (probes reach the control plane); `10-auto-migration.mjs` honours `REPLICAS`.

### Added — Phases 10–11 (temperature-aware balancing, automatic migration)
- Heartbeats carry a per-subsystem health digest (state, since, metric, critical threshold, seconds-to-critical)
  and a CPU slowdown factor; the agent sends one immediately when the health engine asks for a migration evaluation.
- Scheduler: thermal headroom per device (CPU + granted GPU). < 10 °C to critical is a hard filter; a graded
  penalty up to 0.5 below 25 °C makes the cooler of two otherwise equal devices win.
- Control plane rebalancer: sustained THROTTLING, predicted critical (< 120 s) and low battery move checkpointable
  work through the same path as manual migrations. Guards: HEALTHY destination for performance moves, 3
  confirmations, 10-minute per-job cooldown, one migration per device, hourly budget, gain > 1.25 × cost.
  Decision log (`rebalance_decisions`, `GET /v1/rooms/{id}/rebalance`) records why work moved and why it did not.
- `nc-migration::policy`: trigger detection, rate-based remaining-work estimate, cost model with safety override,
  anti-thrashing guards (pure, unit-tested).
- Agent drain: owner revocation (10 s) and CRITICAL (5 s, only if the last checkpoint was measured faster) save
  and pause checkpointable workloads before stopping them, so the job resumes elsewhere without losing that work.
- Desktop Migration page: AUTOMATIC/MANUAL tag, the cost model behind each automatic move, rebalancer decision log.
- Control plane flags: `--no-rebalance`, `--rebalance-interval-s`, `--throttle-sustain-s`, `--migration-cooldown-s`,
  `--migration-budget-min-per-hour`.
- Agent sends a heartbeat as soon as its overall health changes, so placement and the rebalancer see current state.
- e2e scenarios `10-auto-migration.mjs` and `11-drain.mjs` (revocation and CRITICAL drains); `train.py` pacing via
  `TRAIN_STEP_SLEEP_S` (does not change computed values).

### Changed
- Manual and automatic migrations share `start_migration`; starting now fails cleanly if the job changed state.
- "No eligible device" explanations name each device and why it was filtered.

### Fixed
- Flaky lease test read the live `waiting_reason` instead of the durable execution record.

### Added — Phases 7–8 (checkpoints, live migration)
- `nc-cas`: content-addressed store (FastCDC, BLAKE3, zstd, atomic writes, verified reads, path-safe restore).
- `nc-migration`: 13-state migration state machine, rollback rules, migration cost model.
- Control plane: checkpoint registration fenced by epoch, replication to other room devices, device command
  channel (checkpoint / prepare-restore / resume / abort / replicate), migration coordinator with epoch-CAS
  ownership transfer and automatic rollback, restore sources for re-granted jobs, migration timeout sweeper.
- Agent: control-file checkpoint requests with `checkpoint_ready` handshake, CAS ingest, peer-to-peer checkpoint
  transfer over QUIC (dedup + resume), held migration destinations, periodic checkpoints.
- Python SDK: `ncompute.checkpoint.Checkpointer` and `ncompute.torch` (full training-state save/restore);
  `ncompute/worker-pytorch:2.5-cpu` image.
- Desktop: Migration page (migrate running jobs; 13-step timeline; checkpoint/transfer/restore/interruption metrics).
- Verified: migrated and failed-over PyTorch runs finish **bitwise identical** to an uninterrupted run.

### Fixed
- Checkpoint requests no longer use SIGUSR1 (killed workloads before/after handler installation: exit 138).
- Devices that just lost a lease are not re-granted work until they heartbeat again.
- Restore prefers the newest checkpoint with a reachable holder.

### Added — Phases 3–4 (sandboxed remote execution, leases, scheduling)
- `nc-executor`: hardened Docker sandbox (non-root, read-only root, cap-drop ALL, no-new-privileges,
  NanoCpus/memory-without-swap/PID limits, tini init, no network by default, workspace-only mounts),
  owner-scoped container labels, OOM detection, usage sampling, `##NC` line protocol.
- `nc-scheduler`: hard filters with reasons, ECT scoring with thermal/load/reliability/sensor penalties,
  LOCAL/REMOTE/pin semantics, WARM admission (checkpointable or ≤ 10 min), placement p95 0.013 ms at 64 devices.
- Control plane: jobs, execution leases with epoch fencing (CAS grant, renew, complete, reject), lease reaper,
  long-poll assignments with a `valid` set for fast fencing, retries with OOM exclusion, decision log.
- Agent: local admission (owner policy wins), lease renewal with local monotonic deadline (self-fencing),
  lease file for the in-sandbox supervisor (ADR-0011), emergency stop / revocation / CRITICAL health now stop
  containers, crash reconciliation.
- Python SDK `ncompute` (progress, result, `ncompute.supervise`) and `ncompute/worker-python:3.12-cpu` image.
- Desktop: Workloads page (submit, live jobs, executions per epoch, scheduler explanation, logs, result).

### Fixed
- WARM admission now matches the documented rule (checkpointable **or** short), in scheduler and agent.
- A re-granted job no longer shows the previous execution's progress.

### Added — Phase 2 (secure peer networking)
- `nc-proto`: generated `ncompute.v1` types; length-delimited framing with a pre-allocation size limit.
- `nc-transport`: QUIC (Quinn) fabric with mutual TLS 1.3 and pinned SPKI fingerprints, one connection per peer
  pair, prioritized channel streams, heartbeat datagrams, network monitor (RTT percentiles, jitter, QUIC path
  RTT/loss/cwnd, throughput, reconnects).
- Control plane returns the authorized peer set (devices sharing a room, online, not revoked) in heartbeat
  responses; agents pin exactly that set, so removal or revocation tears down live connections.
- Agent: `--quic-bind`, candidate advertisement, `/v1/peers`, `/v1/peers/{id}/ping`, remove device from room.
- Desktop: measured peer links on Dashboard and Performance (with ping probe).

### Added — Phase 0 (foundations)
- Modular Rust + npm monorepo; CI (Linux + Windows, Postgres service, cargo-deny, desktop, Python).
- Architecture documents 00–08, ADR-0001…0010, threat model, test strategy, capability matrix, roadmap.
- Peer data-plane protobuf contract `proto/ncompute/v1/peer.proto`.

### Added — Phase 1 (desktop, control plane, agent, real telemetry)
- `nc-core`: domain model (ids, epochs, hardware/telemetry, health, five-layer resources, sharing policy, jobs).
- `nc-telemetry`: real hardware discovery and sampling: sysinfo, NVML (no CUDA toolkit), Windows PDH
  (processor performance, performance limit, ACPI thermal zones), Win32 power status, Linux hwmon/
  thermal_throttle/cpufreq/RAPL/power_supply. Fault-injection overrides are labelled SIMULATED.
- `nc-health`: hardware health engine with hardware-derived thresholds, owner caps, hysteresis,
  trend prediction, and admission control.
- `nc-resources`: five-layer capacity view and a reservation ledger (property-tested).
- `nc-identity`: ECDSA P-256 device identity, SPKI fingerprints, challenge signatures.
- `nc-agent`: telemetry thread, local API (loopback, token, Host check), SQLite state, sharing
  policy, emergency stop, control-plane sign-in/registration/heartbeat.
- `nc-control-plane`: accounts (Argon2id), hashed session/device tokens, device registration and
  challenge auth, revocation, compute rooms and invites, hash-chained append-only audit log.
- Desktop app (Tauri 2 + React + Tailwind): Dashboard, Hardware, Devices, Compute rooms, Resource
  sharing, Performance, Security. Workloads and Migration are clearly marked as not yet available.
