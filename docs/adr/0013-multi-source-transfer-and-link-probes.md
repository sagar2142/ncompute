# ADR-0013: Multi-source pull transfers and active link probes

- Status: accepted
- Date: 2026-11-22
- Owners: networking, storage

## Context
Checkpoints move between devices on home and office connections, where a device's
**upload** is usually the bottleneck (often 10–40 Mbit/s). Replication (ADR-0008,
`replicas`) already leaves copies on several devices, but a receiver pulled from one holder
at a time, with one stream.

Placement and the migration cost model need link speeds. Passive measurement alone never
produced one: throughput was only recorded for transfers ≥ 256 KiB, and the checkpoints
seen so far are ~40 KB. Every decision fell back to an assumed 20 Mbit/s.

## Decision
- **Multi-source pull.** The receiver takes the manifest from any holder, queues the
  chunks it lacks, and runs workers on every reachable holder that take batches from the
  shared queue (`FetchChunks`). Faster holders take more (work stealing), so a receiver's
  download can use several holders' uploads at once. Every chunk is verified (BLAKE3)
  before it is kept, and failed batches are requeued to other holders, so a corrupt or
  partial replica costs time, never correctness.
- **Bounded active probes.** While a device shares compute it probes each connected peer:
  4 MiB at the lowest stream priority on connect, then every 15 minutes. The serving side
  answers one probe per peer per 2 minutes and never more than 8 MiB. Worst case that is
  about 0.56 Mbit/s of upload per peer (a misbehaving peer probing as often as allowed), against a 15-minute probe schedule that costs
  ≈ 0.04 Mbit/s.
- Links are reported in heartbeats in the direction data flows (*peer → reporter*), which is
  what a receiver needs.

## Consequences
- Placement prefers devices that hold the checkpoint or have a fast measured link to it.
  Each decision states whether the link was measured.
- A probe measures the path at that moment. It can be stale (up to 15 minutes) or
  pessimistic (it includes one round trip). Real transfers keep updating the estimate.
- The owner's `max_upload_mbps` is not enforced on transfers yet; probes are small enough
  not to matter, but large checkpoint uploads will need a token bucket (tracked in
  capabilities).
- Partial replicas: a holder missing one chunk stops serving that fetch entirely (simpler
  than per-holder exclusion lists). Fine while replicas are complete trees.
