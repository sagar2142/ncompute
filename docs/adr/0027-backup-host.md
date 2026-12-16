# ADR-0027: Backup host

- Status: accepted
- Date: 2026-12-03
- Owners: agent, control plane, security

## Context
A desktop-hosted group (ADR-0017, ADR-0018) depends on one computer. When it is switched off,
travels or breaks, every member loses the group: no new jobs, no leases, no invites. The
encrypted group backup (v0.2.0) lets an owner move a group by hand, but only to a new
installation and only with a fresh join code for every member. LAN discovery (ADR-0025) left
"automatic re-pointing of already-joined agents" as future work.

## Decision
- **Choice.** On the hosting computer, the host's own account names one member computer as the
  backup host (`PUT /v1/host/backup`). Only a control plane started by a desktop host offers it:
  the agent passes `NC_HOST_OWNER` (its owner account) with `--tls-dir`. Without it (shared
  deployments) the endpoints answer 404, so no room owner can obtain the server key or other
  rooms' membership. The backup must be a non-revoked computer in a group the host's account
  owns, and its user becomes an admin of those groups, so someone can invite computers after a
  takeover. Only computers whose app can host (`TelemetrySummary.can_host`) are offered.
- **Copy.** Heartbeat responses carry `host_backup: true` for that device. It then fetches
  `GET /v1/devices/{id}/host-backup` every 5 minutes over the pinned TLS connection (device
  token): the membership tables of the group backup, the control plane's TLS key and
  certificate, and the hosting generation. The agent accepts a copy only if its certificate
  matches the pin it already trusts, and stores it sealed with DPAPI for the Windows user
  (file mode 0600 elsewhere). It deletes the copy when the host says it is no longer chosen.
- **Generation.** Migration 0015 adds `host_state.generation` (0 for every existing group).
  `GET /v1/host/status` (no sign-in) returns it. Announcements carry it as TXT `gen`, but only as
  a hint for ordering; the value that counts is read from the server over the pinned connection.
- **Takeover** (manual, on the backup computer: *My group → Groups & invites → Backup host*).
  If the old host still answers, a fresh copy is fetched first. The agent keeps any earlier
  hosting data aside, installs the copy with generation + 1 (`--restore-group
  --host-generation`), starts hosting with the same key and signs in with its own account,
  which becomes the new host's owner account.
- **Follow.** A member that has had no heartbeat for 20 s while pinned to a private IPv4 host
  browses for announcements with its pin (every 10 s for the first five minutes, then at most
  every 45 s), asks up to four of them for their
  generation over the pinned connection, and moves to the newest one that is not older than the
  generation it last knew. Sessions are not copied, so after a generation change the member
  signs in again with its own device account; device tokens are re-issued by the usual
  challenge. This also covers a host whose DHCP address changed (same generation).
- **Stand down.** A running host browses for its own key every 45 s, and once before starting.
  If a newer generation answers with that key elsewhere, it stops, keeps its data aside
  (`host.replaced-<time>`, never deleted), joins the new host with its own account and tells its
  owner.

## Security
- The backup computer holds the control plane's private key, so it can act as the group's host.
  Only the host's owner gives it that power, explicitly, and the app says so. Its user becomes an
  admin to match.
- Announcements are untrusted: a computer on the network without the key cannot pass the TLS
  pin check, so it can neither attract members nor make the host stand down. Flooding
  announcements costs at most four 4-second checks per look.
- The copy includes the accounts table, so the backup computer holds every account's Argon2id
  password hash, as the owner's backup file does. Device accounts (ADR-0023) have random
  192-bit passwords; people who set their own password should not reuse it elsewhere.
- The copy never leaves the pinned connection and is sealed at rest. The rest of the group
  backup's rules apply (8 MiB limit, fixed tables, parameterized import into an empty database).
- Takeover is manual. An automatic takeover would let a backup computer that merely lost its own
  network start a second host with the same key.

## Consequences
- Jobs, leases, job history, datasets and automations stay with the old host: running work on
  it is lost to the group and must be submitted again on the new host. Checkpoints on members'
  computers are kept but not linked to new jobs.
- Members follow only on the local network (mDNS). A member on another network, or with
  announcements blocked, needs a fresh join code from the new host.
- A member that never saw a generation change (it joined after a takeover) knows generation 0.
  If both hosts run at once on one network the old host stands down within about a minute, so
  this window is short.
- Choosing another backup host removes the copy from the earlier one at its next heartbeat,
  but its user stays an admin; the owner removes that member if needed.
- Moving hosting back to the original computer is the same operation in reverse: the new host
  names it as backup, and it takes over.
