# Contributing to Ncompute

This is a proprietary codebase. These rules exist so that a distributed runtime
that runs on other people's hardware stays correct, safe, and reviewable.

## Repository layout

| Path | What lives there | Owning team |
|---|---|---|
| `crates/` | Reusable Rust libraries (`nc-*`). No binaries. | per crate, see `.github/CODEOWNERS` |
| `services/` | Deployable Rust binaries: `nc-agent` (runs on every device), `nc-control-plane` (hosted). | runtime / control-plane |
| `apps/desktop/` | Tauri 2 + React desktop app. Talks **only** to the local agent. | desktop |
| `proto/` | Versioned protobuf contracts for the peer data plane. | platform-leads |
| `native/` | C++20 and CUDA C++ components. | accelerators |
| `python/` | Python SDK and PyTorch checkpoint adapter used inside workloads. | ai-runtime |
| `deploy/` | Worker container images, dev compose files. | accelerators / security |
| `docs/` | Architecture, ADRs, threat model, test strategy, benchmarks. | platform-leads |

Dependency direction is enforced by review: `services → crates`, `apps → (local agent API only)`,
`crates/nc-core` depends on nothing internal. See `docs/architecture/01-component-boundaries.md`.

## Workflow

1. Branch from `main`: `feat/<area>-<short>`, `fix/<area>-<short>`, `docs/...`.
2. Commits follow [Conventional Commits](https://www.conventionalcommits.org/):
   `feat(scheduler): add thermal headroom score`. Scope = crate or app name without `nc-`.
3. Any change to a wire format (`proto/`, `nc-api`), database schema, security boundary,
   or a cross-component interface needs an ADR in `docs/adr/` (copy `0000-template.md`).
4. PRs need: green CI, one review from the owning team, and for `nc-executor`,
   `nc-identity`, `deploy/docker` one review from `@ncompute/security`.

## Engineering rules (non-negotiable)

- **No fabricated data.** Telemetry, benchmark numbers and test results shown in UI, docs or PRs
  must come from real measurement. A sensor that is unavailable is reported as unavailable.
- **No placeholder features.** Unimplemented paths return a typed `Unsupported` error and are
  listed in `docs/capabilities.md`. They never silently succeed.
- **Hardware safety first.** Never bypass OS or firmware thermal/power management. Missing
  telemetry means conservative scheduling, never "assume healthy".
- **Remote code is untrusted.** It runs only inside the sandbox defined by `nc-executor`; it gets
  no host filesystem access beyond its job workspace.
- **Fencing on every commit.** Any output, checkpoint or state commit carries the execution epoch
  and is rejected if stale.

## Local checks

```powershell
cargo fmt --all
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
npm run -w apps/desktop typecheck
```

Control-plane integration tests need PostgreSQL:

```powershell
docker compose -f deploy/compose/dev.yml up -d postgres
$env:NC_TEST_DATABASE_URL = "postgres://ncompute:ncompute@localhost:55432/ncompute_test"
cargo test -p nc-control-plane
```
