# Phase 1 benchmark results — 2026-11-21

## Environment (Device A)

| | |
|---|---|
| Machine | Laptop, 12th Gen Intel Core i5-12500H (12 cores / 16 threads), 31.7 GiB RAM |
| GPU | NVIDIA GeForce RTX 3050 Laptop GPU, 4 GiB, driver 621.14, CUDA driver API 13.5, compute capability 8.6 |
| OS | Windows 11 Home (Insider Preview build 26340) |
| Power | AC, battery 91–93% |
| Rust | 1.100.0, `--release` (thin LTO, codegen-units = 1) |
| Agent config | defaults: 2 s active sampling, 5 s idle sampling after 60 s calm; heartbeat to a local control plane every 5 s |
| Background load | normal desktop use (browser, IDE); no Ncompute workloads |

## Agent idle overhead

Command: `scripts/bench/agent-idle.ps1 -Seconds 300`, started 75 s after agent launch (so the idle cadence is in
effect), with the desktop app closed.

```json
{ "window_s": 301, "cpu_ms": 890.6, "pct_of_one_core": 0.296, "pct_of_machine": 0.0185,
  "working_set_mib_avg": 55.2, "threads": 22 }
```

**Result: 0.30% of one core, 0.019% of the machine, 55 MiB. Target < 1%: met.**

Each sample includes the agent's self-reported footprint (`TelemetrySample.agent`). The debug build showed about
2.3% on the first sample, which is sysinfo's initial refresh, and about 0.3% at steady state.

Follow-up: 22 threads, because Tokio creates one worker per logical core. A 2–4 worker runtime would cut memory
with no throughput need on an idle agent. Tracked for Phase 3, when the executor's load profile is known.

## Local API latency

Command: `node scripts/bench/local-api-latency.mjs N PATH` (Node 20 `fetch`, keep-alive, 100 warm-up requests,
sequential). Times are full round trips measured by the client, so they include Node/undici overhead, the loopback
TCP stack, the token and Host check, and handler and serialization time.

| Path | Requests | p50 | p95 | p99 | max |
|---|---|---|---|---|---|
| `/v1/status` | 2000 | 0.538 ms | 0.958 ms | 1.531 ms | 4.283 ms |
| `/v1/telemetry/latest` (~6 KB JSON) | 2000 | 0.549 ms | 0.860 ms | 1.348 ms | 5.003 ms |
| `/v1/resources` | 1000 | 0.604 ms | 0.989 ms | 1.699 ms | 2.903 ms |

**Result: the agent's control overhead is under 1 ms at p95 even counted end to end. Target: met at p95.**
p99 end-to-end exceeds 1 ms. The agent-side share has not been isolated yet; a server-side timing histogram is
planned for the Phase 2 local API.

## Health engine on live hardware (functional, not a benchmark)

- A controlled fault injection (`gpu_temperature_c: 96`, overriding the real 55 °C) reached **CRITICAL on the first
  simulated sample**. GPU 0 was removed from admission and a critical notification was raised. The sample was
  labelled `simulated_fields: ["gpus.temperature_c"]`.
- After clearing the override, the state returned to HEALTHY only after 10 calm samples plus the 30 s dwell, as
  designed (no flapping).
- Thresholds were derived from the hardware (RTX 3050 Laptop: slowdown 97 °C, shutdown 100 °C): warm 77,
  throttling 87, critical 95 °C.
