# System tests (multi-agent, real Docker, real control plane)

These scripts drive real processes through the same local agent API the desktop app uses. They produced the
results in `docs/benchmarks/phase-3-4.md`, `phase-7-8.md`, `phase-10-11.md` and `hardening.md`. They run on one
machine with 2–3 agents (separate identities, data dirs, accounts and ports) and need Docker plus the images.
They never touch the real agent's data directory.

## Setup

```powershell
docker compose -f deploy/compose/dev.yml up -d postgres
docker build -f deploy/docker/worker-python/Dockerfile  -t ncompute/worker-python:3.12-cpu .
docker build -f deploy/docker/worker-pytorch/Dockerfile -t ncompute/worker-pytorch:2.5-cpu .
docker build -f deploy/docker/worker-node/Dockerfile    -t ncompute/worker-node:26 .          # JavaScript jobs
docker build -f deploy/docker/egress-proxy/Dockerfile   -t ncompute/egress-proxy:1 .        # jobs with network access
docker build -f deploy/docker/worker-pytorch-cuda/Dockerfile -t ncompute/worker-pytorch:2.5-cu121 .  # GPU scenario 16 (~8 GB)

. .\scripts\dev-env.ps1; .\scripts\e2e-up.ps1      # Linux/macOS: scripts/e2e-up.sh
node tests\e2e\run-all.mjs                        # all scenarios, or one: node tests\e2e\05-migration.mjs
.\scripts\e2e-up.ps1 -Down                         # stop
```

`e2e-up` builds the binaries, creates a fresh `nc_e2e` database, starts the control plane (15 s leases, 5 s
grace) and agents A (`agent-a`) and B (`agent-b`), both with fault injection enabled, under `C:\dev\ncompute-e2e`
(`/tmp/ncompute-e2e`), then runs `00-setup.mjs`: one account each, a room `e2e` with both devices shared.
`run-all.mjs` passes the reference result of `05` to the scenarios that compare against it, restarts the
control plane with rebalancer flags for `10`, and prints a summary (`NC_E2E_ONLY=05,13`, `NC_E2E_SKIP=10`).
The same runs nightly in CI (`.github/workflows/nightly-e2e.yml`).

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
| `16-gpu-migration.mjs` | Phase 6: PyTorch training on the GPU (`TRAIN_DEVICE=cuda`, `worker-pytorch:2.5-cu121`), migrated mid-run; bitwise identical to an uninterrupted GPU run. Needs an NVIDIA GPU; `run-all` runs it with `NC_E2E_GPU=1` |
| `17-objects.mjs` | Phase 12: two partitions on different agents publish 4 MiB objects; the reduce stage receives both (one over the network), read-only, byte-identical |
| `18-workspace-jobs.mjs` | 0.4.0 jobs through the live group: Bash and Node.js scripts (results recomputed locally, non-root, Node.js 26); a Node.js sweep limited to B (`only_devices`) with every trial on B and its own parameters; a Bash batch over CSV rows where two rows fail, then a rerun of only those rows; a Python sweep rerun of its failed trial and a rerun of that rerun (trial numbers stay on the full grid); Python `@ncompute.remote` through A's local API limited to B by name, with `.map` and a raised exception named in `RemoteError`. Needs `ncompute/worker-node:26` and Python 3.10+ (`NC_E2E_PYTHON`) |

`<digest,loss>` is the reference result printed by `05-migration.mjs`.

Environment overrides: `NC_E2E_ROOT`, `NC_E2E_A_DIR`, `NC_E2E_B_DIR`, `NC_E2E_C_DIR`, `NC_E2E_B_NAME` (device
name of B, default `agent-b`), `NC_E2E_CP_BIN`, `NC_E2E_CP_LOG`, `NC_E2E_CP_ARGS` (add `--tls-dir <dir>` for an
HTTPS control plane), `NC_DATABASE_URL`, `NC_E2E_SCENARIO_TIMEOUT_S` (default 1200: a scenario still
running after that is stopped and counted as failed), `NC_E2E_STEADY_CPU_C` (a machine without CPU thermal
sensors, such as a CI VM: the test agents report this steady temperature, labelled SIMULATED, because an
agent that cannot read its CPU's heat takes only checkpointable or short work; the nightly sets 55). B can run on the Ncompute engine (`nc-agent --engine ncompute`, see
`docs/benchmarks/engine.md`). Scenario `10` needs both agents HEALTHY: a laptop on battery
reports power WARM, so run it plugged in (or skip it).

### First desktop job on Windows

With WSL enabled and the desktop bundle resources staged, run `cargo build -p nc-agent -p nc-control-plane` and
`node tests/e2e/desktop-first-job.mjs`. It creates an isolated WSL distro and desktop host, checks that Python is
ready before connecting to any group, turns on sharing, and verifies a job result on the only computer in the group.
The test simulates AC power and removes its temporary distro afterward. TCP 47700 must be free.
Set `NC_DESKTOP_TEST_INSTALL_DIR` to the path of an installed or extracted Windows bundle to test its binaries and resources.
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
