# Phase 9 results: measured links, multi-source transfers, NAT traversal — 2026-11-22

Environment: Device A (see [phase-1.md](phase-1.md)), Docker Desktop (WSL2). Agents on one laptop over pinned-mTLS
QUIC on **loopback**: these numbers describe the software path (QUIC, BLAKE3 verification, fsync'd writes), **not** a
WAN link. Real-network numbers need a second network (Device B).

## Transfer throughput (`nc-transfer`, release build)

`cargo test -p nc-transfer --release -- --ignored --nocapture fetch_throughput`: 64 MiB of incompressible data
(~64 CDC chunks), receiver with an empty store, best of 3.

| Shape | Time | Throughput |
|---|---|---|
| 1 holder, 1 request in flight | 495 ms | 1,085 Mbit/s |
| 1 holder, 2 requests in flight (default) | 390 ms | 1,377 Mbit/s (+27%) |
| 1 holder, 4 requests in flight | 356 ms | 1,508 Mbit/s |
| **2 holders, 2 requests each (default)** | **276 ms** | **1,945 Mbit/s (+79%)** |

On loopback, the gain comes from overlapping network receive with verification and disk writes, and from two senders
reading their stores in parallel. On real links, the second effect matters more: a receiver can draw on several
holders' **uploads** at once, and upload is usually the bottleneck on home connections. That WAN gain is expected,
not yet measured.

## Link probes (live agents, `12-links.mjs`, debug builds)

| Link (data direction) | RTT p50 / p95 | Jitter | Loss | Throughput (4 MiB probe) |
|---|---|---|---|---|
| agent-b → HEMANTH | 1.31 / 2.28 ms | 0.30 ms | 0.00% | 395 Mbit/s |
| HEMANTH → agent-b | 1.38 / 2.20 ms | 0.23 ms | 0.31% | 387 Mbit/s |

Probes ran within 2 s of sharing being enabled. The control plane held the same values from heartbeats (age < 1 s).
Debug builds are ~5× slower than release here; the numbers are for verification, not capacity planning.

## Measured links in decisions (live agents)

- **Rebalancer cost model** (`10-auto-migration.mjs`, `REPLICAS=1`, so the destination has to pull): transfer cost
  `0.005 s` with basis **"46538 B over the measured link: 387 Mbit/s, 1.3 ms RTT"**. Before this phase the same input
  read "assumed 20 Mbit/s, 3 × 100 ms RTT" (0.32 s). Automatic migration completed, **bitwise identical**, resumed at
  step 153, interruption 5.1 s.
- **Manual on-demand migration** (`06-migration-ondemand.mjs`) through the new `FetchChunks` path: 36,500 B
  (2 chunks) in 28 ms, interruption 4.96 s, **bitwise identical**, resumed at step 136.
- **Placement** (unit test): for a 400 MiB checkpoint, the replica holder pays 0 s of transfer and wins even when
  busier; a device with a measured 900 Mbit/s link pays < 5 s; an unmeasured device pays > 150 s at the 20 Mbit/s
  fallback. Each score states whether its link was measured.

## Robustness (unit tests with real fabrics and stores)

| Case | Result |
|---|---|
| Two holders, 24 MiB | both served chunks; restored bytes identical; second fetch moved 0 B (`local`) |
| A holder serves flipped bytes for some chunks | BLAKE3 rejects them, the batch is requeued, the other holder completes the tree; the corrupt holder is reported |
| A holder lacks half the chunks (partial replica) | `MISSING`, requeued, completed from the other holder |
| No holder has a chunk | clean error naming the holders and reasons |
| Probe twice within the interval | second one `RATE_LIMITED`; oversized requests clamped to 8 MiB |

## Part 2: NAT traversal (STUN, relay)

Setup: `nc-relay` on 127.0.0.1:3478, the control plane offering it, and both agents started with `--force-relay`
(test flag: skip direct candidates), so the **only** path between them is the relay.

| Check | Result |
|---|---|
| STUN from the QUIC socket | both agents learned their mapped address (`127.0.0.1:47620/47621` on loopback, as expected) |
| Relay session | one session per pair (both tickets map to it); both agents "connected through relay" ~7 s after start |
| Pinned mutual TLS end to end | unchanged: the relay never sees keys; `relayed: true` reported on both sides and in heartbeats |
| Migration over the relay (`06-migration-ondemand.mjs`) | 36,535 B in 29 ms, interruption 4.87 s, **bitwise identical**, resumed at step 132 |

Relay overhead (loopback, debug builds; same machine, same scenario, direct numbers from part 1):

| Link | RTT p50 | RTT p95 | Throughput (4 MiB probe) |
|---|---|---|---|
| direct | 1.31–1.38 ms | 2.20–2.28 ms | 387–395 Mbit/s |
| via relay | 1.98–2.12 ms | 2.24–2.49 ms | 290–331 Mbit/s |

The relay counted 7 dropped datagrams in the first minute: QUIC Initials that arrived before the second side had
bound. QUIC retransmits them. On the internet the relay adds its own path: device → relay → device instead of
device → device.

Automated coverage: STUN encode/decode (RFC 5769 sample), relay control round trip, tickets (sign, verify,
tamper, expiry, shared session), relay server (STUN answer, allocation, forged ticket refused, forwarding only
between bound sides, stranger dropped, rate cap, port range), side channel coexisting with live QUIC, STUN from
the fabric socket, relay-only connection with pinned TLS and 4 MiB bulk transfer, control-plane tickets per
holder.

## Not done

- **Hole punching across real NATs**: implemented, not verified. It needs two networks.
- WAN measurements of all of the above.
- Upgrading a relayed connection to a direct one when a direct path appears later.
- The owner's upload cap on transfers; per-source rate limiting of STUN on the relay.
