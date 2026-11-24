# ADR-0020: Signed app updates, published online and by the group host

- Status: accepted
- Date: 2026-11-24
- Owners: desktop, security, release

## Context
Every change meant sending a ~100 MB installer and asking each person to install it again.
The developer wants to publish a new version once and have every installed app update
itself. The project has no public download site (its source repository is private), and a
group already has an always-reachable, authenticated service for its devices: the group
host, which the devices reach over pinned HTTPS (ADR-0018).

## Decision
- **Signed releases.** The developer's update key (minisign / Ed25519, made by
  `tauri signer generate`) lives in `%USERPROFILE%\.ncompute\updater`, readable only by the
  developer's Windows account; its password is stored DPAPI-protected for that account and
  decrypted only during `scripts\build-desktop.ps1`. Every installer build is signed
  (`createUpdaterArtifacts`); the public key is built into the app (`plugins.updater.pubkey`).
  The app (Tauri updater plugin) refuses an installer whose signature does not verify.
  The signature's signed comment names the release version (`version:x.y.z`); the app also
  refuses a release announced under any other version, so a host cannot replay an older
  genuine release as a newer one.
- **`scripts\release.ps1 -Version x.y.z -Notes …`** sets the app version, builds and signs,
  writes `release\x.y.z\` (installer, `.sig`, `latest.json`) and publishes it to the group
  host's updates folder (`lan-host.ps1` starts the control plane with `--updates-dir`).
  `latest.json` is written last and atomically; older installers are removed.
- **Delivery through the group host**: the control plane serves `GET /v1/updates/latest.json`
  and `GET /v1/updates/files/{name}` to authenticated devices only. The app's updater cannot
  pin the host's key, so the agent relays on loopback (`GET /v1/update/manifest`, rewriting
  download links to itself, and `/v1/update/files/{name}`, streamed). The relay requires the
  agent token like every local API call; the updater sends it to 127.0.0.1 only. Plain HTTP
  on loopback is allowed for this (`dangerousInsecureTransportProtocol`); online addresses
  must be https (enforced in the app's code).
- **Online, for everyone** (update 2026-11-24): the app also checks the latest GitHub release
  of the public, releases-only repository `sagar2142/ncompute-releases`
  (`…/releases/latest/download/latest.json`; another https address with `NC_UPDATE_URL` at
  build time). The source repository stays private. `release.ps1` checks GitHub before
  building (CLI logged in, repository public and not empty, version new), then creates the
  release `v<version>` with the installer, `.sig` and `latest.json`, and the release page is
  where new users download. The newest signed release from either source wins.
- **Installing**: the app checks 20 s after start and every 4 hours (and on demand), shows
  "Update to x.y.z", downloads with progress, verifies, asks its own agent to stop gracefully
  (jobs checkpoint and continue on other computers, the engine stops), then runs the NSIS
  installer in passive mode, which restarts the app on the new version. Events go to
  `logs\update.log` in the agent data folder.

## Consequences
- A compromised or impostor group host cannot install software on members' computers: it
  can only withhold updates or offer an older signed one (which the version check ignores).
- Whoever holds the developer key and password can ship code to every installation: the key
  must be backed up offline and never committed. Losing it means existing installations can
  only be updated by a manual install of a build with a new key.
- Updates reach every installation through GitHub; inside a group they also arrive from the
  host without internet access to GitHub.
- GitHub (or whoever controls the account) can withhold releases or serve an older signed one,
  but cannot make the app install anything not signed with the developer key.
- An update is the full installer (≈ 100 MB, mostly the engine). Splitting the engine out of
  regular updates is future work.
- The version that introduces the updater must be installed manually once.
