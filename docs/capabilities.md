# Capabilities & Limitations

Status as of the current `main`. **Implemented** means built, compiled, and covered by automated tests that ran on
real hardware where it applies. **Planned** means not in the codebase yet. Planned items are never presented as
working in the UI: those pages say "Not available in this build".

Legend: ✅ implemented · 🧪 experimental · ⏳ planned · ❌ not supported (by design or platform)

What still has to be run on real machines before the next release, with the commands: [`runbooks/verify-before-release.md`](runbooks/verify-before-release.md).

## Hardware discovery & telemetry

| Capability | Windows | Linux | Notes |
|---|---|---|---|
| CPU utilization (total, per core) | ✅ | ✅ | `sysinfo` |
| CPU effective frequency | ✅ | ✅ | Windows PDH `% Processor Performance` × base; Linux cpufreq |
| CPU throttle indicator | ✅ | ✅ | Windows PDH `% Performance Limit` + thermal zone `% Passive Limit` / `Throttle Reasons`; Linux `thermal_throttle` counters |
| CPU temperature | ✅ (ACPI thermal zones) | ✅ (hwmon coretemp/k10temp) | Windows zones may be board or skin sensors, not the die. Per-core die temperatures on Windows need a vendor kernel driver, which Ncompute does not install |
| CPU package power | ❌ | ✅ if RAPL is readable | Windows exposes no package power without a driver; Linux RAPL is often root-only |
| GPU (NVIDIA) utilization, VRAM, temperature, clocks, power, power limit, P-state, clock-event reasons, fan | ✅ | ✅ | NVML, loaded from the driver; no CUDA toolkit required |
| GPU hardware thermal limits | ✅ | ✅ | slowdown/shutdown from NVML. "Max operating" is recorded but not used: the RTX 3050 Laptop reports 105 °C there, above its 100 °C shutdown |
| GPU boost target temperature | ⏳ | ⏳ | not exposed by the NVML wrapper we use; thresholds derive from slowdown instead (same result on the RTX 3050) |
| AMD / Intel GPU compute telemetry | ❌ | ❌ | listed as unavailable. Jobs do not use these cards either: each make needs its own PyTorch build of several GB, its own way into the sandbox and its own telemetry, and there is no such card to test on |
| Battery %, AC state, battery saver | ✅ | ✅ (no saver flag) | |
| Agent self-footprint (CPU %, RSS) | ✅ | ✅ | reported in every sample |

## Hardware health engine

| Capability | Status | Notes |
|---|---|---|
| HEALTHY / WARM / THROTTLING / CRITICAL / UNAVAILABLE per subsystem | ✅ | cpu, each gpu, memory, power, agent |
| Hardware-specific thresholds + owner caps | ✅ | conservative defaults (low confidence) when hardware reports none |
| Hysteresis (3-sample escalate, 10-sample + 30 s de-escalate, 3 °C margin) | ✅ | property-tested: no fast flapping |
| Immediate CRITICAL | ✅ | |
| Stale or lost sensor → UNAVAILABLE | ✅ | |
| Trend → seconds-to-critical | ✅ | least squares over 60 samples |
| Admission control from health | ✅ | missing sensors → 50% cap + checkpointable-only |
| Health actions → stop running workloads on CRITICAL | ✅ | saves a final checkpoint first when the workload's last one was measured < 5 s (verified: 246 ms, resumed 68 steps later than the periodic checkpoint); the job goes back to the queue and the computer takes it again once healthy (e2e `27-health-stop-comes-back`) |
| Health digest in heartbeats (per-subsystem state, since, metric, critical threshold, seconds-to-critical; CPU slowdown factor) | ✅ | input to the rebalancer and to thermal-aware placement |
| Controlled fault injection (SIMULATED samples) | ✅ | `--enable-fault-injection` + `POST /v1/test/telemetry-override`; every overridden field is labelled |

## Resources & sharing

| Capability | Status |
|---|---|
| Five-layer capacity (physical/available/contributed/reserved/utilized) | ✅ |
| Owner sharing policy (CPU, memory, per-GPU + VRAM + power cap, storage, thermal caps, battery, availability windows, image allow-list, network) | ✅ |
| Policy is local-authoritative, persisted, versioned, audited | ✅ |
| Game mode: no new shared work while a full-screen app runs; running work moves away after ~30 s (ADR-0024) | ✅ Windows (`SHQueryUserNotificationState`); Linux reports unknown and keeps sharing |
| A computer stays awake while it runs a job; with "Stay awake while sharing" also between jobs, plugged in | ✅ Windows (power request, shown by `powercfg /requests`); closing the lid still puts a laptop to sleep |
| Share only while the owner is away (no keyboard/mouse input for N minutes) | ✅ Windows (`GetLastInputInfo`); off by default |
| Reservation ledger that never over-reserves (property-tested) | ✅ |
| Owner revocation evicts newest reservations first and stops their containers | ✅ (measured: container gone 0.4 s after the policy change) |
| Emergency stop (works without the control plane) | ✅ |
| Enforcement inside containers (CPU NanoCpus, memory without swap, PID limit) | ✅ (OOM kill verified) |

