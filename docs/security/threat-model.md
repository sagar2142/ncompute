# Security Threat Model

Method: STRIDE per trust boundary. Review whenever a boundary changes.

## Assets

1. Host integrity of contributing devices (files, credentials, other processes, hardware).
2. Workload confidentiality and integrity (code, data, checkpoints, results).
3. Device identities (private keys) and user sessions.
4. Correctness of execution ownership (no conflicting commits).
5. Hardware health of contributing devices.
6. Audit trail integrity.

## Trust boundaries

```
[Remote submitter] ─► (B1) control plane ─► (B2) agent ─► (B3) sandbox (untrusted code)
[Peer agent] ◄──(B4) QUIC──► agent
[Desktop UI] ─► (B5) loopback API ─► agent
[Local malware / other local users] ─► (B5, B6 key files)
agent ─► (B7) engine API (127.0.0.1, mTLS) ─► Ncompute engine (WSL2 VM) ─► B3
[New device] ─► (B8) join code + pinned HTTPS ─► control plane
[Peer agent] ─► (B4) job image archive ─► agent ─► engine
```

## Adversaries

- **A1 — Malicious workload author.** Submits code meant to escape the sandbox, read host
  files, mine crypto beyond quota, attack the LAN, or overheat the hardware.
- **A2 — Malicious or compromised peer device.** Sends forged chunks, replays messages,
  impersonates another device, or keeps executing after losing its lease.
- **A3 — Network attacker.** Eavesdrops, tampers, or replays on the path; can run NAT/relay MITM.
- **A4 — Unprivileged local process** on a contributing machine, trying to drive the agent
  API or steal the device key.
- **A5 — Compromised control plane.** Out of scope for full protection in this release. See
  residual risk.

## Threats and mitigations

