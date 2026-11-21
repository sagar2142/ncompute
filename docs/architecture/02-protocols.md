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

### Transfer protocol (artifacts and checkpoints)

1. Sender: `TransferOffer { manifest_hash, manifest_bytes }`.
2. Receiver verifies `blake3(manifest_bytes) == manifest_hash`, computes which chunks it is
   missing from its own CAS, and replies `TransferWant { chunk_hashes }`. This step provides
   both **deduplication** and **resumption**: a transfer interrupted at chunk 700/1000 resumes
   by asking only for the 300 still missing.
3. Sender streams the requested chunks. Each carries `ChunkHeader { hash, raw_len,
   compression }`. The receiver hashes after decompression and rejects any mismatch.
4. Receiver: `TransferDone { stored, rejected }`. Rejected chunks are re-requested up to a
   bounded retry count.

Sender concurrency adapts to measured throughput and RTT: it starts at 2 chunks in flight and
grows while throughput rises, up to a cap of 16. Receiver memory is bounded by
`in_flight × chunk_size`.
