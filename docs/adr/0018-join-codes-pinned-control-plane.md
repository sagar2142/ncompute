# ADR-0018: Join codes carry a pinned control plane key

- Status: accepted
- Date: 2026-11-23
- Owners: security, networking, desktop

## Context
A small group (friends, a lab) hosts its control plane on one laptop on a home network.
That laptop has no domain name and no certificate from a public CA, so the earlier LAN
test used plain HTTP (`--allow-http-lan`): session tokens and passwords crossed the network
in the clear, and anyone on the same Wi-Fi could impersonate the host. Joining also needed
an address, an account and an invite code typed into three places.

## Decision
- **The control plane serves HTTPS with its own key** (`--tls-dir`): an ECDSA P-256 key and
  self-signed certificate, created on first start (DPAPI-protected on Windows) and kept, with
  `pin.txt` holding its SPKI fingerprint. TLS 1.3 only; handshakes run off the accept loop
  with a timeout and a cap on concurrent handshakes.
- **A join code** is one string with everything a new device needs: the control plane's
  IPv4 address and port, the first 16 bytes of its key's fingerprint, and the room invite
  (60 bits). Version byte, two check bytes (BLAKE3) so typos are reported as typos,
  Crockford base32 in groups of five (≈ 55 characters). For a public deployment the code
  carries a DNS name instead and normal certificate validation applies (no pin).
- **The agent pins the key**: for a pinned control plane its HTTPS client accepts exactly a
  certificate whose SPKI fingerprint starts with the pin (TLS 1.3 handshake signature still
  verified); there is no fallback to an unpinned client. The pin is stored with the URL.
- **One-step join** (`POST /v1/onboard/join`): decode, create an account for the device's
  owner on that control plane (random password, DPAPI-protected on the device), join the
  room, turn sharing on with modest limits, share the device. `POST /v1/rooms/{id}/join-code`
  makes a code for the host side.
- `--allow-http-lan` remains for development only.

## Consequences
- Nobody on the network can read session tokens or pose as the host without the host's key;
  a wrong key fails the join with a clear message.
- The code is a capability: whoever has it (before expiry and use limits) can join the room.
  It should be sent privately; rooms keep their owner controls (remove device/member).
- 128-bit pin: a second preimage on truncated SHA-256 is out of reach.
- Rotating the host key (deleting `--tls-dir`) invalidates every device's pin; devices must
  join again. Key rotation with overlap is future work.

## Alternatives considered
- **A public CA certificate** (Let's Encrypt) needs a domain and port 80/443 or DNS
  control: not available on a home laptop.
- **Local CA installed into Windows' trust store:** an administrator action that would
  trust that CA for every website. Pinning trusts one key for one purpose.
- **PAKE on the invite code** (SPAKE2): authenticates without a pin, but the 60-bit invite
  would have to resist online guessing on its own, and we already need TLS for the API.
