# ADR-0014: NAT traversal: STUN from the QUIC socket, hole punching, ticketed relay

- Status: accepted
- Date: 2026-11-22
- Owners: networking, security

## Context
Most devices sit behind NATs: home routers, carrier-grade NAT on mobile and some ISPs, and
office firewalls. Host candidates (LAN addresses) only work on the same network. Devices
in different homes need either a direct path opened through both NATs, or a relay.

Constraints from the master spec and earlier ADRs:
- Peer traffic is mutual TLS 1.3 with pinned SPKI fingerprints (ADR-0005/0006). A relay
  must not weaken this, so it must not terminate TLS.
- No unrestricted access: a relay must only forward between devices the control plane
  authorized (same room, not revoked).
- Owners decide: `network.allow_relay` in the sharing policy.

## Decision
- **One socket.** The fabric owns its UDP socket and demultiplexes it. QUIC runs with
  `grease_quic_bit(false)`, so every QUIC packet has bit 0x40 set. Datagrams with both top
  bits zero (STUN, relay control 0x3A, punch 0x3B) go to a side channel (RFC 7983). STUN,
  punching and relay binding all use the QUIC socket itself, so NATs map them exactly like
  the QUIC flow that follows.
- **Server-reflexive candidates.** Agents send a STUN Binding request to the relay (which
  answers STUN) on start and every 5 minutes, and advertise the mapped address alongside
  host candidates.
- **Hole punching.** The dialer (lower device id) sends QUIC Initials to each candidate. The
  other side sends small punch datagrams to the dialer's candidates on every heartbeat
  while they are not connected, so its own NAT admits the Initials. This works for
  endpoint-independent NAT mappings (most home routers), but not for symmetric NAT on both
  sides.
- **Relay fallback** (`nc-relay`, UDP). After 8 s without a direct connection, if the
  control plane offered a ticket and the owner allows relaying, both devices:
  1. `ALLOCATE` with their ticket at the relay's main port, which opens or joins the pair's
     session and returns a session port;
  2. `BIND` from the QUIC socket to that port, so the relay records where each side is;
  3. connect QUIC to the session address. TLS stays end-to-end and pinned.
  The relay forwards datagrams only between the two bound sides of a session and drops all
  others. Each side re-binds every 15 s.
- **Tickets.** The control plane signs one ticket per (device pair, holder), valid for 1 hour,
  and returns it in heartbeat responses for each authorized peer. The MAC is BLAKE3 keyed
  with a key derived from a secret shared only with the relay. The relay keeps no account
  or room state. Revocation stops new tickets, and the peer set (ADR-0006) closes
  connections; an issued ticket stays usable for up to its TTL, but only between the two
  pinned devices.
- **Limits.** Per-session rate cap (default 50 Mbit/s), at most 1,000 sessions, sessions close
  after 60 s idle.

## Consequences
- Relay operators see metadata (which devices talk, when, and how much) but never content.
  A forged ticket fails; a stolen ticket lets its thief receive only ciphertext it cannot
  decrypt, and cannot complete a handshake as either device.
- A relayed link adds the relay's round trips and is capped. Links report `relayed: true`;
  placement sees the lower measured throughput through the normal link estimate.
- A relayed connection is not upgraded to a direct one when a direct path appears later.
  That is acceptable for now.
- Verified so far on one machine: STUN (RFC 5769 test vector, live relay), relay-only
  connections (tests and live agents with `--force-relay`), and side-channel coexistence
  with QUIC. **Hole punching across real NATs is not yet verified.** It needs two networks.
