# ADR-0023: Join with a code only; no sign-in screen

- Status: accepted; supersedes the sign-in and sign-up screens of ADR-0019
- Date: 2026-11-25
- Owners: desktop, agent

## Context
ADR-0019 made every computer's owner create an account with an email and a password and sign
in again later. In practice the group is reached through a join code anyway, and typing an
email and a password on every computer added steps without adding protection: the join code
already decides who may come in, and the computer authenticates with its own key. The product
owner asked to remove the sign-in.

## Decision
- **Joining** takes the join code and the owner's name (and, with an NVIDIA GPU, whether to
  share it). The agent creates this computer's account on the group host (`<name>.<tag>@
  devices.ncompute.invalid`, a random 24-byte password, DPAPI-protected on the computer) and
  joins the group (`POST /v1/onboard/join` with `display_name`).
- **No sign-in screen.** When a session ends (expired, removed on the host), the agent signs
  in again with that account by itself and repeats the request that failed, so the app does
  not notice; at start, a computer that has a group but no session does the same.
- **Disconnect** (instead of Sign out) pauses sharing and ends the session; the computer stays
  disconnected, also after restarts, until a join code is pasted again. Rejoining a host it
  has joined before signs in to the same account (the computer is registered to it), so no
  duplicate member appears.
- The group host accepts accounts in the device-account domain again. Email/password accounts
  still exist on the host (the host's own account, scripts, tests); the app no longer offers
  them. Account copies to MongoDB (ADR-0021) carry the name and the device-account address.
- *Added 2026-12-15:* when the password is not on the computer or no longer right, the agent signs
  in with the computer's key: a device token (challenge signed by the key) gets a session at
  `POST /v1/devices/auth/session`, for accounts in the device-account domain only. A computer
  that joined before this decision had kept no password; after its session expired, the join code
  made a second account, and the host refused to register the same key to it. Found on the first
  two-PC test of 0.6.0-preview.1.
- The account server switch (ADR-0022) can enable an optional Ncompute sign-in from Settings.
  Local groups continue to use join codes and per-device accounts.

## Consequences
- One step fewer for every person and no passwords to forget or reuse.
- A computer's access rests on its join (code) and its own key and stored secret; an owner
  removes a computer or member on the Groups page.
- Verified end to end on a temporary HTTPS host: join in 1.1 s with code and name; a session
  deleted on the host is replaced automatically and the next request succeeds; Disconnect
  survives a restart; rejoining keeps the same account and membership.
