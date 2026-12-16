# Runbook: releasing an app update

You publish a version once; every installed Ncompute app, anywhere, updates itself (ADR-0020).
New users download the installer from the release page.

- Public download and update site: GitHub Releases of **`sagar2142/ncompute-releases`**, a public
  repository that holds only installers (the source code stays private in `sagar2142/ncompute`).
- Download page for new users: <https://github.com/sagar2142/ncompute-releases/releases/latest>
- Apps check it 20 s after start, every 4 hours, and on **Settings → About & updates → Check now**.
  Apps in a group also get the release from the group host on the home network.

## One-time setup

1. **Create the releases repository**: on <https://github.com/new>, owner `sagar2142`, name
   `ncompute-releases`, **Public**, tick **Add a README file**, then **Create repository**.
2. **Install the GitHub CLI** (PowerShell): `winget install --id GitHub.cli`, then open a new
   PowerShell window.
3. **Log in once**: `gh auth login` → GitHub.com → HTTPS → Login with a web browser.

## Release a new version

```powershell
cd C:\Users\sagar\ncompute
Set-ExecutionPolicy -Scope Process Bypass -Force
. .\scripts\dev-env.ps1
.\scripts\release.ps1 -Version 0.1.5 -Notes "What changed, in one or two sentences"
```

- Each version must be higher than the last (`0.1.5`, `0.1.6` …; bigger changes `0.2.0`).
- The script checks GitHub first (stops at once if something is missing), then builds and signs
  (about 10 minutes), uploads the release to GitHub, and also puts it on your group host.
- When it prints **"Released 0.1.5 online"**, it is live: installed apps update within 4 hours.
- `-NoGitHub` releases to your group host only; `-NoPublish` only builds.

For an optional NVIDIA runtime release, run `scripts/build-ai-runtime.ps1 -ReleaseParts`
before packaging the installer so its image lock contains the matching checksum. Then pass all
the numbered parts to `release.ps1`, which uploads them with the installer:

```powershell
.\scripts\release.ps1 -Version 0.6.0 -Notes "..." -ExtraFiles (Get-ChildItem release\ai-runtime\*.tar.0*).FullName
```

Users download the parts to one folder and select the first part under
**This PC → Engine → Import PyTorch archive**.

## Preview for your own test computers

A preview is a ZIP on the same releases page, marked **pre-release**: no installer, and installed
apps are not updated to it (they only take the latest release).

```powershell
.\scripts\preview.ps1 -Version 0.7.0-preview.1 -NoPublish                    # build the ZIP, try it
.\scripts\preview.ps1 -Version 0.7.0-preview.1 -Built -Notes "What to try"   # publish that ZIP
```

Try it before publishing: unzip it to a new folder, then
`NC_DESKTOP_TEST_INSTALL_DIR=<folder>\Ncompute`, `NC_DESKTOP_TEST_ADVANCED=1` and
`node tests\e2e\desktop-first-job.mjs`. On the test computer: quit an installed Ncompute first (both
use the same data folder), unzip, start `Ncompute\nc-desktop.exe`. A preview does not need the
update key; it is not signed, so its notes carry the ZIP's SHA-256. `0.7.0` is newer than every
`0.7.0-preview.N`: computers running a preview are offered that release.

First one: `0.6.0-preview.1` (2026-12-15), made because Windows Defender on the GPU laptop removes
a file the installer build needs.

## Release page protections

`sagar2142/ncompute-releases` is set so that a published release cannot be tampered with, by
mistake or by someone with a stolen GitHub token:

- **Immutable releases.** Once published, a release's files cannot be added, replaced or
  deleted, and its tag cannot move. Its title and notes can still be edited. So every file goes
  up with the release (`-ExtraFiles` above), never afterwards. To fix a bad release, publish a
  new version.
- **Ruleset "Protect release tags".** `v*` tags cannot be deleted or moved.
- **Ruleset "Protect main".** The `main` branch cannot be deleted or force-pushed.
- **Actions, wiki and projects are off.** The repository holds only `README.md` and `LICENSE`.
  Anything added there also appears in every release's automatic "Source code" downloads.

Change these under the repository's **Settings → Rules** and **Settings → General**.

What users see: an **Update to 0.1.5** button in the top bar. One click: the app downloads the
update, checks your signature, moves running jobs to other computers, installs and reopens
(about a minute). Problems are written to `logs\update.log` in the app's data folder
(`%LOCALAPPDATA%\Ncompute\Ncompute\data\agent\logs`).

## Your signing key (keep it safe)

`%USERPROFILE%\.ncompute\updater\`:

| File | What it is |
|---|---|
| `ncompute-updater.key` | private key: only releases signed with it are accepted |
| `ncompute-updater.key.password.dpapi` | its password, encrypted for your Windows account |
| `ncompute-updater.key.pub` | public key, built into the app |

- **Back it up** (USB drive or password manager), together with the password. The `.dpapi`
  file only opens on this Windows account, so a backup needs the password itself. To copy it to
  the clipboard (not the screen), in PowerShell:
  `[Runtime.InteropServices.Marshal]::PtrToStringBSTR([Runtime.InteropServices.Marshal]::SecureStringToBSTR((Get-Content "$env:USERPROFILE\.ncompute\updater\ncompute-updater.key.password.dpapi" | ConvertTo-SecureString))) | Set-Clipboard`
  Paste it into your password manager, then clear the clipboard: `Set-Clipboard -Value $null`.
- **Never commit it or send it to anyone.** Whoever has key and password can push software
  to every computer running Ncompute. A GitHub account takeover alone cannot: apps refuse
  releases not signed with this key.
- If it is lost: installed apps can no longer be updated; everyone installs a build with a
  new key by hand once.
- Key history: the first key (`759CD7E6CA90C90A`) signed 0.1.7 to 0.3.0 and was lost when this
  PC was set up again. The current key (`6427FEBC14FA80B4`, made 2026-12-04) signs 0.4.0 and later.

## Accounts in your MongoDB

The group host copies who registers and signs in to your MongoDB (database `ncompute`,
collections `users` and `events`; never passwords). To set or change the connection string
(for example after changing its password in Atlas):

```powershell
.\scripts\set-mongodb.ps1        # paste it when asked; it is stored encrypted for your Windows user
.\scripts\lan-host.ps1           # restart the group host to use it
```

`.\scripts\set-mongodb.ps1 -Remove` stops the copy. In Atlas, allow your laptop's address under
**Network Access**, and give the database user only `readWrite` on `ncompute`.

## If a release went wrong

Publish a fixed, higher version (`0.1.6`). Do not delete a release that apps may already have
installed; on GitHub you can mark a bad release as a pre-release so apps skip it (they only
take the **latest** release).

## Later: turn on your Ncompute account server

When you have a server on the internet (a cloud machine with a domain name and an https
certificate, running the Ncompute control plane), release with:

```powershell
.\scripts\release.ps1 -Version 0.3.0 -AccountServer https://accounts.your-domain.com -Notes "Sign in with your Ncompute account"
```

After that update, users can connect an existing Ncompute account from **Settings → Account**
after group setup. This uses the hosted server's account database and a separate session from
the user's group. Pass `-AccountServer` in later releases to keep the option enabled.

Deploy the account service and provision accounts before enabling the option for users. When
adding a paid hosted operation, have the server validate the account session and look up the
subscription before granting access. The desktop account card only displays account status.
