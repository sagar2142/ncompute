# ADR-0006: QUIC (Quinn) peer fabric with prioritized stream classes

- Status: accepted
- Date: 2026-11-21
- Owners: networking

## Context
Peers exchange small, latency-sensitive control messages and multi-GB checkpoints over the
same Internet path, often from behind NAT.

## Decision
- One Quinn endpoint (one UDP socket) per agent, and one connection per peer pair, reused
  for all traffic.
- Channel classes map to stream types and priorities: control 100, dispatch 80, telemetry
  20, artifacts 10, checkpoints 5 (40 during a migration).
- Heartbeats and RTT probes travel as QUIC datagrams.
- STUN is demultiplexed on the same socket, so hole-punched mappings serve QUIC.
- The relay forwards ciphertext only.

## Consequences
Channels don't block each other at the head of the line. Each path has one congestion
controller, so bulk transfers still share bandwidth with control traffic, but control frames
are scheduled first. We maintain a small ICE-like candidate procedure instead of full ICE.

## Alternatives considered
- TCP+TLS over several connections: head-of-line blocking and more handshakes.
- WebRTC data channels: a heavier stack (SCTP over DTLS).
- libp2p: a large dependency with less control over priorities.
