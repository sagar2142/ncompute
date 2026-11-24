# Phase 2 results: secure peer fabric — 2026-11-21

Environment: Device A (see [phase-1.md](phase-1.md)). Two agents on the **same machine** with separate data dirs,
identities, accounts and ports, bound to loopback (`127.0.0.1:47620/47621`). Loopback has no propagation delay, so
these numbers show protocol and implementation overhead, not Internet performance. The real two-network test
waits for Device B (a second Windows laptop, no GPU; see `docs/testing/test-strategy.md`).

## Functional (live processes, debug build)

| Check | Result |
|---|---|
| Agents owned by different accounts discover each other only after sharing a room | ✅ connected within one heartbeat of the second device joining |
| Mutual TLS 1.3 with pinned SPKI fingerprints (no web PKI) | ✅ |
| Reconnect after both agents restart | ✅ 3 s after restart |
| Room owner removes a device → peer connection torn down | ✅ within 4 s (next heartbeat). Remote side logged `ApplicationClosed: "peer no longer authorized"` |

## Link measurements (debug build, loopback)

| Metric | A → B | B → A |
|---|---|---|
| Heartbeat-datagram RTT (EWMA) | 1.17 ms (9 samples) | 1.27 ms (10 samples) |
| RFC 3550 jitter | 0.15 ms | 0.16 ms |
| QUIC path smoothed RTT | 3.4 ms | 3.2 ms |
| Packet loss (QUIC path stats) | 0 | 0 |
| Control-channel ping (request/response on a new stream) | 0.59–0.91 ms (5 samples) | — |

The QUIC smoothed RTT is above the datagram RTT because it includes ACK delay (QUIC's default max ACK delay is
25 ms, and the estimator is conservative). The scheduler uses the datagram RTT percentiles.

## Priority isolation (release build, `nc-transport` test)

32 MiB streamed on the **checkpoint** channel (priority 5) while 20 control pings (priority 100) ran on the same
connection: **control ping p50 0.93 ms, max 2.96 ms**. Bulk traffic did not starve control messages.

Command:
`cargo test --release -p nc-transport unsupported_channels_are_refused_and_bulk_does_not_block_control -- --nocapture`

## Automated security tests (`crates/nc-transport/src/tests.rs`)

- A wrong server fingerprint is rejected by the client.
- An unpinned client is rejected by the server.
- Revocation (`set_peers` without the peer) closes the live connection.
- Unsupported channels get an `UNSUPPORTED` error, not a hang.
