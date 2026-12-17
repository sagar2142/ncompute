# ADR-0017: The desktop app brings its own container engine

- Status: accepted (supersedes the "requires Docker Desktop" consequence of ADR-0004)
- Date: 2026-11-23
- Owners: runtime, security, desktop

## Context
ADR-0004 runs remote work in OCI containers behind a VM boundary, which on Windows meant
Docker Desktop. For a person who only wants to share a laptop that is a second, large
program to install, a licence question for companies (Docker Desktop is paid above a size
threshold), a shared engine where Ncompute's containers sit next to the owner's own, and an
upgrade path we do not control. Job images also had to be built or pulled on every device.

We want: install one app, paste one code, done; with isolation at least as strong as
before, and nothing on the computer the owner did not agree to.

## Decision
**The Ncompute engine** (`deploy/engine`, `crates/nc-engine`):
- A minimal Debian root filesystem with the open-source Docker Engine (Moby 29, containerd,
  runc; static binaries pinned by checksum) and NVIDIA's CDI tools. Built with
  `scripts/build-engine.ps1` (≈ 92 MB compressed) and shipped inside the installer.
- The agent imports it as a **per-user WSL 2 distro** `ncompute-engine` (no administrator
  rights; its disk lives in the agent's data folder) and runs it only while the agent runs:
  `wsl.exe -e /opt/ncompute/engine-run` with its start parameters on stdin; closing stdin
  stops it. A new bundled version replaces the distro.
- **Locked down compared with a normal distro** (`wsl.conf`): Windows drives are not
  mounted and Windows interop is off. The agent's job folder is the only host folder the
  engine sees (drvfs at `/nc-work`); the executor maps workspace paths into it.
- **Engine API over mutual TLS on 127.0.0.1**, with a CA, server and client certificate
  generated for every start. The CA key is dropped after signing, the server key lives on a
  tmpfs in the VM, and the client key is the agent's. Other local users, browsers (DNS
  rebinding against an unauthenticated engine port) and other WSL distros cannot drive it.
- Daemon defaults: seccomp, `no-new-privileges`, no inter-container traffic on the default
  bridge, its own address pools, logs capped. The per-job hardening of ADR-0004 is
  unchanged.
- **GPU via CDI**: at start the engine describes the WSL GPU as `nvidia.com/gpu=all`; a
  granted job gets that device and `CUDA_VISIBLE_DEVICES=<uuid>`.
- **Job images from peers.** The installer ships `images.lock.json` (each standard image's
  reference and image id). A device that lacks one asks its connected peers over the pinned
  peer fabric (`ImageCatalogQuery`), a holder exports it once into its content-addressed
  store, and the asker fetches the archive from all holders (multi-source, BLAKE3-verified
  chunks). Before loading, the archive's index must name exactly the pinned id and no other
  image name; after loading, the image id is checked again. No registry, account or Internet
  access is needed.
  *Update 2026-12-15:* a holder streams the export into its store instead of writing a temporary
  file first, and only when the archive plus 2 GB fit on its disk. If not, its answer carries the
  reason (`ImageOffer.problem`), which the asker shows. The asker fetches only with five times the
  archive's size free (the archive, the checked copy, the engine's packed and unpacked layers:
  about 16 GB for the CUDA image). Tested between two engines on one computer: Python, Node.js
  and the proxy image ready 54 s after the new computer started; the CUDA image was refused with
  "5.3 GB needed, 3.0 GB free" (e2e `29-images-from-a-peer`, the refusal by hand).
- **Job images from the release page** (2026-12-16). Peers are no source in a group whose computers
  all run the installed app: the installer carries Python only, so the Node.js and PyTorch images,
  and with them the AI chat, had no way in. The lock file now also names the address, size and
  SHA-256 of each archive on the release page. The owner starts the download in the app; nothing is
  fetched from the Internet without that click. It resumes after a broken connection, its checksum
  must match before the archive is loaded, and the checks above follow. The same file can be
  imported by hand. Tested with e2e `30-images-from-the-release-page`.
- **Old builds go** (2026-12-16). A new app version pins new builds. Those it replaces are removed
  from the engine before new ones are fetched, so there is room for them: every image with our label
  that the lock file does not name, unless a container uses it. Images that the owner allowed by name
  stay, and Docker Desktop's are never touched.
- **Never from a registry** (2026-12-16). An image under `ncompute/` that the engine lacks used to be
  pulled from Docker Hub, where that name is not ours: whoever registers it would decide what runs.
  The agent now refuses, and the scheduler offers a job only to computers that have its
  environment ("job environment … is not ready"). Other images an owner allows are still pulled.
- Development and CI keep `--engine docker` (the local Docker engine).

## Consequences
- A sharing device needs only the Ncompute app (and WSL 2, which the app turns on behind one
  administrator prompt where it is missing; that may need one restart).
- Tested on Device A: install + start in ≈ 5 s, the Python image loads in ≈ 3 s, the CUDA
  image (2.8 GB archive) in ≈ 90 s, a hardened job cannot see `C:`, has no network and runs
  as uid 65534, and PyTorch reaches the RTX 3050 through CDI.
- Uninstalling the app unregisters the distro, which removes every job image and container.
- Upgrading the engine re-imports it and re-fetches images (a data disk that survives
  upgrades is future work). *Update 2026-12-03:* an upgrade now unpacks the new root
  filesystem over the installed distro (`tar` as root, no shell), leaving the data root
  `/var/lib/ncompute` and run-time mount points alone, then checks the new version answers.
  Images and the build cache survive. Any failure falls back to the clean re-import above.
  A separate data disk would need `wsl --mount`, which requires administrator rights.
- A container escape lands in the WSL VM as root, which could mount Windows drives by hand
  (drvfs runs with the user's rights). Not mounting them is defence in depth, not a
  boundary; the boundary is the container hardening plus the VM. gVisor for CPU jobs is a
  candidate for a stronger boundary.

## Alternatives considered
- **Keep Docker Desktop:** two installs, licence limits for companies, shared engine.
- **Podman machine / Rancher Desktop:** still separate products to install and manage.
- **Windows-native sandbox (AppContainer, Job Objects):** weaker, no GPU path; rejected in
  ADR-0004 already.
- **Writing a container runtime:** large and security-critical; Moby/containerd/runc are
  proven and maintained.
- **A registry for job images:** needs hosting, credentials and Internet access on every
  device; peers already have the images and a verified transfer path.
