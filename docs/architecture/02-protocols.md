# 02 — Shared Protocols

Three protocol surfaces, each matched to its traffic
([ADR-0006](../adr/0006-peer-transport-quic.md), [ADR-0009](../adr/0009-api-encodings.md)).

| Surface | Between | Encoding | Transport |
|---|---|---|---|
| Local API | desktop ⇄ local agent | JSON (`nc-api::local`) | HTTP/1.1 on `127.0.0.1`, bearer token |
| Control API | agent ⇄ control plane | JSON (`nc-api::control`) | HTTPS (TLS 1.3) |
| Peer fabric | agent ⇄ agent | Protobuf (`proto/ncompute/v1`) | QUIC (TLS 1.3, mutual auth), ALPN `nc/1` |

## 1. Local API (desktop → agent)

- Bound to `127.0.0.1:<port>` only, never `0.0.0.0`. The port and a random 256-bit token are
  written to `<data_dir>/agent.json`, readable only by the current user (on Windows the file
  inherits the user-profile ACL).
- Each request carries `Authorization: Bearer <token>`, compared in constant time.
- Version prefix `/v1`. Breaking changes require `/v2` served side by side for one release.

| Method | Path | Purpose |
|---|---|---|
| GET | `/v1/status` | agent version, device id, control-plane connectivity |
| GET | `/v1/hardware` | inventory (static) |
| GET | `/v1/telemetry/latest` | latest sample + health report |
| GET | `/v1/telemetry/history?seconds=N` | ring buffer (bounded, in memory) |
| GET/PUT | `/v1/sharing` | owner sharing policy (PUT applies immediately, locally) |
| GET | `/v1/resources` | 5-layer capacity view |
| POST | `/v1/emergency-stop` | stop all remote workloads now, revoke sharing |
| GET/POST | `/v1/jobs` … | submit/list jobs (proxied to the control plane with the user session) |
| POST | `/v1/jobs/{id}/checkpoint` · `/v1/jobs/{id}/migrate` | operator actions |
| GET | `/v1/peers` | peer connections and network stats |
| GET | `/v1/audit` | local audit log |

## 2. Control API (agent → control plane)

Authentication:

1. A **user** logs in with email and password (Argon2id hash at rest) and gets an opaque
   session token. The server stores only its BLAKE3 hash.
2. A **device** registers under a user session by submitting its public key and self-signed
   certificate ([ADR-0005](../adr/0005-device-identity.md)). The control plane records the
   SPKI fingerprint as the device's identity.
3. Afterwards the device authenticates with **challenge–response**: `POST /v1/devices/auth/challenge`
   returns a nonce; the device signs `"nc-device-auth-v1" ‖ device_id ‖ nonce` with its key and
   gets a short-lived device token.

Lease and epoch semantics on this API are defined in [08-migration-and-recovery](08-migration-and-recovery.md).
Every mutating call that affects a job carries `execution_epoch`; the server answers
`409 STALE_EPOCH` when it no longer matches.

## 3. Peer fabric (agent ⇄ agent)

One QUIC connection per peer pair, reused for all traffic. Channels map to stream classes
with explicit send priorities, so a 2 GB checkpoint never delays a lease-critical control
message:

| Channel | QUIC primitive | Priority | Notes |
|---|---|---|---|
| Control | 1 long-lived bidirectional stream | 100 | small request/response envelopes |
| Heartbeat / RTT probe | QUIC **datagrams** | n/a | unreliable on purpose; no head-of-line blocking |
| Workload dispatch | bidirectional stream per request | 80 | |
| Logs & telemetry | unidirectional stream per subscription | 20 | lossy under backpressure (drop oldest) |
| Artifact transfer | bidirectional stream per transfer | 10 | have/want negotiation, then chunks |
| Checkpoint transfer | bidirectional stream per transfer | 5 (raised to 40 during an active migration) | same as artifacts |

### Framing

