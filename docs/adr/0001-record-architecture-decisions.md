# ADR-0001: Record architecture decisions

- Status: accepted
- Date: 2026-11-21
- Owners: platform-leads

## Context
Elastic Compute spans OS internals, networking, security and ML runtimes. Decisions that are
made only implicitly in code get lost and then re-argued.

## Decision
Any decision that changes a wire format, a schema, a security boundary, a component
boundary or a safety policy is recorded as an ADR in `docs/adr/`. ADRs are numbered
sequentially and use `0000-template.md`. Once accepted, an ADR is not edited. A change is
made by a new ADR that supersedes the old one.

## Consequences
PRs touching those areas link an ADR. Reviewers reject boundary changes that have none.
