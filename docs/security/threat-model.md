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
| T2 | Host file exposure | B3 | workspace is a fresh per-job directory under the agent data dir. Inputs are materialized from CAS, never bind-mounted from user paths; inline input paths are validated (no `..`, absolute or backslash paths) | implemented (Phase 3) |
| T3 | Network abuse from workload | B3 | `--network none` by default (verified). Enabling network needs policy `allow_network`; it then gets the default bridge (egress filtering not yet implemented) | implemented (Phase 3), egress filtering planned |
| T4 | Resource exhaustion / overheating | B3 | cgroup limits; health engine admission control; emergency stop | implemented |
| T5 | Device impersonation | B4 | mutual TLS 1.3. Peer SPKI fingerprint pinned to the value from the control plane for that DeviceId; only devices sharing a room are pinned; un-pinning closes live connections | implemented (Phase 2), tested: wrong fingerprint, unpinned client, revocation |
| T6 | Tampered chunks or checkpoints | B4 | BLAKE3 verification on receipt and before restore; manifest hash registered with the control plane under epoch | implemented with CAS |
| T7 | Replay or stale commits | B1/B4 | execution epochs (fencing); nonces in device auth challenge | implemented with leases |
| T8 | Local API hijack | B5 | loopback only, random 256-bit token in a user-only file, `Host` header check (prevents DNS rebinding from browsers), no CORS except the Tauri origin | implemented |
| T9 | Device key theft | B6 | key file in the per-user app data dir; Windows: DPAPI-protected (CryptProtectData). Linux: 0600 permissions. Hardware-backed keys (TPM) are planned | DPAPI planned in Phase 2 hardening |
| T10 | Password or session theft | B1 | Argon2id, session tokens stored hashed, short-lived device tokens, TLS | implemented |
| T11 | Audit tampering | control plane | hash-chained audit log; DB role without UPDATE/DELETE on `audit_log` | implemented |
| T12 | Owner cannot stop usage | B2 | emergency stop works locally without the control plane; revocation stops containers (measured 0.4 s); orphaned containers stop at the lease deadline even if the agent died (ADR-0011) | implemented |
| T13 | Relay MITM | B4 | relay forwards ciphertext only; QUIC end-to-end with pinned certs | implemented, tested (relay-only connection keeps pinned mTLS) |
| T13a | Relay abuse with a forged or stolen ticket | B4 | tickets MAC'd with a secret shared only by control plane and relay; per pair and holder, 1 h TTL; the relay forwards only between the two bound sides; a thief gets ciphertext it cannot decrypt and cannot complete a handshake | implemented, tested |
| T13b | Relay as an open proxy or amplifier | B4 | no forwarding without a valid ticket; per-session rate cap; session limit; idle timeout. Residual: a STUN answer (32–44 B) is up to 2.2× its 20 B request, so spoofed-source STUN is a small amplifier; ALLOCATE replies are smaller than requests. Per-source rate limiting on the main port is not implemented yet | implemented (residual open) |
| T14 | Malicious checkpoint used to exploit the restoring host | B3 | restore runs inside the sandbox; deserialization (`torch.load`) happens only inside the container, with `weights_only=True` where supported | implemented in SDK |

## Residual risks (documented, accepted for now)

- Container isolation on Docker Desktop shares one Linux kernel (in the WSL2 VM) across all
  workloads on that device. The boundary to the Windows host is the VM; between workloads it
  is the container. For mutually untrusted tenants on Linux workers, enable gVisor or Kata.
- GPU isolation: a granted GPU is shared at the driver level. A workload can observe GPU
  memory contention. MIG partitioning is not available on consumer GPUs.
- A compromised control plane could pin a malicious fingerprint for a device ID. Mitigation
  planned: owner-signed room membership and out-of-band fingerprint confirmation in the UI.
