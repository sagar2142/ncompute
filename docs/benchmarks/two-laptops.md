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

## Second session, 2026-12-16, app 0.6.0-preview.3 to preview.5

Same two laptops, same Wi-Fi. SHREYAS runs the preview ZIP (unpacked, not installed) as a member that joined with
its device key; this repository's `lan-host.ps1 -Gpu` hosts. Link: direct, RTT 9 to 12 ms, 44 to 100 Mbit/s. SHREYAS
received the CUDA environment (3.13 GB) from the host over the Wi-Fi within 15 minutes of joining.

| Scenario | Result | Notes |
|---|---|---|
| 01 remote run | ✅ | 1.8 s from submit to result |
| 05 migration | ✅ | SHREYAS → A; bitwise identical to the uninterrupted run; restore 70 ms; interruption ≤ 465 ms |
| 06 migration, checkpoint fetched on demand | ✅ | 36 KB over the Wi-Fi in 43 ms; restore 160 ms; interruption ≤ 600 ms; bitwise identical |
| 11 drain | ✅ | a) revocation: resumed from step 266; b) 120 °C on A (SIMULATED): progress saved first (461 ms), resumed on SHREYAS from step 169. Both bitwise identical |
| 15 distributed map | ✅ | 4 partitions at once on both laptops, 9.0 s; split by itself into 8 partitions, 8.9 s |
| 17 objects | ✅ | one 4 MiB object crossed the network; a 64 MiB object read by two later jobs, memory-mapped |
| 22 pipelines | ✅ | a step waits for the one before it and reads its files; a step after a failed one does not run |
| 24 services | ✅ | web server in a job on SHREYAS, opened on A: 2 MiB down and 512 KiB up byte for byte, 8 connections at once, closing cuts open connections |

