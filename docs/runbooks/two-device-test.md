# Runbook: two-device test (same Wi-Fi)

Device A: the development laptop. It hosts the group: control plane (HTTPS with its own
key), agent A, and the job images.
Device B: any other Windows 10/11 laptop (a friend's is fine), with or without an NVIDIA
GPU. It gets **only the Ncompute app**.

Both laptops: **plugged in** (work is refused on battery), on the **same home Wi-Fi or
LAN** (not a public hotspot with client isolation).

## What Device B's owner should know

- The app installs into their user folder (no administrator rights) and runs only while it
  is open. It sets up Ncompute's own engine (ADR-0017), a private Linux environment of about
  300 MB that cannot see their drives. If Windows virtualization (WSL 2) is off, the app asks
  once to turn it on (administrator prompt; possibly one restart).
- Windows asks once whether "Ncompute background service" (on the host also "Ncompute group host") may use private networks: allow it.
- Jobs run locked down (no files, no network, limited CPU/memory/GPU), never on battery,
  and back off when the laptop is hot. **Stop everything** in the top bar stops them at once.
- Uninstalling the app (Settings → Apps) removes the engine with all job environments.
  Ticking "Delete the application data" also removes the app's keys and logs.

## 1. Device A: build the installer (once per change)

```powershell
. .\scripts\dev-env.ps1
.\scripts\build-desktop.ps1
```

Output: `target\release\bundle\nsis\Ncompute_<version>_x64-setup.exe` (≈ 100 MB: the app,
the agent and the engine). Send it to Device B (USB drive, network share, or a message).
The job environments are not in it: Device B copies them from Device A after joining.

Or without an installer: a preview ZIP from the releases page (`releasing-updates.md`, "Preview
for your own test computers"). Unzip it on Device B and start `Ncompute\nc-desktop.exe`.

Free disk space for the CUDA environment (3.1 GB): about 5.3 GB on Device A, which keeps a copy
for its peers for a day, and about 16 GB on Device B. Without it the app says what is missing.

## 2. Device A: host the group

Close the Ncompute app on Device A if it is open (it would hold UDP 47620), then:

```powershell
.\scripts\lan-host.ps1 -Fresh        # add -Gpu to share A's GPU too
```

Leave out `-Fresh` to keep the group and its history; it deletes `C:\dev\ncompute-lan`. With a VPN
or virtual network adapter, pass the Wi-Fi address yourself: `-Ip 192.168.x.y`.

Windows asks once for administrator approval (two firewall rules, local network only). The
script prints the **join code**.

## 3. Device B: install and join

1. Run the installer. Windows SmartScreen may warn about an unknown publisher (the test
   build is not code-signed): "More info" → "Run anyway".
2. Open Ncompute. Follow the steps: *Prepare this computer* (turn on WSL if asked; if the
   app says virtualization is off in the firmware, turn on VT-x / SVM in the BIOS first),
   then *Join a group*: paste the join code and enter a name (tick "Also share my graphics
   card" for GPU tests). No email or password (ADR-0023).
3. *Get ready* shows the job environments arriving from Device A (Python ≈ 45 MB, PyTorch
   ≈ 280 MB, the CUDA environment ≈ 2.8 GB only when the GPU is shared).

A laptop that joined with an earlier version (before accounts) shows **Finish setting up
your account** once after the update: email, name and password; its group and settings stay.
Later sessions only need email and password (the host is remembered). Signing out pauses
sharing on that laptop.

Compare the **safety codes** on both laptops (Settings → Security → Peer keys) to verify the peer key
out of band.

## 4. Device A: run the scenarios

`lan-host.ps1` prints the environment to set. `NC_E2E_B_NAME` is Device B's Windows device
name (Settings → System → About), which is how it appears in the group. Then:

```powershell
node tests\e2e\run-all.mjs
```

With `NC_E2E_B_REMOTE=1` the runner runs what works across two machines (01, 05, 06, 10, 11,
14, 15, 17; 16 with `NC_E2E_GPU=1` when both share a GPU) and skips scenarios that need B's
local API. Between two different GPU models, scenario 16 checks that the final loss agrees
to 1e-4 rather than bitwise (CUDA picks different kernels per architecture). Results of the
first run: [`docs/benchmarks/two-laptops.md`](../benchmarks/two-laptops.md).

## 5. Manual checks (two machines only)

| Check | How | Expect |
|---|---|---|
| Real network partition | while a job runs on B, turn B's Wi-Fi off for 40 s | B stops the job ≈ 10 s after the cut; A re-grants it after ≈ 20 s; B rejoins when Wi-Fi returns |
| Owner emergency stop | on B: **Stop everything** while a job runs there | job gone within seconds; it resumes on A |
| Close the app | on B: close the window while a job runs | the agent checkpoints and stops, then the engine; the job continues on A |
| Different CPUs | compare `05`'s migrated result with the reference | bitwise identical expected; a mismatch means CPU kernels differ (record it) |
| Link measurements | Device A: Computers / Performance | Wi-Fi RTT and throughput between the laptops, `relayed: false` |

## 6. Finish

- Device B: uninstall Ncompute from Settings → Apps. WSL stays installed (harmless; it can be
  turned off in "Turn Windows features on or off").
- Device A: `.\scripts\lan-host.ps1 -Down`. Firewall rules "Ncompute control plane (LAN
  test)" and "Ncompute agent A (LAN test)" stay inactive without the programs; remove them in
  Windows Defender Firewall if you like.
- Record the results in `docs/benchmarks/` (hardware of both laptops, Wi-Fi, numbers).

## Security notes

Everything between the laptops is encrypted: the control plane connection is HTTPS pinned
by the join code (ADR-0018), peer traffic is mutual TLS 1.3 with pinned keys, job images are
checked against the app's pinned list (ADR-0017). Send the join code privately: it lets a
computer join the group for 7 days (10 uses).

## Not covered here (needs two networks)

Hole punching across NATs, relay fallback and relay → direct upgrade over the Internet, and
WAN numbers need Device B on another network (for example a phone hotspot) and a control
plane + relay reachable from both (see `relay.md`).
