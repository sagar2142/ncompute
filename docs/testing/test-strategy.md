# Test Strategy

## Levels

| Level | Scope | Where | Runs in CI |
|---|---|---|---|
| Unit | pure logic: health thresholds and hysteresis, ledger arithmetic, scheduler filters and scores, migration transitions, manifest canonicalization | `crates/*/src` `#[cfg(test)]` | yes |
| Property | invariants: ledger never over-reserves; health never de-escalates without the dwell time; migration never leaves two holders; CDC chunking round-trips | `proptest` in the same crates | yes |
| Component | one crate against real IO: CAS on a temp dir, QUIC between two endpoints on loopback, sandbox runner against Docker | `crates/*/tests` | QUIC + CAS yes; Docker on Linux runners |
| Service integration | control plane with a real Postgres; agent with a real SQLite | `services/*/tests` | yes (Postgres service container) |
| System (multi-agent) | control plane + 2 agents on one host with distinct data dirs and ports; job submit → run → checkpoint → migrate → complete | `tests/e2e` (scripts) | nightly |
| Real-device | two machines on separate networks (Device A Windows + RTX 3050, Device B Linux + NVIDIA) | runbook `docs/runbooks/two-device-test.md` | manual, results recorded |

## Fault injection (system level)

Controlled, never physical. Hardware is never deliberately overheated.

| Scenario | Injection |
|---|---|
| High CPU utilization | `stress`-style load inside a separate container; assert scheduler reroutes new work |
| Memory pressure | allocate inside a container to a target %; assert admission reduction and OOM handling |
| Thermal escalation | `nc-telemetry` **replay source**: feed recorded or synthesized samples (e.g., GPU slowdown reasons set) to the health engine of a running agent through a test-only, feature-gated injection endpoint |
| Device disconnection | kill the agent process; assert lease expiry → reschedule from checkpoint, no double commit |
| Network interruption | drop the agent's UDP traffic (Windows Firewall rule / `iptables` on Linux) for N seconds; assert self-fencing |
| Owner revocation | PUT sharing policy with `enabled=false`; assert stop within 10 s |
| Interrupted transfer | cancel a transfer mid-way; resume; assert only missing chunks move |
| Control-plane restart | restart the process mid-migration; assert the state machine resumes |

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
