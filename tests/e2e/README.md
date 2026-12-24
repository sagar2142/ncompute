# System tests (multi-agent, real Docker, real control plane)

Scenarios still to be run before the next release, and on which machine: [`docs/runbooks/verify-before-release.md`](../../docs/runbooks/verify-before-release.md).

These scripts drive real processes through the same local agent API the desktop app uses. They produced the
results in `docs/benchmarks/phase-3-4.md`, `phase-7-8.md`, `phase-10-11.md` and `hardening.md`. They run on one
machine with 2–3 agents (separate identities, data dirs, accounts and ports) and need Docker plus the images.
They never touch the real agent's data directory.

## Setup

```powershell
docker compose -f deploy/compose/dev.yml up -d postgres
docker build -f deploy/docker/worker-python/Dockerfile  -t ncompute/worker-python:3.12-cpu .
docker build -f deploy/docker/worker-pytorch/Dockerfile -t ncompute/worker-pytorch:2.14.1-cpu .
docker build -f deploy/docker/worker-node/Dockerfile    -t ncompute/worker-node:26 .          # JavaScript jobs
docker build -f deploy/docker/egress-proxy/Dockerfile   -t ncompute/egress-proxy:1 .        # jobs with network access
.\scripts\build-ai-runtime.ps1                     # GPU scenarios (~9 GB)

. .\scripts\dev-env.ps1; .\scripts\e2e-up.ps1      # Linux/macOS: scripts/e2e-up.sh
node tests\e2e\run-all.mjs                        # all scenarios, or one: node tests\e2e\05-migration.mjs
.\scripts\e2e-up.ps1 -Down                         # stop
```

`e2e-up` builds the binaries, creates a fresh `nc_e2e` database, starts the control plane (15 s leases, 5 s
grace) and agents A (`agent-a`) and B (`agent-b`), both with fault injection enabled, under `C:\dev\ncompute-e2e`
(`/tmp/ncompute-e2e`), then runs `00-setup.mjs`: one account each, a room `e2e` with both devices shared.
To run beside a group hosted on the same computer (`lan-host.ps1`), give it other ports:
`e2e-up.ps1 -CpPort 47710 -AgentAPort 47614`, and set `NC_E2E_CP_URL=http://127.0.0.1:47710` in the shell that
runs the scenarios. It stops only programs from `target\debug`; the group from `target\release` goes on.
`run-all.mjs` passes the reference result of `05` to the scenarios that compare against it, restarts the
control plane with rebalancer flags for `10`, and prints a summary (`NC_E2E_ONLY=05,13`, `NC_E2E_SKIP=10`).
`scripts/check.ps1 -System` does all of this after the other checks. On GitHub the same runs on demand only
(`.github/workflows/nightly-e2e.yml`): every night took more minutes than a private repository gets.

