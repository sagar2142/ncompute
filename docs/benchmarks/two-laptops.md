# Benchmarks: two real laptops on one Wi-Fi

First run of the system tests across two physical computers, 2026-11-23. Release builds.

| | Device A (host) | Friend's laptop (`SHREYAS`) |
|---|---|---|
| Processor | Intel Core i5-12500H, 16 threads | Intel Core i7-13650HX, 20 threads |
| Memory | 32 GB | 24 GB |
| GPU | RTX 3050 Laptop GPU, 4 GB (Ampere, sm_86) | RTX 4060 Laptop GPU, 8 GB (Ada, sm_89) |
| Ncompute | group host (`scripts/lan-host.ps1`: control plane over pinned HTTPS) + agent A on Docker Desktop 29.5.3 | only the installed app (v0.1.0 test build): Ncompute engine in WSL 2, joined with a join code |
| Power | mains | mains |

Network: the same home Wi-Fi. The measured link between the two (agents' probes, reported to the host):
RTT 14.8 ms (p95 22 ms), jitter 8.6 ms, loss < 0.01 %, throughput 77.5 Mbit/s, direct (not relayed).

Job environments reached the friend's laptop from Device A over the peer fabric (Python, PyTorch CPU, network gate,
PyTorch CUDA), pinned by image id.

## System tests (`NC_E2E_B_REMOTE=1`, `NC_E2E_GPU=1`)

| Scenario | Result | Notes |
|---|---|---|
| 01 remote run | ✅ | result matches local recomputation |
| 05 migration | ✅ | SHREYAS → A mid-training, **bitwise identical** to the uninterrupted run on a different CPU; restore 97 ms; interruption ≤ 765 ms |
| 06 migration, checkpoint fetched on demand | ✅ | 36 KB over Wi-Fi from SHREYAS; restore 152 ms; interruption ≤ 559 ms; bitwise identical |
| 10 automatic migration | ✅ | simulated throttling on A; the rebalancer moved the job to SHREYAS unasked; bitwise identical |
| 11 drain | ✅ | a) revocation: final checkpoint, resumed from step 131 on SHREYAS; b) simulated 120 °C on A: progress saved first (488 ms), resumed on SHREYAS from step 174 (periodic checkpoint was at 105) |
| 14 control plane restart during a migration | ❌ → fixed | see below |
| 15 distributed map | ✅ | partitions in parallel on both laptops, exact Σx², 5.4 s |
| 16 GPU migration | ⚠ → test corrected | see below |
| 17 objects | ✅ | a 4 MiB object crossed the network, mounted read-only, byte-identical |
| 02, 03, 04, 07, 09, 12, 13 | skipped | need B's local API (another computer); 08 needs a third agent |

### 14: found a missing retry
On two laptops the destination takes longer to prepare, so the source's checkpoint was taken while the control plane
was down (killed 2 s into the migration by the test). Registering it failed once (`error sending request`) and was not
retried: the migration rolled back (the job still finished correctly, bitwise identical, on A). Fixed: registration
retries for up to 45 s on network errors and 502–504; the control plane returns the existing checkpoint for a repeated
registration instead of minting a second id. Re-run: see the table below.

### 16: different GPU models are not bitwise identical
The GPU run migrated from the RTX 3050 to the RTX 4060 at step 82 (interruption 620 ms) and finished there. The final
loss was 0.20755418 against 0.20755422 for the uninterrupted run on the RTX 3050 (relative difference 2e-7): CUDA
libraries choose different kernels per GPU architecture, so bitwise identity is only expected on the same model (as
on one laptop before). The scenario now requires bitwise identity on the same model and agreement to 1e-4 across
models.

## Re-run after the fixes

Pending: the friend's laptop went offline (app closed or asleep) while the host was rebuilt. The fixes are covered by
tests on one machine (`checkpoints_are_fenced_and_used_for_restore` registers the same checkpoint twice; scenario 16's
check is plain arithmetic on the recorded results: relative difference 2e-7 < 1e-4). To re-run once both laptops are
on (from the `lan-host.ps1` window):

```powershell
$env:NC_E2E_ONLY = '14,16'; $env:NC_E2E_GPU = '1'; $env:NC_E2E_B_NAME = 'SHREYAS'
$env:NC_E2E_REF = 'b989d899b6c28e695d0589fe2f7eef3af28009b343ebb9f0ebf9c1aaae4cdc30,0.20755415'
node tests\e2e\run-all.mjs
```

## Accounts against the real group host (ADR-0019)

A second agent on Device A, against the host over pinned HTTPS, with the join code (release build, 2026-11-23):

| Step | Result |
|---|---|
| sign-up with a 5-character password | refused: "Use at least 10 characters for the password." |
| sign-up + join the group with the join code | ✅ 0.4–0.5 s; sharing on with the join limits (8 cores, 7.9 GiB) |
| sign-out | ✅ session ended on the host; group host and last email kept; sharing paused |
| calls while signed out | refused (`not signed in`) |
| sign in again, no join code (remembered host) | ✅ 0.14–0.18 s |
| password change with a wrong current password | refused (403), **session kept** (before the fix: 401 signed the owner out) |
| password change | ✅ |
| 5 wrong passwords, then the right one | 401 × 5, then 429 "Too many attempts. Try again in 15 minutes." |
| owner removes the test members | ✅ 204; their computer left the group with them |
