# ADR-0002: Modular monorepo with two backend binaries

- Status: accepted
- Date: 2026-11-21
- Owners: platform-leads

## Context
The product needs a per-device agent, a hosted coordinator and a desktop UI. Splitting into
many services would add network hops, deployment surface and failure modes, with no scaling
need to justify them.

## Decision
- One Cargo workspace plus one npm workspace, in a single repository.
- Exactly two backend binaries: `nc-agent` and `nc-control-plane`. All other Rust code is
  library crates under `crates/`, each with a single responsibility.
- Decision logic (health, ledger, scheduler, migration) is pure and does no IO. IO adapters
  wrap it.

## Consequences
Cross-component changes land atomically, with one lockfile and shared CI. Crate boundaries
must be policed in review, because the compiler will happily allow shortcuts.

## Alternatives considered
- Polyrepo. Rejected: the agent and control-plane protocols would drift apart.
- Microservices for scheduler, telemetry and storage. Rejected: no independent scaling need,
  and more partial failures.