| Script | Verifies |
|---|---|
| `01-remote-run.mjs` | REMOTE placement, sandboxed run, result checked against local recomputation, scheduler explanation |
| `02-device-failure.mjs` | agent killed mid-job → orphan self-stops at the lease deadline → re-grant at a new epoch, no overlap |
| `03-revocation-cancel-pressure.mjs` | owner revocation, user cancellation, memory pressure (SIMULATED) re-routing |
| `04-control-plane-outage.mjs` | 5 s outage harmless; 25 s outage → self-fencing → recovery |
| `05-migration.mjs` | PyTorch run migrated mid-training; **bitwise identical** to an uninterrupted reference |
| `06-migration-ondemand.mjs <digest,loss>` | same, with `replicas: 1` so the transfer happens during the migration |
| `07-failure-recovery-from-checkpoint.mjs <digest,loss>` | worker killed; resume from the checkpoint replica |
| `08-failover-fresh-device.mjs <digest,loss>` | a fresh device C (started by the scenario, its own account, invited into the room) runs a training job and dies: it is not re-granted the job, which resumes from a replica on A or B; C then leaves the room |
| `09-migration-rollback.mjs <digest,loss>` | destination refuses mid-migration → rollback, no progress lost |
| `10-auto-migration.mjs [<digest,loss>]` | SIMULATED sustained CPU throttling on A → the **rebalancer** migrates the job to B unasked; bitwise identical. Needs the control plane started with `--rebalance-interval-s 3 --throttle-sustain-s 15 --migration-budget-min-per-hour 10` (the default budget, 1 per hour for a single running job, holds a second run within the hour: "hourly automatic-migration budget used up") and agent A with `--enable-fault-injection` |
| `11-drain.mjs <digest,loss> [a or b]` | a) owner revocation on A with no periodic checkpoints → final checkpoint in the 10 s window, resumes on B from it (not zero); b) SIMULATED CRITICAL on A → final checkpoint (last one measured < 5 s), resumes later than the periodic checkpoint. Both bitwise identical. Agent A needs `--enable-fault-injection` |
| `12-links.mjs` | every sharing agent probes its peers; measured links (RTT, jitter, loss, throughput) reach the control plane through heartbeats |
| `13-partition.mjs` | B reaches the control plane through a TCP proxy that is cut for 40 s while the control plane stays up: B stops its workload at its local lease deadline **before** the job is re-granted to A (no two writers); the job finishes under epoch 2 |
| `14-cp-restart-migration.mjs <digest,loss>` | the control plane is killed 2 s into a migration and restarted 4 s later: the migration completes (durable commands, ack retries); bitwise identical |
| `15-distributed-map.mjs` | Phase 5: Σx² split into 4 partitions over both agents plus a reduce stage; exact closed-form total, every element once, partitions in parallel |
| `16-gpu-migration.mjs` | Phase 6: PyTorch training on the GPU (`TRAIN_DEVICE=cuda`, `worker-pytorch:2.14.1-cu130`), migrated mid-run; bitwise identical to an uninterrupted GPU run. Then the release CUDA runtime (`worker-pytorch:2.14.1-cu130`, from `scripts/build-ai-runtime.ps1`) runs an eager outer product on the GPU in the sandbox, the op of rotary embeddings that PyTorch 2.14 would otherwise compile with Triton. Needs an NVIDIA GPU; `run-all` runs it with `NC_E2E_GPU=1` |
| `17-objects.mjs` | Phase 12: two partitions on different agents publish 4 MiB objects; the reduce stage receives both (one over the network), read-only, byte-identical. Then a 64 MiB object read by two jobs on the same computer: from the engine's disk (ADR-0035), memory-mapped, faster than the share of the owner's folder could be, the second time without another copy. Last, a job that keeps its files to its own user (mode 0600, as safetensors writes them): its checkpoint, output file and object are kept, another job reads the object, and A deletes the jobs' folders |
| `18-workspace-jobs.mjs` | 0.4.0 jobs through the live group: Bash and Node.js scripts (results recomputed locally, non-root, Node.js 26); a Node.js sweep limited to B (`only_devices`) with every trial on B and its own parameters; a Bash batch over CSV rows where two rows fail, then a rerun of only those rows; a Python sweep rerun of its failed trial and a rerun of that rerun (trial numbers stay on the full grid); Python `@ncompute.remote` through A's local API limited to B by name, with `.map` and a raised exception named in `RemoteError`. Needs `ncompute/worker-node:26` and Python 3.10+ (`NC_E2E_PYTHON`) |
| `19-cli-notebook.mjs` | the `ncompute` command on a project folder kept on B (a module and a data file of the folder, script arguments after `--`, printed lines, result, an output file saved with `-o`), on a Node.js and a Bash script; `jobs`, `logs last`, `result <short id>`, `show`; a script that raises (exit 1, exception named); `%%ncompute` notebook cells in a real IPython shell when IPython is installed (`--in`/`--out` variables, the last line's value, a raising cell reported with its own line). Needs Python 3.10+ (`NC_E2E_PYTHON`) |
| `20-fair-share.mjs [<digest,loss>]` | fair sharing (ADR-0028): a low-priority PyTorch job takes 1.5 of B's 2 shared cores; a normal job that can run only on B waits, says "Making room on agent-b", and the low job is checkpointed, fenced and put back in the queue; the normal job runs on B, then the low job resumes from its checkpoint (not zero, no retry used up) and ends bitwise identical. Needs the control plane started with `--preempt-after-s 5 --preempt-min-run-s 10` (`run-all` does) |
| `21-packages.mjs` | package environments (ADR-0029): A allows package installs, B does not. A Python job on B lists `tabulate==0.9.0`: an installing job runs once, on A (pip through A's egress proxy, PyPI only), the job waits and says so, then runs on B with the environment fetched from A, read-only at `/nc/in/env`; the same list written differently reuses it on A without a second install; a Node.js job on B uses `ms@2.1.3` through `import` and `require` (npm fetched by the installing job, SHA-512 checked); a package that does not exist fails the job with the reason. Needs Internet access from Docker (pypi.org, files.pythonhosted.org, registry.npmjs.org). `annoy`, which comes only as C++ source, is compiled on A with a compiler fetched from PyPI; B uses it and gets the right neighbours; only the package is published |
| `22-pipelines.mjs` | pipelines: one request submits five steps that name each other (prep → train → report; broken → never). train starts only after prep ended, reads prep's result from `/nc/in/after/<id>.json` (`$NC_AFTER_PREP`) and prep's 1 MiB object byte-exact; report reads train's result; broken exits non-zero, so never fails without any execution ("Did not run: …"); prep lists train as its next step |
| `23-metrics-early-stop.mjs` | experiment tracking and early stopping: a sweep of four trials (`lr` 0.3 or 0 × two seeds) records `loss` every second (`ncompute.metric`); with `stop_early` (median stopping rule from step 3) the two trials with `lr=0` are stopped before their last step as "Stopped early: …" while the others run on and succeed; the sweep succeeds; every trial's curve comes back from `/v1/jobs/{id}/metrics` |
| `24-services.mjs` | service jobs: A submits a small web server (`service: {port: 8080, share: "me"}`) pinned to B and forwards a local port to it (`POST /v1/jobs/{id}/service/open`); A's agent carries each connection over the peer network (tunnel channel) and B's agent relays it into the sandbox. A GET, a 2 MiB body (byte-exact), a 512 KiB POST and 8 parallel requests all go through; the forward is listed with its connection count; closing it frees the port; "Stop and keep files" (`POST /v1/jobs/{id}/stop`) ends the job SUCCEEDED with the result it wrote on SIGTERM. Closing the forward cuts a connection that is still open. B, which runs the service but may not use it, cannot open it, and sees the value of `SERVICE_PASSWORD` in its settings as "(hidden)" |
| `25-shared-model.mjs` | shared AI model as `ncompute model` starts it (`NC_E2E_MODEL`, default `HuggingFaceTB/SmolLM2-135M-Instruct`; needs Internet access, ~300 MB on the first run): the download step fetches it at a pinned commit (SHA-256 checked) and publishes object `model`; A installs the transformers environment once; the server runs on A. B (another account of the group) forwards a port and calls the OpenAI-compatible API: `/v1/models`, a chat completion, the same streamed (SSE, with usage), a bad request (400); A sees tokens/s per request (`/v1/jobs/{id}/metrics`). Stopped and started again: the group's copy is reused, no second download, same answer at temperature 0. Chat as the app does it, through B's agent with no port open: an answer, an answer stopped in the middle (the model is free at once), and two questions at once (the second sees its place in line). The group's list of models while it starts and runs; a copy in use cannot be removed, and the copies are removed at the end |
| `26-notebook.mjs` | notebook as `ncompute notebook` starts it (needs Internet access for JupyterLab's install): the server refuses requests without the notebook's token and answers with it; JupyterLab's page loads; a notebook file is saved; a kernel runs code over Jupyter's websocket protocol as the unprivileged sandbox user; a terminal opens; `ncompute stop ID -o DIR` saves the notebook into DIR and the job succeeds |
| `27-health-stop-comes-back.mjs` | a job pinned to A is running when A turns CRITICAL (SIMULATED CPU temperature): A stops it and hands it back; once A cooled down, the job runs on A again and finishes. A stop for a passing reason (health, lowered sharing limits) must not exclude the computer from the job for good |
| `28-training-rounds.mjs` | one PyTorch model trained by A and B in 3 rounds with the app's own starter: both train in every round, the loss falls every round, and the second round goes on from the averaged model. Both agents use the same card in turns on one machine. Needs an NVIDIA GPU and `worker-pytorch:2.14.1-cu130` (`NC_E2E_GPU=1`) |
| `29-images-from-a-peer.mjs` | a computer that just joined, with an empty engine of its own (a WSL system made for this scenario and removed after it), gets the Python, Node.js and egress-proxy images from A and B, checked against `images.lock.json`; a Node.js job pinned to it runs; the senders leave no temporary files. Needs Windows, WSL and the app's engine (`scripts/build-engine.ps1`); about 1 GB of free disk space |
| `30-images-from-the-release-page.mjs` | a computer alone in its group, with an empty engine of its own: a Node.js job waits and names the missing environment; the owner's download (a server of this scenario stands in for the release page) breaks off half way, goes on from there, is checked and loaded, and the waiting job runs at its first start; another file is refused, the Python environment is imported from its file. Needs what `29` needs |
| `31-teach-a-model.mjs` | a model taught from a table of 16 questions and answers with `ncompute teach` (`NC_E2E_MODEL`, default `HuggingFaceTB/SmolLM2-135M-Instruct`, on the processor; on the card with `NC_E2E_GPU=1`; needs Internet access): the group's list shows it while it trains; the loss falls on what it practised and on the questions kept aside; its curves are recorded; what it learned is copied to a second computer; started by its name it answers the other member's chat with what it was taught, and other questions without it; it is not removed while it runs, and then it is |
| `32-teach-on-two-computers.mjs` | the same training on A and B at once (`ncompute teach --computers 2`): the helper runs on the other computer, joins and does its share of every step; stopped in the middle, the training goes on without it, and `ncompute assist` brings one back; the model learns as well; both jobs end together. With `NC_E2E_MOVE=1` the training's computer also stops sharing on the way: the helper gives its computer back and the training goes on there from its checkpoint. `NC_E2E_GPU=1` uses the card, which both share on one machine |

`<digest,loss>` is the reference result printed by `05-migration.mjs`.

Environment overrides: `NC_E2E_ROOT`, `NC_E2E_A_DIR`, `NC_E2E_B_DIR`, `NC_E2E_C_DIR`, `NC_E2E_B_NAME` (device
name of B, default `agent-b`), `NC_E2E_CP_BIN`, `NC_E2E_CP_LOG`, `NC_E2E_CP_ARGS` (add `--tls-dir <dir>` for an
HTTPS control plane), `NC_DATABASE_URL`, `NC_E2E_SCENARIO_TIMEOUT_S` (default 1200: a scenario still
running after that is stopped and counted as failed; `25`, `26`, `31` and `32` get at least 2400, because a fresh
group downloads and installs their packages first), `NC_E2E_STEADY_CPU_C` (a machine without CPU thermal
sensors, such as a CI VM: the test agents report this steady temperature, labelled SIMULATED, because an
agent that cannot read its CPU's heat takes only checkpointable or short work; the nightly sets 55). `NC_E2E_STEADY_MEMORY_GIB` (a test machine whose other programs keep memory nearly full: the test agents report that much memory free, labelled SIMULATED, so their health admits long jobs such as `25` and `26`; the containers' memory limits still hold). B can run on the Ncompute engine (`nc-agent --engine ncompute`, see
`docs/benchmarks/engine.md`). Scenario `10` needs both agents HEALTHY: a laptop on battery
reports power WARM, so run it plugged in (or skip it).

### First desktop job on Windows

With WSL enabled and the desktop bundle resources staged, run `cargo build -p nc-agent -p nc-control-plane` and
`node tests/e2e/desktop-first-job.mjs`. It creates an isolated WSL distro and desktop host, checks that Python is
ready before connecting to any group, turns on sharing, and verifies a job result on the only computer in the group.
The test simulates AC power and removes its temporary distro afterward. TCP 47700 must be free.
Set `NC_DESKTOP_TEST_INSTALL_DIR` to the path of an installed or extracted Windows bundle to test its binaries and resources.
`target\release` works too after `npx tauri build --no-bundle --config src-tauri/tauri.bundle.json` in
`apps/desktop` and `cargo build --release -p nc-agent -p nc-control-plane`: the only check of the release build
when the installer cannot be built. `run-all.mjs` does not run this test: run it before a release.
Set `NC_DESKTOP_TEST_ADVANCED=1` to also exercise built-in jobs, chunk reuse, a scheduled two-step workflow, a guest join, and encrypted group restore into a fresh agent.

### Relay (NAT traversal) on one machine

```powershell
$env:NC_RELAY_SECRET = "<random, ≥ 16 bytes>"
.\target\debug\nc-relay.exe --bind 127.0.0.1:3478
.\target\debug\nc-control-plane.exe --lease-ttl-s 15 --lease-grace-s 5 --relay-addr 127.0.0.1:3478
.\target\debug\nc-agent.exe --quic-bind 127.0.0.1:47620 --force-relay
.\target\debug\nc-agent.exe --data-dir … --api-port 47611 --quic-bind 127.0.0.1:47621 --device-name agent-b --force-relay
```

Then `EXPECT_RELAY=1 node 12-links.mjs` (every link relayed) and `06-migration-ondemand.mjs` (migration over the
relay). `--force-relay` is a test flag: agents skip direct candidates.

The test owners allow work **on battery only at ≥ 40% charge**. Restore your own device's sharing policy
afterwards (Resource sharing page).
