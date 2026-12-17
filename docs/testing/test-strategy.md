# Test Strategy

## Levels

| Level | Scope | Where | Runs in CI |
|---|---|---|---|
| Unit | pure logic: health thresholds and hysteresis, ledger arithmetic, scheduler filters and scores, migration transitions, manifest canonicalization | `crates/*/src` `#[cfg(test)]` | yes |
| Property | invariants: ledger never over-reserves; health never de-escalates without the dwell time; migration never leaves two holders; CDC chunking round-trips | `proptest` in the same crates | yes |
| Component | one crate against real IO: CAS on a temp dir, QUIC between two endpoints on loopback, sandbox runner against Docker | `crates/*/tests` | QUIC + CAS yes; Docker on Linux runners |
| Service integration | control plane with a real Postgres; agent with a real SQLite | `services/*/tests` | yes (Postgres service container) |
| Engine (Windows) | the Ncompute engine end to end: install into WSL, start, mutual TLS, load an image, hardened job (no drives, no network, uid 65534), CUDA through CDI, remove | `crates/nc-engine` `engine_end_to_end` (`--ignored`, needs WSL 2 and the engine bundle) | no (Windows + WSL only); run before releases |
| System (multi-agent) | control plane + 2 agents on one host with distinct data dirs and ports; job submit → run → checkpoint → migrate → complete | `tests/e2e` (`scripts/e2e-up.*`, `tests/e2e/run-all.mjs`) | on demand (`.github/workflows/nightly-e2e.yml`, Linux runner); on a PC `scripts/check.ps1 -System` |
| Real-device | two machines on separate networks (Device A: Windows + RTX 3050; Device B: Windows laptop, no GPU) | runbook `docs/runbooks/two-device-test.md` | manual, results recorded |

## Fault injection (system level)

Controlled, never physical. Hardware is never deliberately overheated.

| Scenario | Injection |
|---|---|
| High CPU utilization | `stress`-style load inside a separate container; assert scheduler reroutes new work |
| Memory pressure | allocate inside a container to a target %; assert admission reduction and OOM handling |
| Thermal escalation | `nc-telemetry` **replay source**: feed recorded or synthesized samples (e.g., GPU slowdown reasons set) to the health engine of a running agent through a test-only, feature-gated injection endpoint |
| Device disconnection | kill the agent process; assert lease expiry → reschedule from checkpoint, no double commit |
| Network interruption | the worker reaches the control plane through a TCP proxy the test cuts for 40 s while the control plane stays up; assert the worker self-fences before the job is re-granted (`13-partition.mjs`) |
| Owner revocation | PUT sharing policy with `enabled=false`; assert stop within 10 s |
| Interrupted transfer | cut a rate-limited QUIC fetch mid-way; fetch again; assert only missing chunks move and the result is byte-identical (component test `nc-transfer::interrupted_transfer_resumes_with_only_the_missing_chunks`) |
| Control-plane restart | kill and restart the control plane mid-migration; assert the migration completes and the result is bitwise identical (`14-cp-restart-migration.mjs`) |

## Benchmarks

Recorded in `docs/benchmarks/` with hardware, OS, build profile, date and raw numbers.
Report p50/p95/p99 where it applies.

- Local agent API overhead (`GET /v1/status` round trip on loopback)
- Scheduler placement latency (criterion; 8/64/256 candidates)
- Agent idle CPU (process CPU time over 10 min idle)
- QUIC peer RTT vs ICMP RTT (overhead), throughput for a 1 GiB transfer, control-message
  latency *during* a bulk transfer (priority isolation)
- Checkpoint pipeline: create, ingest, transfer, verify, restore; dedup ratio between
  consecutive checkpoints
- Migration interruption: pause → resume wall time

Results that have not been measured are never written down as results.
