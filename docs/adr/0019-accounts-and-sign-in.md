# ADR-0019: Accounts and sign-in in the desktop app

- Status: accepted; the sign-in and sign-up screens are superseded by ADR-0023 (join with a
  code only). The host-side rules (password rules, limits, logout, member removal) remain.
- Date: 2026-11-23
- Owners: security, desktop, control plane

## Context
ADR-0018 made joining one step: a join code created an account for the device behind the
scenes (`…@devices.ncompute.invalid`, random password kept DPAPI-protected on the device).
The owner never had an email or password, could not sign in from the app again after
signing out, and appeared in the group under a synthetic address. The control plane
already had accounts (Argon2id password hashes, opaque session tokens stored as BLAKE3
hashes, an enumeration-safe login), but no sign-out, no password change and no limit on
password guessing; the app had a developer sign-in form on the Security page.

## Decision
- **The app requires an account.** Signed out, it shows *Sign in* / *Create account*; the
  first run is *Welcome → Prepare this computer → Your account → Get ready*. The group
  host is the one in a join code (pinned key, ADR-0018) or the one this computer used last,
  so a returning owner types only email and password. With a join code, creating an
  account or signing in also joins the code's group and shares the computer with modest
  limits (`POST /v1/account/auth`). The account last used is offered in the form.
- **Passwords**: 10–128 characters; not one repeated character, not a common password, not
  containing the email address. Checked by the control plane (the app shows a strength
  meter only). New accounts cannot use the device-account domain.
- **Guessing limits** on the control plane: 5 wrong passwords per account and 20 per client
  address within 15 minutes lock further attempts (even with the right password) until the
  window passes (`429 RATE_LIMITED`, "try again in N minutes"); 10 new accounts per address
  per hour. Counted in memory: one control plane process serves a group, a restart only
  shortens a lockout.
- **Sessions**: `POST /v1/auth/logout` deletes exactly that session; `POST /v1/me/password`
  needs the current password and deletes every other session of the account. A session the
  control plane no longer accepts (expired after 14 days, signed out elsewhere, password
  changed) is forgotten by the agent, and the app asks to sign in again. Devices keep
  working throughout: they authenticate with their own keys, not with sessions.
- **Signing out pauses sharing** on that computer (jobs continue elsewhere from their
  checkpoints), then ends the session here and on the host. The device stays registered.
- **Existing device accounts** are claimed once (`POST /v1/me/claim`: email, name, password);
  the account id, its devices, rooms and jobs stay the same. The app shows *Finish setting
  up your account* for them. The agent no longer creates device accounts and deletes the
  stored random password once a real account is used.
- A computer belongs to one account: signing in with another account is refused by the
  host ("registered to another account"); its owner removes it first.
- **Group owners remove members and computers** (`DELETE /v1/rooms/{id}/members/{account}`,
  `…/devices/{device}`); a member may leave; the owner cannot be removed. A removed member's
  computers leave the group with them; their running jobs continue elsewhere.
- Only the host's session check answers 401; refusals of a valid session (a wrong current
  password) are 403, so clients sign out only when the session is really over.

## Consequences
- The friend's laptop needs the new app once: it claims its account, then signs in like any
  other member.
- Lockouts can be triggered by someone who knows an email address and can reach the host
  (a denial of sign-in for 15 minutes, not of the device's work). Acceptable for a private
  group on a home network; a public host would add per-address limits in front (proxy).
- Registration still answers "already exists" for a taken email (account enumeration on
  sign-up); login does not reveal it. A public deployment would move to email verification.
- No email verification and no password reset: the host owner can reset an account from
  the database. Both are future work with a public control plane.
