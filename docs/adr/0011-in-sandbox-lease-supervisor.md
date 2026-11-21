# ADR-0011: In-sandbox lease supervisor

- Status: accepted
- Date: 2026-11-21
- Owners: runtime, security

## Context
ADR-0007 fences *commits*: a worker that lost its lease cannot record output. But if the
agent process itself dies (crash, kill, OS shutdown race), the container it started keeps
running inside the engine. Fencing still holds, but the owner's machine runs a workload with
no supervision and no thermal oversight. We hit this case while designing the
device-failure test: Docker containers outlive the process that created them.

## Decision
- Worker images run a small supervisor (`python -m ncompute.supervise`) as the entrypoint,
  under `tini` (PID 1, `--init`). It starts the workload in its own process group and
  forwards signals.
- The agent writes `/nc/control/lease.json` (`deadline_unix`) atomically on start and on
  every successful renewal. `/nc/control` is mounted **read-only** into the sandbox.
- If the deadline passes, the supervisor stops the workload (SIGTERM, then SIGKILL after
  5 s) and exits 137, which stops the container.
- The workload cannot defeat this. It cannot write the lease file. If it kills the
  supervisor, tini exits and the container stops. It cannot signal tini (PID 1 of its
  namespace).
- When the agent observes an exit after its own deadline, it classifies it as *fenced*, not
  as a workload failure.

## Consequences
- An orphaned workload stops at `L − margin` (10 s with 15 s leases in tests) after the
  agent's last renewal, before the control plane re-grants at `L + grace`. Measured: orphan
  stopped 10.0 s after the kill, re-grant 19.2 s after the kill
  (docs/benchmarks/phase-3-4.md).
- Enforcement depends on the image using the Ncompute entrypoint. Ncompute-built worker
  images do. For third-party images an owner allow-lists, protection falls back to fencing
  (no commits) plus agent-restart reconciliation. This is documented in
  `docs/capabilities.md`.

## Alternatives considered
- A host-side watchdog service. Rejected: it is a second privileged process to install and
  keep alive, and it fails with the agent if both crash.
- Docker restart policies or container timeouts. Rejected: no notion of a renewable
  deadline.
