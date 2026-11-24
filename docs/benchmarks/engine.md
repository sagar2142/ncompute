# Benchmarks: the app on its own (ADR-0017, ADR-0018)

Environment: Device A (see [phase-1.md](phase-1.md)), Windows 11 Home, WSL 2.2.4 (kernel 5.15.153), RTX 3050
Laptop GPU, **on battery** for most runs, release builds. "Friend" = a second agent on the same laptop using the
Ncompute engine (its own distro, data folder and ports), joined with a join code; agent A uses Docker Desktop
29.5.3. Everything crosses loopback/Hyper-V networking, not Wi-Fi: transfer speeds are upper bounds for a LAN.

## Engine

| Measurement | Result |
|---|---|
| Engine bundle (`engine-rootfs.tar.gz`) | 92.1 MB (Debian 12 slim, Moby 29.9.3, containerd, runc, NVIDIA CTK 1.17.8) |
| First install + start (import, TLS, dockerd, API reachable) | 4.6–5.0 s (`nc-engine` test), 8 s from agent start in the friend agent |
| API without a client certificate | refused (`tlsv13 alert certificate required`) |
| Load `worker-python` (45 MB archive) over the TLS API | 2.5–3.2 s |
| Load `worker-pytorch:2.5-cu121` (2.8 GB archive) | 88 s |
| Hardened job inside the engine | uid 65534, read-only root, no network, `/mnt/c` absent, output visible in the Windows job folder |
| GPU job inside the engine (CDI) | `torch.cuda.is_available()`, 1 device (RTX 3050), 1024² matmul finite |

## Job images from a peer (friend ← agent A, pinned by id)

| Image | On the wire | Transfer | Check + load | Note |
|---|---|---|---|---|
| worker-python | 43 MB | ≈ 3 s | ≈ 3 s | |
| worker-pytorch:2.5-cpu | 238 MB | 2.8 s | 14 s | |
| egress-proxy | 5 MB | 82 ms | 1 s | shares base layers with worker-python: chunks already present were not sent |
| worker-pytorch:2.5-cu121 | 2.92 GB | 42.4 s (≈ 69 MB/s) | 122 s | the holder first exported it (`docker save` + CAS ingest): ≈ 2.5 min |

## Joining and running

| Measurement | Result |
|---|---|
| `POST /v1/onboard/join` (decode, account, room, policy, share) | 0.1 s |
| Control plane HTTPS with a pinned key; impostor key | accepted / refused (`pinned_https_accepts_only_the_pinned_control_plane_key`) |
| 05 migration, Docker Desktop → Ncompute engine | passed: bitwise identical to the uninterrupted run, restore 130 ms, interruption ≤ 713 ms |
| 15 distributed map | passed: partitions ran in parallel on both engines, exact result |
| 17 objects | passed: an object crossed from one engine to the other, mounted read-only |
| 16 GPU migration, Docker Desktop → Ncompute engine | not exercised on one laptop (below); the reference GPU run passed |

## Notes

- Scenario 16 needs a cool destination GPU. On one laptop both agents share the same RTX 3050: on battery, the
  source job pushed it into thermal slowdown (`SwThermalSlowdown`), so the destination reported gpu0 THROTTLING
  and the scheduler refused it as a migration target (correct, temperature-aware). The GPU path of the Ncompute
  engine is verified by the `nc-engine` end-to-end test; GPU migration between engines needs two laptops or AC
  power and a cool GPU.
- Memory sat at 88–92 % with both engines, two copies of the CUDA image and both agents on this 32 GB laptop.