From here on with preview.4 (SHREYAS's graphics card accepted):

| Scenario | Result | Notes |
|---|---|---|
| 10 automatic migration | ✅ | throttling on A (SIMULATED); the rebalancer moved the job to SHREYAS 27 s later unasked; bitwise identical |
| 14 control plane restart during a migration | ✅ | failed here on 2026-11-23, now passes: completed across the restart, interruption 877 ms, bitwise identical |
| 16 GPU migration | ✅ | RTX 3050 → RTX 4060 in the middle of training, interruption 647 ms, continued from step 98; final loss within 1.4e-7 of the uninterrupted run |
| 18 workspace jobs | ✅ | sweep limited to SHREYAS ran only there; batch spread over both; `@ncompute.remote` on SHREYAS |
| 19 command line and notebook cells | ✅ | project folder, output files and cells on SHREYAS |
| 20 fair sharing | ✅ | preview.5: a waiting normal-priority job paused the low-priority one on SHREYAS, which resumed from step 115; bitwise identical |
| 21 packages | ✅ | installed once on A, the computer that allows it; SHREYAS fetched the packages from A and ran the jobs without network |
| 23 metrics, early stop | ✅ | trials that do not learn stopped early |
| 27 stop for health, come back | ✅ | 120 °C on A (SIMULATED): the job went back to the queue and finished on A after it cooled down |
| 28 training rounds | ✅ | one PyTorch model on both cards at the same time: loss 0.1792 → 0.0210 → 0.0104 in 3 rounds, 81 s |

### A language model on the second laptop's card

`ncompute model Qwen/Qwen2.5-1.5B-Instruct --gpu` on SHREYAS, used from A. The group's copy (3.1 GB) was on A and
was copied over the Wi-Fi first; from submit to the first chat took 5.3 minutes at most. Loading onto the card 3.4 s,
3.7 GB of it used. 30 tokens/s; first text after 0.13 to 0.39 s (1.7 s for the very first request). Under load the
card reported 2595 MHz, 45 W, 55 °C and **no** slowdown reason, which confirms that the idle flag means nothing.

### What sharing the cards is worth

The same 8 independent trainings (small convolutional network, 500 steps each, one at a time per card):

| Computers | Wall time | Per job on the card |
|---|---|---|
| A (RTX 3050) | 305 s | 30.4 to 30.9 s |
| SHREYAS (RTX 4060) | 202 s | 20.3 to 21.5 s |
| both | **125 s** (3 jobs on A, 5 on SHREYAS) | unchanged |

2.4 times as fast as A alone, 1.6 times as fast as SHREYAS alone. The best possible split would take 121 s. Starting
a job (container, CUDA, PyTorch import) costs 4 to 7 s each time, so many very short GPU jobs gain less.

### Found and fixed

The RTX 4060 took no GPU work at first. Its driver reports `SW_THERMAL_SLOWDOWN` without a break at 31 °C, idle at
about 10 W, mostly without a utilization reading, and the health engine called that THROTTLING. One bug made it
worse: the scheduler kept processor jobs away as well. Both are fixed; the rule for cool cards is in
[`04-telemetry-and-health.md`](../architecture/04-telemetry-and-health.md).

Preview.4 still refused GPU jobs for a while after hard work: the idle flag counted again once the card was within
10 °C of `warm` (62 °C right after a job). Flags now count only while the card works (preview.5). Confirmed on SHREYAS
with preview.5: four minutes at 100 % up to 70 °C, not blocked in any reading, the next job started at once.

While the card sleeps, its driver repeats the last temperature: exactly 69 °C for six minutes, 63 °C on waking. A card
that fell asleep hot would have stayed blocked. Fixed after preview.5; tested with simulated readings only.

The processor temperature of SHREYAS was a constant, 27.85 °C at every load. Such readings are now left out; with preview.5 it was gone within
12 minutes of starting the app.

The laptop was in the group twice (a November entry and the new one, different accounts), and "more than one computer
named SHREYAS" did not say how to choose. The SDK, the command line and the VS Code extension now list both ids and
which one is online.

While SHREYAS copied the 3.1 GB model, the job said only RUNNING and the app "Loading the model into memory". Jobs now
say "Copying model: 1.2 GB of 3.1 GB (38%)" while a computer gets their files.

Two scenarios assumed the test's own agent-b and were corrected: 18 counted only the rows that succeeded when it
checked that a batch spreads over both computers, and 20 (fair sharing) assumed that B shares 2 cores; SHREYAS shares
6.4, so both jobs fitted next to each other and nothing had to pause. Both pass since.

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

## One model split over both graphics cards, 2026-12-16

`Qwen/Qwen2.5-7B-Instruct-GPTQ-Int8` (revision `6711f2b6fc95`): 8.86 GB, 28 layers. It fits on neither card. Asked for
all of it, the RTX 3050 (4.29 GB) ran out after 2.85 GB, and the RTX 4060 (8.59 GB, its owner shares 6 GiB) after 6.37 GB.

Two GPU service jobs each held a part and the weights went straight into the cards' memory, not to the disk
(`tests/bench/split-model`: `stage.py` runs in the jobs, `client.py` on the host, outside the sandbox).

| | RTX 3050 (A) | RTX 4060 (SHREYAS) |
|---|---|---|
| Layers | 1 to 8, word embeddings | 9 to 28, output layer |
| Graphics memory used by the weights | 2.99 GB | 5.84 GB |

Loading took 17 min (74 Mbit/s from Hugging Face, with SHREYAS's part passing over the Wi-Fi twice). Two questions
(53 and 200 tokens, the second cut at the limit): 2.74 and 2.78 tokens/s, 94 % of the time on the cards and 6 % for the
Wi-Fi and the forwarding. Both answers made sense. Most of the time goes into unpacking 8-bit weights for every token.

This is a test script on top of services, not a feature of the app: **AI → Models** still runs a model on one computer.

```powershell
python -m ncompute run tests\bench\split-model\stage.py --gpu "3.5 GiB" --memory "3 GiB" --serve 8080 --on <A> --detach
python -m ncompute run tests\bench\split-model\stage.py --gpu "5.9 GiB" --memory "4 GiB" --serve 8080 --on <B> --detach
python -m ncompute open <job> --no-browser      # for each: its local address
python tests\bench\split-model\client.py Qwen/Qwen2.5-7B-Instruct-GPTQ-Int8 <address A>=0-7 <address B>=8-27
```

### A bigger one, partly in normal memory

`Qwen/Qwen2.5-14B-Instruct-GPTQ-Int8`: 16.65 GB, 48 layers. Both cards together (4 and 8 GB, of which SHREYAS shares 6) do
not hold it either. So 16 layers and the two word tables stayed in the laptops' normal memory, for their processors.

| | RTX 3050 (A) | A's processor | RTX 4060 (SHREYAS) |
|---|---|---|---|
| Layers | 1 to 11 | 12 to 21 | 22 to 48: 21 on the card, 6 in normal memory |
| Graphics memory used by the weights | 3.15 GB | none | 5.98 GB |
| Seconds a token, rehearsed | 0.20 | 0.24 | 0.52 |
| Seconds a token, measured | 0.20 | 0.86 | 0.54 |

Loading took 33 min (67 Mbit/s). Three questions (7, 93 and 160 tokens, the last cut at the limit): 0.48, 0.60 and 0.61
tokens/s, 7 to 9 s until the first token, 95 to 97 % of the time computing. The answers made sense.

- The first version ran at 0.16 tokens/s. It turned the weights into 32-bit numbers before multiplying, in new memory each
  time. PyTorch's 8-bit kernel takes 4.5 ms for a matrix that took 40.8 ms, with a rounding difference of 0.25 %.
- A's processor was still 3.5 times slower than rehearsed. Windows had 4 GB free and was reading part of the Docker machine's
  memory back from the disk, and the processor ran at half its clock.
- A third laptop, ARJUN (RTX 3050, 4 GB), was meant to take layers 12 to 21 on its card. It **did not take part**: its
  processor was at 70 to 100 °C with nothing from the group running, so its health rules kept the job waiting for about an hour.
  At 68 °C it took the job, but its own programs left 1.3 of 7.4 GB of memory; at 98 % used its agent stopped the part.

`+N` after a part keeps N of its layers in normal memory, `--head-in-ram` the word table at the end (the one at the start
always stays there), and `--rehearse` says in seconds whether each part fits and how fast it is, before the gigabytes travel.
`-- 4` gives `stage.py` four processor threads.

```powershell
python tests\bench\split-model\client.py Qwen/Qwen2.5-14B-Instruct-GPTQ-Int8 <A, card>=0-10 <A, processor>=11-20+10 <B>=21-47+6 --head-in-ram --rehearse
```

### Faster layers, 2026-12-17

Both results above are from before this change. `stage.py` now computes a layer with its own small programs for the card, which
PyTorch builds when the part starts. They multiply with the packed weights as they are, and do a layer in 8 steps instead of
about 45 (starting a step takes about 55 µs under Windows). One layer of the 14B model's size, random weights, 300 words of
context, on the RTX 3050 on mains power:

| | Before | Now | Difference in the result |
|---|---|---|---|
| 8-bit layer on the card | 18.9 ms | 1.96 ms | 0.04 % |
| 4-bit layer on the card | 29.3 ms | 1.32 ms | 0.03 % |
| 8-bit layer in normal memory | | 20.8 ms | 0.24 % from the card |

With real weights, `Qwen2.5-0.5B-Instruct-GPTQ-Int4` on this one card answered correctly at 28 tokens/s.

**Not measured yet:** a model split over both laptops with this code. The mains power failed before the run, and SHREYAS does not
share on battery. `Qwen/Qwen2.5-14B-Instruct-GPTQ-Int4` (9.99 GB) should fit on the two cards, without normal memory.