## Identity, accounts, rooms

| Capability | Status |
|---|---|
| Device identity: ECDSA P-256 key + self-signed cert, SPKI fingerprint | ✅ |
| Accounts (Argon2id), opaque session tokens stored hashed | ✅ |
| Device registration bound to account; key reuse by another account rejected | ✅ |
| Challenge–response device tokens (single-use challenges) | ✅ |
| Device revocation (tokens invalidated immediately) | ✅ |
| Compute rooms, invites, roles, owner-only device sharing | ✅ |
| Hash-chained, append-only audit log + verification endpoint | ✅ |
| Device key protected at rest | ✅ Windows: in the TPM when one is ready (Platform Crypto Provider, non-exportable; a DPAPI key of an older build is imported once, keeping its fingerprint, and the file copy is destroyed), otherwise DPAPI (current user, app entropy); plaintext keys of older builds migrated and scrubbed; Linux: file mode 0600. Verified on an Intel PTT TPM 2.0: new keys, migration, and a pinned mutual-TLS handshake between two TPM-held keys. A group host's key stays on DPAPI (a backup host must be able to take it over) |
| Session token protected at rest | ✅ Windows: DPAPI-sealed in the agent database (threat T10) |
| Peer key trust independent of the control plane | ✅ keys pinned on first use per device ID; a changed key is refused with a critical alert; owners verify safety codes out of band; strict mode connects only verified peers |

## Desktop app on its own (ADR-0017, ADR-0018, ADR-0019)

