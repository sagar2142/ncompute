# Ncompute — Elastic Compute

Securely pool the computing resources of several computers that their owners explicitly chose to share. Run workloads
on them inside isolated sandboxes, protect each machine's hardware health, and move checkpoint-capable workloads
between computers without losing progress.

> Proprietary and confidential. © 2026 Ncompute. See [LICENSE](LICENSE).

## Repository map

```
apps/desktop/            Tauri 2 + React + TypeScript + Tailwind desktop app (talks only to the local agent)
services/nc-agent/       Node agent: telemetry, health, resource ledger, local API, control-plane client
services/nc-control-plane/  Axum + PostgreSQL: accounts, devices, rooms, leases, audit
crates/                  Libraries (nc-core, nc-health, nc-resources, nc-telemetry, nc-identity, nc-api, …)
proto/ncompute/v1/       Peer data-plane Protobuf contracts
docs/                    Architecture, ADRs, threat model, test strategy, benchmarks, runbooks
deploy/                  Dev compose files and worker container images
```

Start with [docs/architecture/00-overview.md](docs/architecture/00-overview.md). What works today and what does not is
in [docs/capabilities.md](docs/capabilities.md). Phase status is in [docs/roadmap.md](docs/roadmap.md).

## Prerequisites

| Tool | Version used | Notes |
|---|---|---|
| Rust | 1.100.0 (pinned in `rust-toolchain.toml`) | MSVC toolchain on Windows |
| Visual Studio Build Tools | 2022, "Desktop development with C++" | linker + Windows SDK |
| Node.js | ≥ 20.10 | desktop frontend |
| protoc | ≥ 3.21 | peer protocol codegen |
| Docker Desktop / Engine | recent | workload sandbox (Phase 3+) and dev PostgreSQL |
| NVIDIA driver | any recent | optional; NVML ships with the driver, no CUDA toolkit needed on the host |

## Quick start (single machine)

```powershell
. .\scripts\dev-env.ps1                                   # toolchain on PATH

docker compose -f deploy/compose/dev.yml up -d postgres   # control-plane database
$env:NC_DATABASE_URL = "postgres://ncompute:ncompute@127.0.0.1:55432/ncompute"
cargo run -p nc-control-plane                             # http://127.0.0.1:47700

cargo run -p nc-agent                                     # local agent on 127.0.0.1:47610

npm install
npm run -w apps/desktop tauri dev                         # desktop app
```

In the app, open **Security**, then sign in (or create an account) against `http://127.0.0.1:47700`. This computer
registers itself. Plain `http://` is accepted only for localhost; any other control plane must use `https://`.

To run a second agent on the same machine (to test multi-device features):

```powershell
cargo run -p nc-agent -- --quic-bind 127.0.0.1:47620                       # agent A
cargo run -p nc-agent -- --data-dir C:\dev\ncompute-agent-b --api-port 47611 `
                         --quic-bind 127.0.0.1:47621 --device-name agent-b   # agent B
```

Sign each agent in (agent B with a second account), share both into one compute room, and they connect to each
other directly over pinned mutual-TLS QUIC. The **Dashboard → Network** card shows the measured link.

## Checks

```powershell
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
$env:NC_TEST_DATABASE_URL = "postgres://ncompute:ncompute@127.0.0.1:55432/ncompute"
cargo test --workspace
npm run -w apps/desktop typecheck
```

## Engineering principles

Real telemetry only, with unknown shown as unknown. Hardware safety comes before throughput. Remote code is
untrusted. Every commit is fenced by an execution epoch. No placeholder features: anything not built yet returns a
typed `Unsupported` error and is listed in [docs/capabilities.md](docs/capabilities.md). See
[CONTRIBUTING.md](CONTRIBUTING.md).
