# Hardening results — 2026-11-22

Environment: Device A (see [phase-1.md](phase-1.md)), Windows 11 Home, Docker Desktop (WSL2), **on battery** (power
subsystem WARM throughout). Control plane and two agents (`agent-a`, `agent-b`) on the same laptop over pinned-mTLS
QUIC on loopback, started by `scripts/e2e-up.ps1` (debug builds, fresh `nc_e2e` database, leases L = 15 s, grace
5 s). Loopback means transfer times exclude WAN latency.

## Destination pre-warming (`05`, `06`, `09`)

PyTorch training job (`tests/e2e/train.py`, `ncompute/worker-pytorch:2.5-cpu`) migrated A → B at ~30% progress.

| Run | Pre-warm (`DEST_PREPARING`, source still running) | Checkpoint | Transfer | Restore (checkpoint → verified) | **Interruption** (pause → resume) | Result |
|---|---|---|---|---|---|---|
| `05` (replica already on B, 0 B moved) | 5.2 s | 189 ms | 0 B, 1 ms | 93 ms | **681 ms** | bitwise identical, resumed at step 203 |
| `05` (second run) | — | — | 0 B | — | **806 ms** | bitwise identical, resumed at step 204 |
| `05` (third run, mains power) | — | — | 0 B | — | **648 ms** | bitwise identical, resumed at step 203 |
| `10` (automatic, rebalancer) | — | — | 0 B | 69 ms | **555 ms** | bitwise identical, resumed at step 178 |
| `06` (`replicas: 1`, transfer during migration) | 5.4 s | 178 ms | 36,514 B in 50 ms | 137 ms | **609 ms** | bitwise identical, resumed at step 203 |
| Before pre-warming ([phase-7-8.md](phase-7-8.md)) | — | 161–186 ms | 19–22 ms | 5,177–5,880 ms | 5.8–6.5 s | bitwise identical |

The container start, Python and PyTorch import and model construction (≈ 5 s here) now happen while the source keeps
computing; the pause covers only checkpoint, transfer, verification, load and hand-over.

`09` (destination owner disables sharing right after the request): the destination was stopped while pre-warming,
the migration went `DEST_PREPARING → FAILED → ROLLED_BACK`, and the source **never paused** (before: it paused,
then resumed). Bitwise identical to the reference.

The first attempt of `05` with worker images built before this change exposed a compatibility gap: the old SDK in the
image did not wait in `restore()`, so the held destination began training from step 0 (it could not commit
anything). Images now declare support with the label `com.ncompute.prewarm=1`; for images without it the
destination declines pre-warming and the migration runs cold.

## Partition of one worker (`13`)

B reaches the control plane only through a TCP proxy, cut for 40 s while B runs a job and the control plane stays up.

| Event | Time after the cut |
|---|---|
| B's container (epoch 1) stopped by B itself (local lease deadline, L − 5 s margin) | **10.7 s** |
| A's container (epoch 2) started after lease expiry + grace + placement | **21.6 s** |

Gap with no writer: 10.9 s. Executions `e1@agent-b: LOST`, `e2@agent-a: SUCCEEDED`; result reported under epoch 2.

## Control-plane restart during a migration (`14`)

Control plane killed 2 s into a migration (destination pre-warming) and restarted 4 s later. The migration completed
(`… DEST_PREPARING → CHECKPOINTING → … → COMPLETED`), result bitwise identical. Interruption 2,645 ms: the pre-warm
acknowledgement and the following steps waited for the control plane to come back. Before the ack-retry fix, an
acknowledgement lost in the outage left the migration waiting for its 3-minute timeout and rollback.

## Egress filtering (`nc-executor` test against Docker Desktop)

Workload with network allowed, allow-list `pypi.org`, `*.pythonhosted.org`:

| Attempt from inside the sandbox | Outcome |
|---|---|
| TCP to 1.1.1.1:443, 8.8.8.8:53 directly | refused (no route: internal network) |
| DNS resolution of `pypi.org` | fails (no resolver outside) |
| `CONNECT 169.254.169.254:80` (cloud metadata) | 403 non-public address |
| `CONNECT 192.168.1.1:443` (home router) | 403 non-public address |
| `CONNECT localhost:443` | 403 (resolves to 127.0.0.1) |
| `CONNECT example.com:443` (not on the list) | 403 not on the allow-list |
| `CONNECT pypi.org:22` | 403 port not allowed |
| `CONNECT pypi.org:443` | **200 Connection established** |

## Transfers (`nc-transfer` tests, debug build, loopback)

- **Upload cap:** a holder capped at 40 Mbit/s delivered a 4 MiB checkpoint no faster than the cap allows, and a
  4 MiB link probe from it measured under 50 Mbit/s (the cap plus a 100 ms burst allowance).
- **Interrupted transfer:** a 12 MiB fetch from a capped holder cut after 1.2 s; the second fetch found the chunks
  stored before the cut, fetched only the rest, and the restored file was byte-identical.

## Not measured here

- Hole punching and relay → direct upgrade across real NATs, and every WAN number: need Device B on another network.
- (Measured on 2026-11-23, on mains power) automatic migration `10` with pre-warming: the rebalancer moved the job
  after SIMULATED throttling, restore 69 ms, **interruption 555 ms**, resumed at step 178, bitwise identical. On
  battery this scenario cannot run: no device reports HEALTHY, a precondition of performance moves.
