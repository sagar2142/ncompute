# Benchmarks

Every number here was measured, not estimated. Each result file records hardware, OS, build profile, date,
command, and raw output. Targets come from the product spec and are **targets, not guarantees**.

| Target (spec §21) | Latest result | File |
|---|---|---|
| Local agent control overhead < 1 ms | end-to-end loopback round trip p50 0.54 ms, p95 0.96 ms, p99 1.53 ms (includes client overhead) | [phase-1.md](phase-1.md) |
| Idle agent CPU < 1% | 0.296% of one core (0.019% of machine), release build, 5-min window | [phase-1.md](phase-1.md) |
| Thermal monitoring without excessive polling | 2 s active / 5 s idle cadence; sampler lag recorded per sample | [phase-1.md](phase-1.md) |
| Scheduling decision < 10 ms p95 (small pool) | p95 0.013 ms at 64 candidates, 0.18 ms at 256 (pure decision, release build) | [phase-3-4.md](phase-3-4.md) |
| No repeated connection setup per task | one QUIC connection per peer pair, reused by every stream; reconnect 3 s after both agents restart | [phase-2.md](phase-2.md) |
| Recoverable checkpoint transfers | dedup + resume: an interrupted fetch moves only the missing chunks (component test); multi-source 1,085 → 1,945 Mbit/s with two holders (loopback) | [phase-9.md](phase-9.md), [hardening.md](hardening.md) |
| Minimal migration interruption | **0.6–0.8 s** pause → resume with destination pre-warming (was 5.8–6.5 s cold), bitwise-identical PyTorch continuation | [hardening.md](hardening.md), [phase-7-8.md](phase-7-8.md) |
| Automatic migration on thermal pressure | moved 27.6 s after SIMULATED throttling began, bitwise identical | [phase-10-11.md](phase-10-11.md) |

Reproduce:

```powershell
cargo build --release -p nc-agent
.\target\release\nc-agent.exe                     # leave idle, desktop closed
.\scripts\bench\agent-idle.ps1 -Seconds 300
$env:MSYS_NO_PATHCONV=1; node scripts/bench/local-api-latency.mjs 2000 /v1/status
```
