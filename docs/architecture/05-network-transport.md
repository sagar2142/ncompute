# 05 — Network Fabric and Network Performance Monitor

## 1. Transport

- **Quinn (QUIC) on Tokio**, TLS 1.3 only (QUIC mandates it), `rustls` with the `ring`
  provider, ALPN `nc/1`.
- **Mutual authentication.** Each agent presents its device certificate. The verifier does
  not use web PKI. It accepts a peer only if the SHA-256 SPKI fingerprint matches the
  fingerprint the control plane issued for the expected `DeviceId`, and only if that device
  shares a room with us ([ADR-0005](../adr/0005-device-identity.md)).
- **One endpoint per agent** (one UDP socket) acts as both client and server, so
  connections are reused, and NAT mappings created by STUN and hole punching belong to the
  same socket QUIC uses.
- **Congestion control** is Quinn's default (CUBIC). We do not tune it until benchmarks show
  a need. BBR is available in Quinn as an experiment, behind config.
- **Keep-alive** 5 s; idle timeout 30 s. Reconnection uses exponential backoff with jitter
  (0.5 s → 30 s).

## 2. Reachability: direct, hole-punched, relayed

Candidates are gathered in an ICE-like order. They are not full RFC 8445 ICE, because we
control both ends:

1. **Host candidates**: local interface addresses (LAN peers connect directly).
2. **Server-reflexive candidates**: STUN Binding (RFC 8489) sent *from the QUIC socket*.
   The socket wrapper demultiplexes incoming STUN from QUIC by first byte per RFC 7983
   (`0x00–0x03` is STUN; QUIC long and short headers have bit `0x40` set).
3. **Relay candidate**: a UDP relay allocation on the control plane's relay port. The relay
   forwards opaque datagrams between two authenticated allocations, so QUIC stays end-to-end
   encrypted and the relay never sees plaintext.

Connection procedure, run by both peers at once and coordinated through the control plane's
rendezvous endpoint:

1. Exchange candidate lists.
2. Both sides send small punch datagrams to every remote candidate.
3. The side with the lower `DeviceId` initiates QUIC to each candidate pair in priority order,
   staggered 50 ms apart. The first successful handshake wins and the rest are cancelled.
4. If nothing has succeeded after 3 s, fall back to the relay.

**Upgrade from relay to direct.** While a peer is reached through the relay, the dialer tries
its direct candidates again every 60 s and the other side keeps punching on every heartbeat.
A direct handshake that succeeds replaces the relayed connection for new streams; the old one
closes after 20 s, so requests already in flight on it finish.

**Peer key trust** (ADR-0016). The control plane says which peers to pin, but each device
pins a peer's key on first use per device ID and refuses a different key later (critical
alert). Owners compare safety codes out of band; strict mode pins only verified peers.

**Relay overhead** is measured as `rtt_relay − rtt_direct` whenever both have been
observed. It is shown on the Performance page.

Physics is not negotiable. RTT is bounded below by propagation delay (≈ 1 ms per 100 km of
fiber, round trip). QUIC saves *handshake round trips* (1-RTT setup, connection reuse),
not propagation time. Latency is optimized by **doing fewer round trips** (batched control
messages, pipelined chunk requests) and by **placing compute near its data**.

## 3. Backpressure, bounded buffering, cancellation

- Every channel has a bounded `tokio::mpsc` queue. Logs and telemetry *drop oldest* when full,
  which is visible as a counter. Control and dispatch *apply backpressure* to the caller.
- Stream flow control is QUIC's, with per-connection receive windows sized
  `min(16 MiB, 2 × BDP estimate)`.
- Every operation takes a `CancellationToken`. Cancelling a transfer resets its stream
  (`RESET_STREAM`); chunks already stored stay stored, so a resumed transfer skips them.

## 4. Network performance monitor

Measurements prefer **passive** signals, so they cost almost no bandwidth:

| Metric | Method |
|---|---|
| RTT | Quinn path stats (`Connection::rtt()`), updated by normal ACK traffic; plus a 64-byte datagram probe every heartbeat (default 2 s) when the link is otherwise idle |
| Jitter | RFC 3550 smoothed mean of `|rttᵢ − rttᵢ₋₁|` |
| Packet loss | `lost_packets / sent_packets` from Quinn path stats, over a sliding window |
| Throughput | observed from real transfers (`bytes / wall time` per transfer, EWMA). An active probe (≤ 4 MiB) runs only when the scheduler needs an estimate and none is fresh (< 10 min) |
| Transfer time | recorded per transfer (bytes, chunks skipped by dedup, duration) |
| Stability | reconnect count, path changes, time since last disconnect |

Each metric keeps recent raw samples in a 120-entry ring buffer, plus EWMAs (α = 0.2) and
p50/p95/p99 over the window. The scheduler reads them through
`nc_core::net::LinkEstimate { rtt_ms, rtt_p95_ms, jitter_ms, loss, throughput_mbps,
freshness }`. Sampling intervals are configurable in the agent config (`[network]`).

## 5. Control plane connection and joining (ADR-0018)

- A public deployment serves the control plane behind normal HTTPS (CA certificate).
- A group hosted on a laptop runs `nc-control-plane --tls-dir`: its own ECDSA key and
  self-signed certificate, TLS 1.3 only, handshakes off the accept loop (10 s timeout, at
  most 256 at once).
- The **join code** carries the control plane's address, the first 16 bytes of its key's
  SPKI fingerprint and the room invite. The agent's HTTPS client for that control plane
  accepts only a key with that fingerprint prefix and never falls back to an unpinned
  client; long-running loops rebuild their client when the pin changes.

## 6. Job images between peers (ADR-0017)

`ImageCatalogQuery { wants: [reference, id] }` → `ImageCatalog { offers }` on the artifact
channel. A holder answers only for images it has under exactly that id; the first query
starts a `docker save` into its CAS (`preparing`), later ones return the archive's
manifest hash. The asker fetches the archive like any manifest tree (multi-source,
resumable, BLAKE3 per chunk), checks the archive's `index.json`/`manifest.json` against its
pinned list before loading, and the loaded image id after. Exports asked for in the last
24 h are kept from garbage collection.
