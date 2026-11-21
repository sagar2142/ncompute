# Changelog

All notable changes are recorded here. Format: [Keep a Changelog](https://keepachangelog.com/),
versioning: SemVer (pre-1.0, minor bumps may break).

## [Unreleased]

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