```
frame   := varint(len) ‖ Envelope (protobuf, len bytes)
chunk   := ChunkHeader frame ‖ raw bytes (ChunkHeader.compressed_len)
```

- Maximum envelope size is 1 MiB, enforced before allocating. Chunk bodies stream
  through a fixed-size buffer and are never fully buffered beyond chunk size (≤ 8 MiB).
- Each stream begins with a `StreamHello { channel, request_id }` so the receiver can route
  it and apply per-channel limits.

### Versioning

- Protobuf package `ncompute.v1`. Fields are added, never renumbered or retyped. Removed
  fields are `reserved`.
- ALPN `nc/1`. A future incompatible protocol uses `nc/2` and peers negotiate it.

### Reachability (ADR-0014)

The fabric owns its UDP socket. QUIC runs with `grease_quic_bit(false)`, so a datagram whose
two top bits are zero is never QUIC; those go to a side channel on the same port (RFC 7983):

| First byte | Message | Purpose |
|---|---|---|
| 0x00–0x01 | STUN Binding (RFC 5389) | learn the server-reflexive address of the QUIC socket |
| 0x3A `NCR` | relay control: `ALLOCATE`, `ALLOCATED`, `ERROR`, `BIND`, `BOUND` | open/join a relay session, bind this side |
| 0x3B `NCP` | punch | open this side's NAT for the dialer's QUIC Initials; ignored on receipt |

Order: host and server-reflexive candidates (direct, with punching) → after 8 s, the relay if
a ticket was offered and the owner allows it. Relay tickets (`v1.<hex json>.<hex mac>`) name
the device pair and the holder; the relay verifies them with a secret shared with the control
plane and forwards only between the two bound sides. QUIC/TLS are end-to-end.

### Transfer protocol (artifacts and checkpoints) — `nc-transfer`, ADR-0013

Pull model: the receiver asks, holders answer.

1. **Manifest.** Receiver → any holder: `FetchManifest { manifest_hash }`. Holder:
   `TransferOffer { manifest_bytes }`. The receiver checks `blake3(manifest_bytes) ==
   manifest_hash` and closes the exchange with an empty `TransferWant`.
2. **Missing set.** The receiver computes which chunks its own CAS lacks. This gives
   **deduplication** (consecutive checkpoints share most chunks) and **resumption** (an
   interrupted transfer asks only for what is still missing).
3. **Multi-source chunks.** All missing chunks go into one queue. Workers (default 2 per
   holder) on every reachable holder take batches and send `FetchChunks { chunk_hashes }`
   (≤ 256). The holder streams `ChunkHeader { hash, raw_len, stored_len, compression }` + bytes
   for each, or ends with `ErrorReply { MISSING }`. Work stealing balances holders by speed.
4. **Verification.** The receiver decodes and checks BLAKE3 of every chunk before keeping it.
   A batch that fails (holder gone, chunk missing, chunk corrupt) is requeued for another
   holder, and the failing holder stops taking work. The fetch fails only when no holder can
   supply a chunk.
5. **Adaptive batches.** Each worker doubles its batch while requests finish in < 250 ms and
   halves it above 1 s, aiming for ~500 ms per request. Receiver memory is bounded by
   `workers × one chunk` (chunks are read one at a time).

The original single-stream exchange (`TransferWant` with chunk hashes after the offer) is
still served for compatibility.

### Link measurement

`BandwidthProbe { bytes ≤ 8 MiB }` on the artifact channel (priority 10): the holder answers
`ProbeData { bytes }` and that many bytes, or `ErrorReply { RATE_LIMITED }` (one probe per
peer per 2 min). Agents probe each connected peer with 4 MiB on connect and every 15 min,
only while they share compute. Results (and every real transfer ≥ 256 KiB) feed the link
monitor; heartbeats carry the per-peer estimate (RTT p50/p95, jitter, loss, throughput),
direction *peer → this device*.
