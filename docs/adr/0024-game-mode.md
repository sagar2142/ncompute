# ADR-0024: Game mode and share-only-while-away

- Status: accepted
- Date: 2026-12-02
- Owners: agent, scheduler

## Context
Owners stop sharing when shared work slows down their own use of the computer, most visibly
in games. Availability windows (fixed weekly hours) do not capture "I am playing right now".

## Decision
- The agent samples the owner's activity on demand: on Windows `SHQueryUserNotificationState`
  (full-screen app, Direct3D exclusive full screen, presentation mode) and `GetLastInputInfo`
  (seconds since the last keyboard or mouse input). Other platforms report "unknown", which
  never blocks sharing, so headless Linux workers keep working.
- The sharing policy gains `availability.pause_while_fullscreen` (on by default, including for
  policies saved before it existed) and `availability.idle_minutes` (share only after that many
  minutes away; off by default).
- While either holds, the agent refuses new leases locally and reports `owner_busy` in its
  heartbeat. The scheduler treats it as a hard filter.
- Privacy: the heartbeat carries only the generic "owner is using this computer", never whether
  the cause is a game, a presentation or typing; that detail stays in the agent's local status.
  The control plane maps any reported value to that fixed text, so a device cannot place its own
  words in other members' waiting reasons. Raw activity (idle seconds, full-screen state) never
  leaves the computer.
- The rebalancer gains the `owner_busy` trigger. It skips the benefit model, the per-job cooldown
  and the hourly budget (the owner's use outranks speed), but needs `CONFIRMATIONS` consecutive
  evaluations so a brief switch to a full-screen window moves nothing.

## Consequences
- Running shared work leaves a gaming computer about 30 s after the game goes full screen, from
  its checkpoint. Jobs without checkpoints restart elsewhere only if the source stops them.
- `rebalance_decisions.trigger` accepts `owner_busy` (migration 0014).
- Full-screen browser video also counts as full screen. That is intended: the owner is using
  the computer.
