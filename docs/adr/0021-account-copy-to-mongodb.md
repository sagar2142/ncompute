# ADR-0021: A copy of account activity in the developer's MongoDB

- Status: accepted
- Date: 2026-11-24
- Owners: control plane, security

## Context
Accounts live in each group host's PostgreSQL (ADR-0019). The developer wants one place that
lists everyone who registers or signs in, in their MongoDB Atlas cluster, without making that
database or its credentials public.

## Decision
- **Copy, not replace.** The control plane keeps PostgreSQL as the source of truth and copies
  account activity to MongoDB database `ncompute`:
  - `users`: one document per account (`_id` = account id): email (lower case), display
    name, host, `created_at`, `updated_at`, `last_login_at`, `logins`;
  - `events`: `register`, `login`, `logout`, `password_changed`, `claim` with account id,
    email, name when known, time and host.
  At start, existing accounts are copied once (`users` only).
- **Never copied**: passwords, password hashes, session or device tokens, IP addresses.
- **Only the group host connects.** The connection string is stored DPAPI-encrypted for the
  host owner's Windows account (`scripts\set-mongodb.ps1` → `%USERPROFILE%\.ncompute\
  mongodb-uri.dpapi`); `lan-host.ps1` passes it to the control plane in its environment
  (`NC_MONGODB_URI`), never on a command line, never in the repository, the installer or a log
  (logs show only the server name). The desktop app and agents never see it.
- **Never in the way**: a bounded queue and a background writer; sign-in never waits for
  MongoDB; an outage delays the copy (retries with back-off up to 5 minutes; the oldest
  entries are dropped if 10 000 are waiting).
- The sign-up form tells users that their name, email and sign-in times may be shared with the
  developer.

## Consequences
- The MongoDB credentials are as sensitive as the database: anyone with them can read every
  user's email. Use a database user limited to `readWrite` on `ncompute`, an Atlas IP access
  list with only the host's address, and change the password if it was ever shared.
- Group hosts run by other people must not receive these credentials; a central account
  service (a public control plane) is the way to collect accounts from groups the developer
  does not host.
- Users' personal data (email, name) leaves the group host: publishing the app needs a
  privacy notice saying so (the sign-up form states it).
