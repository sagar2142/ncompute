# ADR-0025: LAN discovery of group hosts

- Status: accepted
- Date: 2026-12-02
- Owners: agent, desktop

## Context
People joining a group on the same network do not know whether a host is running or whom to
ask. Separately, a home router can give the host computer a new address, and every join code
then names an address that no longer answers.

## Decision
- A computer that hosts a group announces `_ncompute._tcp.local.` over mDNS (crate `mdns-sd`)
  with TXT `v=1`, `name` (the computer's name, at most 40 printable characters) and `pin` (hex of
  the first 16 bytes of the control plane's key fingerprint, already part of every join code).
  The invite part of a join code is never announced. Owners can turn announcing off under
  *My group → Groups & invites*.
- The join screen lists announced hosts as information only: "X hosts a group here. Ask its
  owner for the join code."
- When a join code's address does not answer, the agent looks for an announcement with the
  code's own pin at another address and uses it. The TLS pin from the code still decides whom
  the agent talks to, so a false announcement cannot redirect a join.

## Security
- Announcements are untrusted input. Only RFC 1918 addresses are accepted (no loopback, public
  or link-local targets), names are stripped of control and bidirectional-override characters
  and shortened, pins must be 32 lowercase hex characters, and results are capped at 32.
- Discovery never adds a pin, never sends a join code or credential to a discovered address, and
  never connects to one whose pin differs from the code.
- What an observer on the network learns: that this computer runs an Ncompute group host, its
  name, and the public pin. Owners on shared networks (offices, cafés) can turn it off.

## Consequences
- Windows may ask once to allow `nc-agent` on private networks (UDP 5353), as for QUIC.
- Existing members whose host moved still need a fresh code or a reconnect; automatic
  re-pointing of already-joined agents is future work. *Update 2026-12-03:* done in ADR-0027
  (members follow a moved or newer host with the same pin; announcements carry `gen`).
