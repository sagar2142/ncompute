# ADR-0016: Peer keys pinned on first use and verified by owners

- Status: accepted
- Date: 2026-11-22
- Owners: security, networking

## Context
Devices pin peer keys (SPKI fingerprints) that the control plane hands out in heartbeat
responses (ADR-0005/0006). That makes the control plane a trusted third party for every peer
connection: a compromised control plane could swap the key of a known device and receive its
peers' checkpoints and workloads (residual risk in the threat model). The planned mitigation
was owner-signed room membership.

## Decision
Trust is anchored on the devices, in the agent (`services/nc-agent/src/trust.rs`):
- **Pinned on first use, per device ID.** The first key seen for a device ID is stored
  locally (`known_peers`). A device's key never changes legitimately: a reinstalled agent
  creates a new identity and registers as a new device. A different key later offered for the
  same ID is **refused** (the peer is not pinned), raised as a critical notification once, and
  audited.
- **Out-of-band verification.** Each device shows its **safety code** (the first 128 bits of
  its fingerprint, 8 groups of 4 hex digits). The owner compares codes with the other device
  (in person, by phone) and marks the peer verified. A changed key can only be accepted this
  way, by verifying the new code.
- **Strict mode** (`network.require_verified_peers`): only verified peers are pinned, which
  also covers first contact.

## Consequences
- A compromised control plane cannot impersonate a device that a peer already knows.
- Without strict mode it can still introduce a new device (new ID, its own key) into a room,
  and peers trust it on first use. Strict mode closes this at the cost of manual verification
  per peer.
- No second key hierarchy (account keys, signed membership), no key distribution problem.

## Alternatives considered
- **Owner-signed room membership with account keys:** peers would still need the account
  keys from somewhere; without out-of-band verification that is the control plane again.
  Verifying one account key instead of each device key saves effort for owners with many
  devices; it can be added on top later.