| Capability | Status |
|---|---|
| One installer (NSIS, per user, no administrator rights): app + agent + engine; uninstall removes the engine | ✅ built by `scripts/build-desktop.ps1`, with the app's logo in the install and uninstall windows. 2026-12-16, GPU laptop: installed, the installed copy passed the whole `desktop-first-job` run, the app opened and closed its agent and engine, and uninstalling left only the settings; ⏳ code signing (SmartScreen warns on the test build) |
| Preview ZIP for test computers (`scripts/preview.ps1`): unzip and start, no installer, installed apps not updated to it | ✅ `0.6.0-preview.1`, 2026-12-15: the unpacked folder passed the whole `desktop-first-job` run (engine, host, jobs, backup) and a first start as a new user. Second physical computer (2026-12-16, SHREYAS): `0.6.0-preview.3` and `.4` unpacked, started and updated by hand; it kept its place in the group |
| App starts its agent and engine when opened, stops them gracefully when closed | ✅ |
| Ncompute engine: own WSL 2 distro with Moby/containerd/runc, no Windows drives, interop off, only the job folder mounted | ✅ verified on Device A (install + start ≈ 5–8 s). Fixed 2026-12-15: since 2026-12-02 (the code in 0.4.0 and 0.5.0 is the same) the agent panicked on its first TLS connection to the engine, which then stayed "starting"; found by `desktop-first-job` on the release build, test `a_tls_engine_that_does_not_answer_is_an_error_not_a_panic` |
| Engine API over mutual TLS on 127.0.0.1 with per-start certificates | ✅ verified (client without certificate refused) |
| GPU jobs through CDI in the engine | ✅ verified on Device A (PyTorch on the RTX 3050) |
| Turning WSL on from the app (administrator prompt, possible restart) | ✅ implemented, checks Windows' answer, falls back to the Windows features on old builds, reports virtualization off in the firmware; ⏳ not yet exercised end to end on a machine without WSL (the friend's laptop needed WSL turned on by hand with the earlier build) |
| Job images pinned by image id and verified before and after loading | ✅ the installer includes CPU Python for new groups; peers supply the others, and where no computer of the group has one its owner downloads it from the release page in the app (resumes after a broken connection, checked by SHA-256 and image id; e2e `30-images-from-the-release-page`, 2026-12-16). A peer without the disk space for it refuses and says why (e2e `29-images-from-a-peer`). Builds that an update replaces are removed from the engine |
| HTTPS control plane with its own key, pinned by join code; one-step join | ✅ (impostor key refused in tests) |
| First-run onboarding, Home, Engine page, sharing switch and Stop everything in the top bar | ✅ the switch is off while the battery keeps the computer from sharing, and offers to share on battery; Home shows what the group shares together and what each computer adds (2026-12-16) |
| Task-first navigation (5 sections with tabs), plain-language waiting reasons, estimate before submitting, notification when your job finishes | ✅ |
| Accounts: sign in / create account in the app, password change, sign-out (pauses sharing), session expiry handling, claiming device accounts (ADR-0019) | ✅ control plane integration-tested |
| Sign-in guessing limits (per account and per address), password rules | ✅ tested |
| Live conditions of every computer in the group (Computers page, detail charts while the app is open) | ✅ |
| Fixed app frame (no sideways scrolling), one page grid, collapsing sidebar, no capsule shapes | ✅ |
| Two real laptops (Device A RTX 3050 ↔ friend's laptop RTX 4060) on one Wi-Fi | ✅ see `benchmarks/two-laptops.md` |
| Automatic signed app updates through the group host (`scripts/release.ps1`), online address optional (ADR-0020) | ✅ |
| Engine data that survives an engine upgrade | ✅ the update unpacks over the installed engine and keeps `/var/lib/ncompute` (images, containers); falls back to a clean re-import on failure. Opt-in WSL test `engine_update_keeps_job_environments` passes on Device A (a loaded image is still there after the in-place update); an update between two released engines not yet observed |
| macOS / Linux desktop builds | ⏳ the engine is Windows-only; Linux uses Docker Engine directly |

## Networking, execution, storage, migration

| Capability | Status |
|---|---|
| QUIC peer fabric: one connection per peer pair, mutual TLS 1.3, pinned SPKI fingerprints, ALPN `nc/1` | ✅ |
| Post-quantum hybrid key exchange (X25519MLKEM768) for peer QUIC and control-plane HTTPS; X25519 with older builds (ADR-0026) | ✅ |
| Peer authorization from the control plane (only devices sharing a room); revocation closes live connections | ✅ (verified on live agents: within one heartbeat) |
| Prioritized channels (control 100 … checkpoint 5), heartbeat datagrams | ✅ |
| Length-delimited Protobuf framing with a pre-allocation size limit | ✅ |
| Direct connection to advertised candidates (LAN / reachable addresses) | ✅ |
| LAN discovery of group hosts (mDNS, information only; finds a host whose address changed, verified by the join code's pin; ADR-0025) | ✅ |
| Members follow their host to a new address on the local network (same pin, verified over TLS; ADR-0027) | ✅ unit-tested; run on one PC 2026-12-15 (a member whose address went away found the host over mDNS; the address change was SIMULATED with a port forwarder); ⏳ not yet run on two physical computers |
| Backup host: the host's owner names a computer that keeps a sealed copy of the group and the host key, and can take over hosting with the same join codes; the old host stands down when it returns (ADR-0027) | 🧪 control plane integration-tested; takeover (13–18 s), follow (18–28 s; was 47 s) and stand-down (5 s) run end to end from the app on one PC with three agents (2026-12-15), not yet on two physical computers. Fixed the same day: installing the copy failed with "Access is denied" on Windows (also a group restore from a backup file, since 2026-12-03). Takeover is manual; jobs and history stay on the old host |
| STUN server-reflexive candidates (from the QUIC socket itself) | ✅ (RFC 5769 test vector; live agents against `nc-relay`) |
| Hole punching (dialer sends Initials, the other side punches) | 🧪 implemented; **not yet verified across real NATs** (needs two networks) |
| Ciphertext relay fallback (`nc-relay`, signed per-pair tickets, end-to-end pinned TLS, per-session rate cap) | ✅ (live agents relay-only: migration bitwise identical) |
| Relay anti-reflection: per-source-IP and global reply limits on the STUN/allocation port | ✅ (threat T13b) |
| Relayed connection upgraded to a direct path when one appears (retried every 60 s; old path closed after 20 s) | ✅ loopback-verified; across real NATs needs Device B |
| Fast recovery after a network change (other Wi-Fi, cable, new address): detected within 2 s, peers pinged with a 2 s deadline, only dead connections closed and dialed again, STUN re-queried | ✅ loopback-verified (closing and redial); a real Wi-Fi↔Ethernet switch not yet measured |
| Network monitor: heartbeat RTT (EWMA, p50/p95/p99), RFC 3550 jitter, QUIC path RTT/loss/cwnd, transfer throughput, reconnects | ✅ |
| Relay overhead measurement | ✅ loopback: RTT 1.3 → 2.0 ms, throughput −15–25% (debug builds); WAN not yet measured |
| Sandboxed CPU workloads (Docker; WSL2 VM boundary on Windows): non-root, read-only root, cap-drop ALL, no-new-privileges, no network by default, workspace-only mounts | ✅ (verified from inside the container) |
| Egress filtering for workloads with network: per-job internal network, HTTP(S) proxy only; private/loopback/link-local/metadata/CGNAT addresses refused after DNS resolution; optional owner allow-list of host names; ports 80/443 | ✅ (verified on Docker Desktop: direct, DNS, metadata, LAN, off-list and other ports refused; allowed host tunnelled) |
| Execution leases with epoch fencing; self-fencing at L − margin; lease reaping; re-placement under a new epoch | ✅ |
| In-sandbox lease supervisor (orphaned containers stop when the agent dies) | ✅ for Ncompute worker images (ADR-0011); third-party images rely on fencing + restart reconciliation |
| Job submission, cancellation, retries, OOM exclusion, device rejection with exclusion | ✅ |
| Submitter chooses the computers (`placement.only_devices`, up to 256; inherited by partitions and reduce; older hosts get the same through `avoid_devices`); job editor checklist and SDK `computers=` | ✅ scheduler, validation, estimate and SDK tested; run through a live group of two agents on one computer (`18-workspace-jobs.mjs`: every trial of a sweep limited to B ran on B); run on two physical computers 2026-12-16 |
| Rerun only the failed items or trials of a batch or sweep (failed CSV rows or files; sweep `trials` subset of the full grid, also for a rerun of a rerun); success counts in the job view and the finish notification | ✅ unit-tested; job view checked against a mocked failed batch; run through a live group (`18-workspace-jobs.mjs`: a batch rerun ran only its failed rows; a sweep rerun and a rerun of that rerun ran the right trial of the full grid) |
| Python `@ncompute.remote`: run a function from the submitter's own code through the local agent (source + JSON arguments shipped as an inline job; JSON result; `.submit`, `.map`) | ✅ tested against a local fake agent that runs the generated program; run against a live group (`18-workspace-jobs.mjs`: return values, `.map`, `computers=` by name, a raised exception named in `RemoteError`) |
| `ncompute` command: run a script or project folder (Python, Node.js, Bash; arguments after `--`; `--on` computers; `--gpu`; output files back with `-o`), list jobs, follow logs, results, outputs, cancel; short job IDs and `last` | ✅ tested against a local fake agent that runs each job (Python, Node.js and Bash, folder exclusions, limits); run through a live group (`19-cli-notebook.mjs`: a project folder on B with a module, a data file, arguments and an output file; Node.js and Bash scripts; `jobs`/`logs`/`result`/`show`; a failure exits 1 naming the exception) |
| Notebook `%%ncompute` (Jupyter, JupyterLab, VS Code): run a cell on the group, prints as they happen, last line's value back (`--out`), notebook variables in (`--in`), tracebacks with the cell's lines, `--no-wait`, `--outputs` | ✅ tested against a local fake agent; run through a live group in a real IPython 8 shell (`19-cli-notebook.mjs`: `--in`/`--out`, live prints, a raising cell reported at its own line) |
| Bash jobs (script, batch, sweep) in the CPU Python image: `bash /nc/in/run.sh`, progress via a `##NC` stdout line, result via `/nc/out/result.json` | ✅ starter scripts run in `python:3.12-slim` read-only, as nobody, without network; run through a live group (`18-workspace-jobs.mjs`: script result, non-root, batch over CSV rows) |
| Node.js jobs (script, batch, sweep, project folder with a `.js`/`.mjs`/`.cjs` entry) in `ncompute/worker-node:26`: Node.js 26 LTS on the Python worker's base and supervisor | ✅ image built; starters and a CommonJS project run read-only, as nobody, without network or capabilities in 256 MiB, with results matching the Python starters; an expired lease stops a Node job (exit 137); run through a live group (`18-workspace-jobs.mjs`: Node.js 26 script result, sweep limited to one computer) |
| GPU workloads in the sandbox (granted GPU by UUID; same hardening as CPU workloads) | ✅ Phase 6, verified on Device A (RTX 3050, Docker Desktop WSL2): only the granted GPU visible, non-root, read-only root |
| Limit on the graphics memory a job takes: what the owner shares (one job per card at a time) | ✅ for PyTorch 2.14 and later, through PyTorch's own setting, which the job's settings cannot lift (ADR-0035); tested on the RTX 3050: with a quarter shared, PyTorch stopped at 0.23 of the card, also when the job asked for all of it. Other programs are not held back: Docker cannot cap graphics memory and consumer cards cannot be partitioned |
| Scheduler: hard filters (consent, availability window, image allow-list, network/GPU permission, sandbox, health, battery, reliability, capacity) + ECT scoring + per-candidate explanation | ✅ (p95 0.013 ms at 64 candidates) |
| Job priority (`low`, `normal`, `high`; high for owners and admins) and fair order: highest priority first, then the member using the fewest of the group's cores (a GPU counts as 8 cores), then the oldest; job editor, `ncompute --priority`, `%%ncompute --priority`, `@remote(priority=)` (ADR-0028) | ✅ unit-tested (members take turns, priority first, GPU weight); control-plane integration tests (two members' waiting jobs alternate; high refused to a member, placed first for an admin) |
| Making room: a normal or high job that waited `--preempt-after-s` and fits nowhere pauses the fewest lower-priority checkpointing jobs (run ≥ `--preempt-min-run-s`) on one computer; checkpoint, requeue without using up a retry, fencing, resume from the checkpoint; called off when no longer needed (ADR-0028) | ✅ control-plane integration tests (pause after a saved checkpoint, call-off with resume, a paused job is not placed again while the job it made room for waits); two-agent e2e `20-fair-share` with PyTorch: pause after a checkpoint, fencing, the normal job runs, resume from the checkpoint without using a retry, bitwise identical (8 of 9 checks before the re-placement hold and the agent's wait for a stopping job were added; full re-run pending a quiet machine) |
| Network-aware placement (measured link throughput/RTT in ECT; data locality: replica holders pay no transfer) | ✅ (links from probes and transfers, reported in heartbeats; verified on live agents) |
| Active link probes (4 MiB, lowest priority, 15 min, rate-limited by the holder) | ✅ |
| Temperature-aware placement: < 10 °C headroom to critical filtered; graded penalty below 25 °C | ✅ (CPU + the granted GPU; devices without temperatures get no headroom penalty) |
| Distributed CPU jobs (map over `partitions`, each an ordinary leased/fenced/migratable job), result aggregation, optional reduce stage | ✅ Phase 5 (real Docker run: `15-distributed-map.mjs`) |
| Automatic choice of the number of partitions from ECT (`max_partitions`, job editor **Choose automatically**) | ✅ the control plane chooses 1 to `max_partitions` at submission: list scheduling of k equal parts over the eligible computers' free slots, taken only if ECT_k < 0.8 × ECT on the best single computer; the group's decision says why, and the editor's estimate shows the same choice. Scheduler, control plane and live-group tests (`15-distributed-map.mjs`) |
| One PyTorch model trained by several PCs, in rounds | ✅ every round each PC trains on its share of the data and a reduce stage combines the results into the model the next round starts from. The app's starter trains 200 steps per round and averages the models; `ncompute.training.run_round` can also combine plain gradients. CPU reference and host coordination tests; e2e `28-training-rounds` on the RTX 3050 (two agents, one card in turns): loss 0.179 → 0.021 → 0.010 → 0.008 in 4 rounds, 96 s. On two physical computers 2026-12-16 (RTX 3050 and RTX 4060 at once): 0.179 → 0.021 → 0.010 in 3 rounds, 81 s |
| One model split over the graphics cards of several PCs | ⏳ not in the app. Proven with a test script on services (2026-12-16): an 8.9 GB model that fits on neither the RTX 3050 nor the RTX 4060 answered at 2.8 tokens/s from both, and a 16.65 GB one, partly in normal memory, at 0.6 tokens/s ([`two-laptops.md`](benchmarks/two-laptops.md)) |
| PyTorch DDP/FSDP collectives across devices | ❌ not planned for home networks: every training step would send the whole gradient between the PCs (a model of 100 million numbers is 400 MB per step, over 3 s on gigabit Ethernet), and one PC leaving stops all. Rounds exchange the model once per round instead and survive a retry; teaching a ready model shares every step, with some megabytes each (ADR-0037) |
| Models and datasets in desktop Jobs | ✅ 2 GiB per dataset version, resumable upload, chunk-verified worker inputs, and native streaming artifact downloads |
| CUDA/PyTorch GPU workers (`ncompute/worker-pytorch:2.14.1-cu130`), GPU checkpoints and GPU → GPU migration (destination gets its own GPU, pre-warmed) | ✅ Phase 6: migrated GPU training bitwise identical, interruption 805 ms (one machine, one physical GPU); rerun 2026-12-13 on the GPU laptop: bitwise identical, interruption 693 ms. Between two laptops 2026-12-16 (RTX 3050 → RTX 4060): interruption 647 ms, final loss within 1.4e-7. The release CUDA runtime (`worker-pytorch:2.14.1-cu130`) runs eager PyTorch ops on the GPU in the sandbox (e2e `16`, new check) |
| Native C++/CUDA kernels | ⏳ not needed so far (PyTorch's kernels do the GPU work) |
| Content-addressed store (FastCDC + BLAKE3 + zstd, atomic, verified, path-safe) | ✅ |
| Cooperative checkpoints (control-file protocol, atomic `<seq>.tmp` → `<seq>`, state digest), periodic + on demand | ✅ |
| PyTorch adapter (model, optimizer, scheduler, GradScaler, Python/NumPy/Torch/CUDA RNG, sampler position, steps; `weights_only` load) | ✅ verified bitwise-identical continuation |
| Checkpoint replication to other room devices; restore from replica when the creator is gone | ✅ |
| Checkpoint transfer peer-to-peer over QUIC with dedup + resume | ✅ |
| Multi-source transfer (all replica holders at once, work stealing, adaptive batches, corrupt/partial holders routed around) | ✅ (loopback: 1,085 → 1,945 Mbit/s with two holders; WAN gain not yet measured) |
| Owner upload cap (`max_upload_mbps`) enforced on everything a device serves (chunks and link probes) | ✅ |
| Checkpoint retention + garbage collection (control plane keeps the newest 3 per job; finished jobs released after 1 h; devices collect unreferenced data after a 1 h grace) | ✅ |
| Owner storage cap on the checkpoint store (oldest replicas evicted first; in-use and recent data never; drops reported to the control plane) | ✅ |
| Incremental checkpoints | ✅ via CDC dedup (complete logical trees, no patch chains) |
| Manual migration: 14-state durable state machine, epoch-CAS ownership transfer, held destination, rollback that resumes the paused source | ✅ |
| Destination pre-warming (`DEST_PREPARING`: sandbox started and set up before the source pauses) | ✅ interruption **0.6–0.8 s** (was 5.8–6.5 s); images declare support (`com.ncompute.prewarm`), others migrate cold |
| Automatic migration (control-plane rebalancer): sustained THROTTLING, predicted critical, low battery; HEALTHY destination, cooldown, budget, confirmations, gain > 1.25 × cost; decision log | ✅ (verified on live agents with SIMULATED throttling: moved 27.6 s after onset, bitwise identical; ADR-0012) |
| Rebalancing for memory pressure (memory ≥ 90% for 30 s; safety) and utilization imbalance (job runs < ⅔ of the speed another healthy device measured for its class; benefit model decides) | ✅ (control-plane integration tests) |
| Rebalancing for link congestion | ❌ not a trigger: a single-device job does not use the network while it runs; migration cost already uses the measured link. Revisit with Phase 5 |
| Measured per-device speed per workload class (progress rate × reference runtime, recorded while not throttling) in placement ECT and the migration cost model | ✅ |
| Owner revocation saves a final checkpoint (10 s window) before stopping | ✅ |
| CRIU / cuda-checkpoint adapters | ❌ not planned for now: Linux only, and no Linux test machine is available |
| Distributed object memory: named immutable objects published by jobs, fetched peer-to-peer and mounted read-only for consumers, placement locality, pin/replicate, retention (an object stays while a job that takes it as an input is unfinished, then 1 h) | ✅ Phase 12 (real Docker run: `17-objects.mjs`). Retention fixed 2026-12-14: objects went 1 h after the job that published them, even under a running or waiting job that used them (found by `25-shared-model`; control-plane test `retention_keeps_objects_that_unfinished_jobs_take_as_inputs`). Linux, 2026-12-23: files that a job keeps to its own user are published too, and the job's folder is deleted (`17-objects.mjs` on GitHub's Ubuntu machine; both failed up to 0.6.0) |
| Package environments: a job lists Python (`requirements.txt`) or Node.js (`package.json`, lock file) packages; the group installs them once on a computer whose owner allows it (PyPI/npm only, through the egress proxy; pinned npm fetched and SHA-512-checked), publishes them as an object, and jobs fetch them peer-to-peer and see them read-only; same list in another form reuses it; failed installs fail the jobs with the reason; packages that come as C or C++ source are compiled with a compiler fetched from PyPI for that install; each processor type in the group has its own copy; job editor, `ncompute run --packages/--requirements`, `%%ncompute --packages`, `@remote(packages=)` (ADR-0029) | ✅ unit tests (parsing, refusals, key); control-plane integration test (one install per group, permission, mount, reuse, holders, failure); two-agent e2e `21-packages`: tabulate installed on A and used on B, reused without a second install, `ms` through `import` and `require`, a missing package fails the job (20 of 20 checks). 2026-12-15: `annoy` compiled on A and used on B, with right results (22 of 22 checks); mixed processor types: scheduler, placement and control-plane integration tests with a SIMULATED ARM computer, ⏳ not yet with a real one. Not covered: packages that need a system library, Fortran or Rust, and npm packages that need install scripts. Installed on the engine's own disk, shared as one archive and unpacked once per computer (ADR-0033): 2026-12-15 on the GPU laptop, the same 20 checks in 47 s; a notebook's first start, JupyterLab install included, 93 s (2026-12-13, through the Windows bind mount: ~27 min), a model's second start 37 s (234 s) |
| Invite links (`ncompute://join/<code>`, registered per user; one app instance; the code is only filled in, joining still takes a click) with a ready-to-send message and a QR code of the link | ✅ link parsing unit-tested (Rust, TypeScript); on the GPU laptop (2026-12-15, release build) the QR code decoded to the link, the link opened from Edge brought the running app forward, and started it when closed, with the code filled in; joining an HTTPS host with it worked; ⏳ not yet tried on a second physical computer |
| Pipelines: `after` (a job waits for earlier jobs and reads their results in `/nc/in/after/<id>.json`, `$NC_AFTER_<STEP>`), steps that pass objects, one request for a whole pipeline (`POST /v1/rooms/{id}/pipelines`, `ncompute pipeline FILE`), failure propagated as "Did not run: …" | ✅ control-plane integration tests; SDK tests; two-agent e2e `22-pipelines` (order, results, byte-exact object, failure propagation, next steps) |
| Experiment tracking (`ncompute.metric(..., step=)`, charts per trial, `ncompute metrics`) and early stopping of sweep trials (median stopping rule, `stop_early`) | ✅ unit tests (rule); control-plane integration test; two-agent e2e `23-metrics-early-stop` (the trials that do not learn stopped early, the others run on, every step recorded) |
| Service jobs: `spec.service {port ≥ 1024, share: me \| group}`; a local port on any computer of the group forwarded over the peer fabric (QUIC stream, tunnel channel) and relayed into the sandbox by `docker exec` (the program keeps no network); access checked by the computer that runs it with the group host (submitter or non-viewer member, device in the group and not removed), cached 30 s, and checked again every 31 s for open connections, which are cut when access ends; **Stop and keep files** collects outputs and result | ✅ relay test against real Docker (binary, half-close, not ready); control-plane integration test (access, removed computer refused, stop, sweep); two-agent e2e `24-services` (GET, 2 MiB byte-exact, POST, 8 parallel, close, stop → SUCCEEDED with its result). Forwarded ports listen on 127.0.0.1: other users of the same computer can reach them |
| Notebook on the group (`ncompute notebook`, app start gallery, VS Code): JupyterLab installed once for the group, for its submitter only, fresh 48-hex token, notebooks kept with **Stop and keep files** | ✅ SDK tests against a fake agent (spec, token, stop -o); e2e `26-notebook` passed on the GPU laptop with real readings (2026-12-13: token required, JupyterLab page, notebook saved, kernel over websocket as uid 65534, terminal, `ncompute stop -o`). Its first real run found two bugs, fixed with tests: the start script crashed on the sandbox's `HOME=/nonexistent`, and terminals answered 404 (the extension's switch-on file from `pip --target` was not on `JUPYTER_CONFIG_PATH`). `--gpu`: `torch.cuda.is_available()` True in the kernel on the RTX 3050 (CUDA 2.14.1-cu130 image). JupyterLab's first install per image takes about a minute and a half (see the package-environments row) |
| Shared AI model (`ncompute model`, app, VS Code): download step (Hugging Face API at a pinned commit, SHA-256 per file, resumable), published as object `model` and reused; OpenAI-compatible server (`/v1/chat/completions`, `/v1/completions`, streaming with usage, `/v1/models`) shared with the group; tokens/s metric | 🧪 download run for real (SmolLM2-135M, ~270 MB, pinned commit, checked, published) and SDK/desktop/extension tests for the requests; the `transformers` install for the group run for real; e2e `25-shared-model` ran end to end on the test laptop on CPU (download, install, `/v1/models`, chat, streaming with usage, 400, stop, second start from the group's copy with the same answer, tokens/s recorded), but with SIMULATED memory, power and CPU readings because other programs kept the laptop busy. ✅ 2026-12-13 on the GPU laptop with real readings: all 16 lines VERIFIED (tokens/s 15.9 and 18.9 on CPU). ✅ GPU path (`ncompute model --gpu`, Qwen2.5-0.5B-Instruct): loaded on `cuda`, chat through `ncompute open` HTTP 200, 27.25 tokens/s; its first run answered 500 until the CUDA image set `TORCH_DISABLE_NATIVE_JIT=1` (PyTorch 2.14 compiled a rotary-embedding op with Triton, which the sandbox cannot). An earlier run showed the download giving up when the network was not back after sleep: it now asks the hub again. 2026-12-14: the group's copy was deleted 1 h after its download even while a model server used it, so a second start could wait forever (object retention, fixed). 2026-12-15, after ADR-0033: first start with the install 135 s (was ~24 min), second start 37 s (was 234 s) |
| AI menu in the app (ADR-0034): **Chat** with a model of the group through the agent, without a local port (`POST /v1/jobs/{id}/service/chat`), place in line, Stop frees the model, conversations kept on this computer only; **Models**: running ones with their memory and speed, start with memory worked out from the model's size, the group's copies (kept 7 days after their last use) and their removal (`GET /v1/rooms/{id}/models`); **Train**: PyTorch starters and their runs | ✅ 2026-12-15, GPU laptop, real readings, SmolLM2-135M on the processor: two-agent e2e `25-shared-model` (chat from the other agent with no port open, a stopped answer frees the model, two questions at once, copy kept and removed) exit 0, `24-services` and `26-notebook` 10 of 10; control-plane integration test; unit tests in the agent, app, SDK and extension; the three pages clicked through in a browser against a real group, at 560 to 1920 px. ✅ same day, Chat and Models in the real app window with Qwen2.5-0.5B-Instruct, on the processor (ready after 11 s on the second start) and on the RTX 3050 (27 tokens/s, 1.4 GB of the card used). ⏳ not yet: Train in the app window, models of 1.5B and more |
| Teaching a ready model from a member's examples (ADR-0036; **AI → Train → Teach a model**, `ncompute teach`): CSV, JSONL, JSON or text; LoRA in half precision, the model in 4 bits on small cards; questions kept aside to check with; checkpoints; what was learned is kept until removed, on two computers; chat with it by its name | ✅ 2026-12-17, GPU laptop, real readings: two-agent e2e `31-teach-a-model` on the processor (SmolLM2-135M) and on the RTX 3050 (Qwen2.5-0.5B, 80 s for 16 examples); clicked through in a browser against a real agent, from choosing a file to chatting; Qwen2.5-1.5B taught and served within 2 GB of the card; interrupted at a checkpoint and continued (the program alone). Taught again it is the same byte for byte (2026-12-26, unit tests on the processor, not yet on a card). ⏳ Not yet: in the app window itself, on the other laptops' cards, a model of 3 billion with its real numbers. |
| One teaching on several computers at once (ADR-0037; **Several at once**, **Add a computer**, `ncompute teach --computers N`, `ncompute assist JOB`): every step is shared in proportion to speed; helpers join and leave at any time; the training moves to another computer with its helpers following | ✅ 2026-12-17, GPU laptop: two-agent e2e `32-teach-on-two-computers` on the processor and on the graphics card, with a helper stopped, brought back, and the training moved; clicked through in a browser against a real agent; 1,200 ordinary examples learned as well by 3 computers as by 1 (SIMULATED on one card). ⏳ The speed on real laptops over Wi-Fi: not measured, the others were not online |
| `torch.compile` in jobs with the PyTorch CUDA image (ADR-0037), used by itself for teachings of more than 6 minutes | ✅ 2026-12-17, real sandboxed job on the RTX 3050: steps 1.3 times as fast, 51 s to build. The image with the compiler's driver comes with 0.6.0 |
| VS Code extension (`apps/vscode`): run the open script or a folder, Jobs view with log, result, output files, cancel, services (open, copy address, stop), notebook and shared model | ✅ unit tests (file collection, entry, settings identical to `ncompute run` and `ncompute model`, agent client); packaged with `npm run package` (33 KB `.vsix`); ✅ 2026-12-17: the integration test in a real VS Code (`test/integration/run.mjs`), all 9 lines VERIFIED |
| Large shared objects read at disk speed: from 16 MiB on, unpacked once per computer onto the engine's disk, whose Linux keeps them in memory while there is room (ADR-0035) | ✅ 2026-12-15, GPU laptop, e2e `17-objects`: a 64 MiB object memory-mapped at 3,001 MB/s by the first job and 3,897 MB/s by the second (before, through the Windows share: 8 MB/s). A separate memory tier was measured and left out: it would gain almost nothing |
| Byte-range reads of an object that is not on the computer | ⏳ objects are fetched whole before the job starts |
| The app on macOS and Linux | ❌ Linux computers join as workers without the app ([linux-worker.md](runbooks/linux-worker.md)), and CI compiles the app on Linux, but the engine, the group host's database and updates are built for Windows only. macOS needs a Mac to build and test on and an Apple developer account to sign |
| Transparent remote RAM / VRAM pooling | ❌ by design: remote memory is a slower tier, not local RAM |
| Arbitrary process migration | ❌ by design: cooperative checkpoints only; CRIU stays experimental on Linux |

## Platform notes

- **Running several agents on one computer** (for testing) works: each gets its own `--data-dir`, `--api-port` and
  `--quic-bind`. Each agent reports the same physical hardware, so room-wide aggregates count that hardware once per
  agent. That is expected for single-machine tests and not a bug.
- **QUIC bind:** the default `0.0.0.0:47620/udp` needs an inbound firewall rule. The per-user installer cannot add one
  (no administrator rights), so Windows asks once whether `nc-agent` may use private networks. Loopback binds (`127.0.0.1:…`) never prompt.

- **Windows 11 Home** has no Hyper-V Manager or Windows Sandbox. Workloads run in containers inside the WSL2 utility
  VM, which is a hypervisor boundary from the Windows host (ADR-0004): in the Ncompute engine the app installs
  (ADR-0017), or in Docker Desktop during development.
- **Windows CPU temperature** comes from ACPI thermal zones (e.g. `TZ01`), at medium confidence.
- **Laptops on battery:** by default the owner policy does not share on battery. Below the minimum battery level,
  power health is CRITICAL.
