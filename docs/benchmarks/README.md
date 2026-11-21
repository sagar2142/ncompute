# Benchmarks

Every number here was measured, not estimated. Each result file records hardware, OS, build profile, date,
command, and raw output. Targets come from the product spec and are **targets, not guarantees**.

| Target (spec §21) | Latest result | File |
|---|---|---|
| Local agent control overhead < 1 ms | end-to-end loopback round trip p50 0.54 ms, p95 0.96 ms, p99 1.53 ms (includes client overhead) | [phase-1.md](phase-1.md) |
| Idle agent CPU < 1% | 0.296% of one core (0.019% of machine), release build, 5-min window | [phase-1.md](phase-1.md) |
| Thermal monitoring without excessive polling | 2 s active / 5 s idle cadence; sampler lag recorded per sample | [phase-1.md](phase-1.md) |
| Scheduling decision < 10 ms p95 (small pool) | not yet measured (Phase 4) | — |
| No repeated connection setup per task | design: one QUIC connection per peer pair (Phase 2) | — |
| Recoverable checkpoint transfers, minimal migration interruption | not yet measured (Phases 7–8) | — |

Reproduce:

```powershell
cargo build --release -p nc-agent
.\target\release\nc-agent.exe                     # leave idle, desktop closed
.\scripts\bench\agent-idle.ps1 -Seconds 300
$env:MSYS_NO_PATHCONV=1; node scripts/bench/local-api-latency.mjs 2000 /v1/status
```