| # | Threat | Boundary | Mitigation | Status |
|---|---|---|---|---|
| T1 | Sandbox escape to host | B3 | OCI container inside the WSL2 VM (Windows) or a Linux namespace jail: `--cap-drop=ALL`, `no-new-privileges`, read-only rootfs, non-root UID, seccomp default profile, PID/CPU/memory limits, no Docker socket, no host mounts except the job workspace. Image allow-list. Linux: gVisor (`runsc`) or Kata runtime configurable for a VM-strength boundary | implemented + verified from inside the container (uid 65534, CapEff 0, NoNewPrivs 1, read-only root); gVisor/Kata runtimes not yet wired |
| T2 | Host file exposure | B3 | Inputs are copied into per-job directories. The agent uses rooted directory handles for checkpoint, object and output files. Portable path validation rejects aliases and conflicting names. | implemented |
| T3 | Network abuse from workload | B3 | `--network none` by default (verified). With the owner's `allow_network`, the job gets its own **internal** Docker network whose only way out is the agent's egress proxy (`ncompute/egress-proxy`, ADR-0015): HTTP(S) on ports 80/443 to public addresses only (private, loopback, link-local/metadata, CGNAT, multicast, ULA refused after resolution, connection to the checked address), optionally only the owner's allow-listed host names; raw TCP/UDP and DNS to the outside are impossible; jobs cannot reach each other | implemented, verified on Docker Desktop |
| T4 | Resource exhaustion / overheating | B3 | cgroup limits; health engine admission control; emergency stop | implemented |
| T5 | Device impersonation | B4 | mutual TLS 1.3. Peer SPKI fingerprint pinned to the value from the control plane for that DeviceId; only devices sharing a room are pinned; un-pinning closes live connections | implemented (Phase 2), tested: wrong fingerprint, unpinned client, revocation |
| T6 | Tampered chunks or checkpoints | B4 | BLAKE3 verification on receipt and before restore; manifest hash registered with the control plane under epoch | implemented with CAS |
| T7 | Replay or stale commits | B1/B4 | execution epochs (fencing); nonces in device auth challenge | implemented with leases |
| T8 | Local API hijack | B5 | loopback only, random 256-bit token in a user-only file, `Host` header check (prevents DNS rebinding from browsers), no CORS except the Tauri origin | implemented |
| T9 | Device key theft | B6 | Windows: DPAPI-protected for the current user with application entropy (`device.key.dpapi`); a copy of the file is useless under another account or machine; plaintext keys of older builds are migrated, overwritten and removed. Linux: 0600 permissions. On Windows with a ready TPM, the agent's device key lives in the TPM (non-exportable): malware running as the user can ask it to sign while it runs, but cannot copy the key off the computer. A group host's key stays on DPAPI so a backup host can take it over | implemented (TPM on Windows when present, else DPAPI) |
| T10 | Password or session theft | B1 | Argon2id, session tokens stored hashed (server), DPAPI-sealed on Windows devices (agent database), short-lived device tokens, TLS. A computer's key opens a session only for the account a join code made for that computer, never for an account with a person's email (ADR-0023) | implemented |
| T11 | Audit tampering | control plane | hash-chained audit log; DB role without UPDATE/DELETE on `audit_log` | implemented |
| T12 | Owner cannot stop usage | B2 | emergency stop works locally without the control plane; revocation stops containers (measured 0.4 s); orphaned containers stop at the lease deadline even if the agent died (ADR-0011) | implemented |
| T13 | Relay MITM | B4 | relay forwards ciphertext only; QUIC end-to-end with pinned certs | implemented, tested (relay-only connection keeps pinned mTLS) |
| T13a | Relay abuse with a forged or stolen ticket | B4 | tickets MAC'd with a secret shared only by control plane and relay; per pair and holder, 1 h TTL; the relay forwards only between the two bound sides; a thief gets ciphertext it cannot decrypt and cannot complete a handshake | implemented, tested |
| T13b | Relay as an open proxy or amplifier | B4 | no forwarding without a valid ticket; per-session rate cap; session limit; idle timeout. A STUN answer (32–44 B) is up to 2.2× its 20 B request; the main port answers each source IP at most 20/s (burst 40) and all sources at most 2000/s, so a spoofed-source reflection is bounded to a trickle per victim and in total | implemented |
| T5b | Compromised control plane offers a malicious key for a peer | B1/B4 | devices pin each peer's key on first use per device ID and refuse a later different key (critical alert, audit); owners compare safety codes out of band and mark peers verified; strict mode (`require_verified_peers`) pins only verified peers, which also covers first contact (ADR-0016) | implemented |
| T14 | Malicious checkpoint used to exploit the restoring host | B3 | restore runs inside the sandbox; deserialization (`torch.load`) happens only inside the container, with `weights_only=True` where supported | implemented in SDK |
| T15 | Another local user, a browser page (DNS rebinding) or another WSL distro drives the container engine and gains root in its VM | B7 | the Ncompute engine's API listens on 127.0.0.1 only and requires a client certificate from a CA generated for that start; the CA key is dropped after signing; the server key lives on a tmpfs in the VM; nothing else is exposed (ADR-0017) | implemented, tested: a client without certificate gets `certificate required` |
| T16 | A workload or engine escape reads the owner's files through WSL's drive mounts or starts Windows programs through interop | B3/B7 | the engine distro mounts no Windows drives and has interop off; only the agent's job folder is mounted (drvfs). Defence in depth: root in the VM could still mount a drive by hand | implemented, tested: `/mnt/c` absent inside jobs |
| T17 | A peer serves a tampered or different job image, one that retags other images on load, or so much data that the disk fills | B4 | the installer pins each standard image's id (`images.lock.json`); the archive must declare exactly that id and no other name before it is loaded; the loaded image's id is checked again and the image removed on mismatch; chunks are BLAKE3-verified in transit; at most twice the pinned size is accepted, and from any peer no more bytes than its manifest declares, counted as they arrive; a failing image is retried only after 2 min | implemented, unit-tested (wrong id, extra tag, missing index, impossible sizes, a manifest that lies) |
| T18 | Someone on the network poses as a room's host and collects passwords and session tokens | B8 | the control plane serves HTTPS with its own key; the join code carries a 128-bit prefix of that key's fingerprint and the agent accepts no other key and never falls back to an unpinned client; TLS 1.3 only (ADR-0018). `--allow-http-lan` is for development only | implemented |
| T19 | A leaked join code lets a stranger join the room | B8 | codes expire after 7 days and 10 uses; send privately; owners remove devices and members; joining devices only add capacity, they cannot read other members' jobs beyond what the room grants | mitigated |
| T20 | Someone on the network guesses passwords against the group host (one account, or many accounts from one address) | B8 | 10–128-character passwords, common and email-based ones refused; 5 wrong passwords per account and 20 per address in 15 minutes lock further attempts, checked before the password; Argon2id with a dummy hash for unknown emails (same answer and timing) (ADR-0019) | implemented, tested (`accounts_sign_out_password_claim_and_limits`, `limits` unit tests) |
| T21 | A stolen or forgotten session keeps working | B1/B8 | session tokens DPAPI-protected on the device; sign-out deletes the session on the host; a password change ends every other session; sessions expire after 14 days and the app then asks to sign in again | implemented, tested |
| T22 | Lockout abuse: someone who knows an owner's email locks them out of signing in | B8 | lockout lasts at most 15 minutes and never stops the device's work (devices use their own keys); private groups only (residual for a public host) | accepted |
| T23 | A malicious or impostor group host, or anyone on the network, pushes a fake app update | B8 | every installer is signed with the developer's Ed25519 key; the public key is built into the app and the updater refuses an unsigned or altered installer, and a release announced under another version than the one inside its signature (replay of an older genuine release); the host serves updates only to authenticated devices over pinned HTTPS; online addresses must be https (ADR-0020) | implemented, tested (tampered release refused) |
| T25 | A computer removed from a group (or a removed member's computers) keeps running the group's jobs, receiving their data and reporting results | B5 | every lease check (renew, complete, checkpoint, publish) also requires the device to be in the job's room; leaving a room ends the device's leases there, and the jobs are re-placed from their checkpoints | fixed 2026-11-24, tested |
| T26 | A password or token reaches a log through debug output | B1/B8 | every API type carrying one prints it as `<hidden>`; logs scanned: no secrets | implemented, tested |
| T27 | The MongoDB connection string (account copy) leaks and exposes every user's email and name | B8 | only the group host uses it; stored DPAPI-encrypted for the host owner's account, passed in the control plane's environment, never on a command line, in the repository, the installer or a log; documents carry no passwords, hashes, tokens or IP addresses; recommended: a database user limited to `ncompute`, an Atlas IP access list, rotating a password that was ever shared (ADR-0021) | implemented; credential custody residual |
| T28 | An unassigned device reads job inputs or receives commands for a group it has left | B2 | Input access requires group membership and a live lease or active migration to that device. Object sources are scoped to the same group. Command delivery checks current membership. | implemented |
| T29 | Workload output or unauthenticated requests exhaust the agent or host | B2/B3/B8 | Bound streamed log lines, rotate Docker logs, limit concurrent password work and device challenges, and remove expired credentials. | implemented |
| T30 | The backup host's copy (group membership and the host's TLS key) is stolen, or a computer on the network poses as a newer host to attract members or make the host stand down | B8 | only the host's owner names the backup host, and only on a desktop host (`NC_HOST_OWNER`); the copy travels only over the pinned connection to that device and is DPAPI-sealed at rest; announcements are hints only: members and hosts read the generation from a server that passed the pin check, and check at most four per look; takeover is manual (ADR-0027) | implemented, integration-tested (only the chosen device gets the copy; shared deployments offer none). Residual: the backup computer's user can act as the group's host and holds accounts' Argon2id password hashes |
| T31 | A device reaches a service job it was not given access to, or reaches anything else on the computer that runs it | B4/B3 | only the declared port of a running service job, inside that job's sandbox, through a relay run in the sandbox (no published ports, workload network unchanged); the serving agent asks the group host for every new stream (device not revoked, account allowed by `share: me` or `group`, viewers excluded); answers reused 30 s (allowed) or 5 s (denied); open connections checked again every 31 s and cut when access ended (ADR-0030); the app of the computer that runs the service asks too; at most 48 connections from one device | implemented, tested (`services_admit_only_allowed_devices_and_stop_keeping_their_files`, `one_computer_cannot_take_every_connection`, e2e 24) |
| T32 | Another process or user on a member's computer uses that member's open service forward | B5 | forwards listen on 127.0.0.1 only and close when the member closes them or the service ends, cutting connections still open; a notebook needs its own token, fresh per start and shown only to its starter (and, if shared with the group, to members who may open it); the model API has no key, but refuses requests from websites (`Host` and `Origin`, against DNS rebinding and cross-site requests) | implemented, tested (`test_websites_cannot_use_the_model`); residual for other programs (see below) |
| T33 | A workload plants files that the relay would import, to run code as the agent or outside its limits | B3 | the relay runs `python3 -I` (no `PYTHONPATH`, no script or working directory on the path, no user site) from `/`, as the sandbox user under the job's limits; it is inside the same sandbox, so it holds nothing the workload does not | implemented, tested (`relays_connections_to_a_port_the_workload_serves`) |
| T34 | An invite link joins a group without the user's consent, or passes arguments to the app | B5 | only `ncompute://join/<code>` is read, and only a code of letters, digits and single dashes up to 256 characters; the app shows the join form with the code filled in and joining takes a click; the agent checks the code's checksum and the host's pinned key when it is used | implemented, unit-tested |
| T35 | A shared model's download is tampered with, writes outside its folder, or leaks the member's Hugging Face token | B3/B8 | the download runs as a job in a sandbox through the egress proxy; it is pinned to one commit, and each file is checked against its size and the SHA-256 in the hub's listing; file names must be relative, without hidden or `..` parts; the model's own program files are left out and never run (`trust_remote_code` stays off), and the library that reads its settings is kept current (`MODEL_PACKAGES`); serving and training have no network; a token, if set, is not sent on to hosts the hub redirects to | implemented, unit-tested |
| T36 | A workload stores unbounded metrics on the group host | B2/B3 | at most 32 values per call, 1,000 points per renewal and 5,000 pending on the agent; the host keeps at most 64 names and 10,000 steps per name for a job, only from the current lease (ADR-0032) | implemented; fencing and dropped names tested (`sweeps_record_metrics_and_stop_trials_that_fall_behind`) |
| T37 | The desktop window asks the system to open an arbitrary link, file or program | B5 | `open_local_url` accepts only `http://127.0.0.1:<port>/…` without user name or password, up to 2,048 characters | implemented, unit-tested |
| T38 | A job reads the result of another group's job, or learns that it exists, by running after it | B1 | `after` must name jobs of the job's own group, checked before the job is stored, with the same answer for a job that does not exist; results go only to the device that holds the lease (ADR-0031) | implemented, tested (unknown job refused) |
| T24 | The developer's update signing key leaks | release | key readable only by the developer's Windows account, password DPAPI-protected and decrypted only during builds, never committed; back it up offline. A leak lets the holder ship code to every installation: rotate by shipping a build with a new key | residual (key custody) |
| T39 | A chat with a shared model is read by someone else, or the model's answer attacks the app | B1, B5 | conversations are stored only in the app on the person's own computer, never on the group host; they travel over the encrypted peer connection; the model server stores nothing and logs only counts; the app's chat opens no local port; answers are shown as text (no HTML, no clickable links, no pictures). The owner of the computer that runs the model controls it and could read what is sent to it | implemented, tested (chat without a forward: `25-shared-model`; Markdown: unit tests); residual for the owner of that computer |
| T40 | A member reads another member's secrets from a job's settings (a notebook's token, `HF_TOKEN`, a database password) | B1 | the group host returns values of variables that look like secrets, by name or as an address with a password, only to the account that started the job; a notebook shared with the group shows its token to the members who may open it; a copy with hidden values is refused, and a member cannot schedule someone else's job that has secrets | implemented, tested (`a_jobs_secrets_are_shown_to_its_starter_only`); residual for other names (see below) |
| T41 | A job names an `ncompute/…` image this computer does not have, and the engine pulls whatever a stranger published under that name on Docker Hub | B4 | images under `ncompute/` are never pulled from a registry; they come with the app, from peers (T17) or from the release page, where the archive's SHA-256 and the image id must match the ones built into the app; the owner starts that download, and only its built-in HTTPS address is used; the scheduler offers a job only to computers that have its environment | implemented, tested |
| T42 | What a member taught a model runs code on the computer that serves it, or the examples reach people outside the group | B1, B3 | what was learned is read as plain numbers (safetensors), and only for layers the model has, in their shapes; a training's checkpoint is read without running code (`weights_only`); training and serving jobs have no network; the examples travel with the job to the computer that trains. They are the job's files: members of the group can see them, and the app says so before the start | implemented, tested |
| T43 | A computer that helps a training (ADR-0037) runs code on the training's computer, reaches it without being asked to help, or spoils what is learned | B3, B4 | helpers are jobs of the same member, naming a training of theirs in the same group; the training's agent asks the host on every connection whether the caller runs a helper of it now; only the declared port is reached and neither sandbox gets a network; messages are short JSON and raw numbers of exactly the expected size, never Python objects, and no memory is set aside for a larger one that is only announced; numbers that are none end the connection; every step changes the model by a bounded amount | implemented, tested (`leases.rs`, `test_finetune.py`, `32-teach-on-two-computers.mjs`); a helper's owner could still send wrong numbers, see below |

## Residual risks (documented, accepted for now)

- Container isolation on Windows (the Ncompute engine, or Docker Desktop in development)
  shares one Linux kernel, in the WSL2 VM, across all workloads on that device. The boundary to the Windows host is the VM; between workloads it
  is the container. For mutually untrusted tenants on Linux workers, enable gVisor or Kata.
- GPU isolation: a granted GPU is shared at the driver level. A workload can observe GPU
  memory contention. MIG partitioning is not available on consumer GPUs. The limit on a job's
  graphics memory is PyTorch's own (ADR-0035): a program written to get around it can.
- Peer CAS access uses a pinned peer identity and a content hash. The holder currently does not
  check a per-job transfer grant. A peer that learns a hash may be able to fetch the associated bytes
  from a holder with which it shares a group.
- Writable job directories are host-backed. The scheduler reserves requested storage, while runtime
  output limits bound the data saved to history. Per-container disk quotas for these mounts remain open.
- A shared model's API has no key of its own (T32). The app's chat opens no forward (ADR-0034), so this
  concerns only members who use the model in their own programs. While a member has a forward open, any
  process on that member's computer can call the model through it. Only computers of the group
  can open a forward, and `--share me` limits it to the starter's computers. A per-service key
  is an open decision.
- A web app a member serves from a job decides itself which `Host` and `Origin` it accepts; the
  forward passes requests on unchanged. JupyterLab and the shared model check them.
- Secrets in a job's environment are hidden from other members by the variable's name (TOKEN,
  PASSWORD, KEY, …) or an address with a password (T40). A secret under another name, in a command's
  arguments, in the program or printed to the log is visible to the group, and the computer that
  runs the job always sees all of it.
- The group's copy of a model is found by the download job's name. A member could submit a job of
  that name that publishes other files as the model. Members trust each other with the models they
  share, as with any job's results; `ncompute model NAME --download` fetches a fresh copy from the hub.
- Installing a package that comes as source runs its build in the installing job's sandbox, since
  ADR-0029; with a compiler it can now also run C and C++ code it brings along. It gains nothing by
  it: Python code of the same package could do the same before.
- The owner of a computer that helps a training (T43) could change what it sends, and so make the model
  learn something else, a bounded amount in every step. The same is true of any computer a job runs on:
  its result is only as good as that computer. Choose helpers you would also let train alone.
- **Let this PC download models** (AI → Models) lets the group's jobs on that computer reach Hugging Face, and
  PyPI and npm for packages. A job could send data there. It is one click by the computer's owner, names the
  sites, and is off again under This PC → Sharing.
- A service relay runs one `docker exec` and one Python process per connection, under the
  job's limits. A member with access can keep 48 connections open from each of their computers.
- A compromised control plane can still introduce a **new** device (new ID, its own key) into a
  room, and without strict mode a device trusts such a peer on first use. Strict mode closes this
  at the cost of verifying every peer by hand. It cannot swap the key of a device a peer already
  knows (T5b).
