# ADR-0003: Desktop app talks only to the local agent

- Status: accepted
- Date: 2026-11-21
- Owners: desktop, runtime

## Context
The agent must keep running, holding leases and enforcing limits, while the UI is closed.
The UI must show real telemetry with sub-millisecond local overhead.

## Decision
The agent exposes a versioned JSON HTTP API on `127.0.0.1`, guarded by a random 256-bit
bearer token stored in a file only the current user can read. The Tauri backend reads the
token and proxies typed commands to the agent, so the React frontend never sees the token.
The desktop never talks to the control plane or to peers directly.

## Consequences
The agent is the single authority on each machine, and the UI is replaceable. The local API
is a security boundary (threat T8), so it needs Host-header validation and constant-time
token comparison.

## Alternatives considered
- Embedding the agent in the Tauri process. Rejected: closing the window would drop leases.
- Named pipes. Deferred: HTTP is easier to test, and loopback costs about 0.1 ms.
