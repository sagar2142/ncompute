# System tests (multi-agent, real Docker, real control plane)

These scripts drive real processes through the same local agent API the desktop app uses. They produced the
results in `docs/benchmarks/phase-3-4.md` and `phase-7-8.md`. They run on one machine with 2–3 agents
(separate identities, data dirs, accounts and ports) and need Docker plus the worker images.

## Setup

```powershell
docker compose -f deploy/compose/dev.yml up -d postgres
docker build -f deploy/docker/worker-python/Dockerfile  -t ncompute/worker-python:3.12-cpu .
docker build -f deploy/docker/worker-pytorch/Dockerfile -t ncompute/worker-pytorch:2.5-cpu .
cargo build -p nc-control-plane -p nc-agent

$env:NC_DATABASE_URL = "postgres://ncompute:ncompute@127.0.0.1:55432/ncompute"
.\target\debug\nc-control-plane.exe --lease-ttl-s 15 --lease-grace-s 5          # short leases for tests
.\target\debug\nc-agent.exe --quic-bind 127.0.0.1:47620 --enable-fault-injection  # agent A (default data dir)
.\target\debug\nc-agent.exe --data-dir C:\dev\ncompute-e2e\agent-b --api-port 47611 --quic-bind 127.0.0.1:47621 --device-name agent-b
```

Sign agent A in as the room owner and agent B as a second account. Join B to A's room and share both devices
(the Compute rooms page, or the API as in `01-remote-run.mjs`).

| Script | Verifies |
|---|---|
| `01-remote-run.mjs` | REMOTE placement, sandboxed run, result checked against local recomputation, scheduler explanation |
| `02-device-failure.mjs` | agent killed mid-job → orphan self-stops at the lease deadline → re-grant at a new epoch, no overlap |
| `03-revocation-cancel-pressure.mjs` | owner revocation, user cancellation, memory pressure (SIMULATED) re-routing |
| `04-control-plane-outage.mjs` | 5 s outage harmless; 25 s outage → self-fencing → recovery |
| `05-migration.mjs` | PyTorch run migrated mid-training; **bitwise identical** to an uninterrupted reference |
| `06-migration-ondemand.mjs <digest,loss>` | same, with `replicas: 1` so the transfer happens during the migration |
| `07-failure-recovery-from-checkpoint.mjs <digest,loss>` | worker killed; resume from the checkpoint replica |
| `08-failover-fresh-device.mjs <digest,loss>` | dead device is not re-granted; resume from replica (needs agent C, `NC_E2E_C_DIR`) |
| `09-migration-rollback.mjs <digest,loss>` | destination refuses mid-migration → rollback, no progress lost |
| `10-auto-migration.mjs [<digest,loss>]` | SIMULATED sustained CPU throttling on A → the **rebalancer** migrates the job to B unasked; bitwise identical. Needs the control plane started with `--rebalance-interval-s 3 --throttle-sustain-s 15 --migration-budget-min-per-hour 10` (the default budget, 1 per hour for a single running job, holds a second run within the hour: "hourly automatic-migration budget used up") and agent A with `--enable-fault-injection` |
| `11-drain.mjs <digest,loss> [a or b]` | a) owner revocation on A with no periodic checkpoints → final checkpoint in the 10 s window, resumes on B from it (not zero); b) SIMULATED CRITICAL on A → final checkpoint (last one measured < 5 s), resumes later than the periodic checkpoint. Both bitwise identical. Agent A needs `--enable-fault-injection` |
| `12-links.mjs` | every sharing agent probes its peers; measured links (RTT, jitter, loss, throughput) reach the control plane through heartbeats |

`<digest,loss>` is the reference result printed by `05-migration.mjs`.

Environment overrides: `NC_E2E_A_DIR`, `NC_E2E_B_DIR`, `NC_E2E_C_DIR`, `NC_E2E_CP_BIN`, `NC_E2E_CP_LOG`.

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
