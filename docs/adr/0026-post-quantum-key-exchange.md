# ADR-0026: Post-quantum hybrid key exchange

- Status: accepted
- Date: 2026-12-02
- Owners: transport, security

## Context
Peer QUIC connections and control-plane HTTPS use TLS 1.3 with X25519 key exchange. Traffic
recorded today (checkpoints, datasets, job inputs) could be decrypted later by a
cryptographically relevant quantum computer ("harvest now, decrypt later").

## Decision
- `nc_transport::tls::provider()` uses rustls' aws-lc-rs provider with `prefer-post-quantum`.
  TLS 1.3 key exchange is the hybrid **X25519MLKEM768** (ML-KEM-768, FIPS 203, plus X25519):
  confidential unless both algorithms are broken.
- Authentication is unchanged: pinned ECDSA P-256 device and control-plane keys, TLS 1.3 only.
- Peers that do not offer the hybrid group (older Ncompute builds) agree on X25519, so mixed
  versions keep working during an update.

## Consequences
- The ClientHello grows by about 1.2 KB (the ML-KEM key share); QUIC spreads it over more
  Initial packets. No extra round trips with peers of this build.
- `aws-lc-sys` builds C code: MSVC on Windows (prebuilt NASM objects), the system C compiler on
  Linux. `ring` remains for reqwest and for the compatibility test.
- Signatures are still classical. Post-quantum signatures (ML-DSA) wait for rustls and
  WebPKI support; recorded traffic is already protected by the key exchange.
