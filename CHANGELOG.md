# Changelog

All notable changes are recorded here. Format: [Keep a Changelog](https://keepachangelog.com/),
versioning: SemVer (pre-1.0, minor bumps may break).

## [Unreleased]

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
