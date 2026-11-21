# Security Policy

Ncompute runs code submitted by one party on hardware owned by another. Security
defects are treated as P0.

## Reporting

Report suspected vulnerabilities privately to the security team (security@ the
company domain once provisioned). Do not open a public issue. Include affected
component, version, reproduction steps and impact.

## Scope of special concern

- Sandbox escape from a workload container to the host (`nc-executor`, `deploy/docker`).
- Authentication or authorization bypass (device identity, room membership, sharing policy).
- Execution-ownership violations (two workers committing for one job execution; fencing bypass).
- Checkpoint or artifact tampering that passes integrity verification.
- Any path that exposes host files outside a job workspace.
- Any path that defeats thermal/power safeguards.

The design-level threat model is in [docs/security/threat-model.md](docs/security/threat-model.md).

## Supported versions

Pre-1.0: only the latest `main` build is supported.
