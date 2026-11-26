# ADR-0022: A built-in account server, switched on by an update

- Status: accepted (switch off by default)
- Date: 2026-11-24
- Owners: desktop, control plane

## Context
Today every account lives on a group host, and a new computer needs a join code to find one.
The developer wants the app ready for a future Ncompute server on the internet: people sign
up and sign in with one account, without a join code, and the developer keeps the accounts
(for example in MongoDB, ADR-0021). Turning that on later must not need a reinstall.

## Decision
- The agent has a built-in account server address, compiled in from `NC_ACCOUNT_SERVER`
  (https with a publicly trusted certificate; plain http only to localhost, for tests). It is
  **unset** in current releases: behaviour is unchanged.
- When it is set and the computer has never connected to a group host, signing in or creating
  an account without a join code goes to that server (ordinary web certificate validation, no
  pin). With a join code, the code's host is used as before. A computer that already has a
  group host keeps using it.
- The local status reports the server (`account_server`). When configured, the Account page
  lets a user connect an existing Ncompute account. The agent sends credentials to the
  configured server over HTTPS and stores its session separately from the group connection.
  On Windows the session is encrypted using the current user's DPAPI key. The Account page
  loads the profile through the server's authenticated `/v1/me` route.
- Switching on is a release option: `scripts\release.ps1 -Version x.y.z -AccountServer
  https://accounts.example.com`. Signed updates (ADR-0020) carry it to every installed app.
- The server is the existing control plane run in the cloud: behind a reverse proxy that
  terminates TLS with a public certificate (it serves plain HTTP behind it), PostgreSQL,
  `NC_MONGODB_URI` for the account copy, and the relay (`nc-relay`, `--relay-addr`) so that
  computers on different networks reach each other.

## Consequences
- Verified with a stand-in server on loopback: no-join-code sign-up, sign-out and sign-in
  through it.
- Accounts made on a laptop group host stay there; moving them to the central server is a
  separate step when the server exists.
- Every later release must pass `-AccountServer` again to show the account connection. The
  agent uses a stored account session only for the server that issued it.
