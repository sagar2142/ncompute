# ADR-0009: JSON for management APIs, Protobuf for the peer data plane

- Status: accepted
- Date: 2026-11-21
- Owners: platform-leads

## Context
Management traffic is low-rate and benefits from being easy to debug. Peer traffic is
high-rate and must stay compatible across versions for a long time.

## Decision
- Local API and control API: JSON over HTTP, with shared Serde DTOs in `nc-api`.
- Peer fabric: Protobuf (`prost`) messages from `proto/ncompute/v1`, length-delimited with a
  varint prefix.

## Consequences
There are two schema systems to maintain. Keeping the domain types in `nc-core` and treating
both encodings as thin mappings over them limits the cost.
