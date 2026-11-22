# Capabilities & Limitations

Status as of the current `main`. **Implemented** means built, compiled, and covered by automated tests that ran on
real hardware where it applies. **Planned** means not in the codebase yet. Planned items are never presented as
working in the UI: those pages say "Not available in this build".

Legend: ✅ implemented · 🧪 experimental · ⏳ planned · ❌ not supported (by design or platform)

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
| AMD / Intel GPU compute telemetry | ❌ | ❌ | listed as unavailable |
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
| Health actions → stop running workloads on CRITICAL | ✅ | saves a final checkpoint first when the workload's last one was measured < 5 s (verified: 246 ms, resumed 68 steps later than the periodic checkpoint) |
| Health digest in heartbeats (per-subsystem state, since, metric, critical threshold, seconds-to-critical; CPU slowdown factor) | ✅ | input to the rebalancer and to thermal-aware placement |
| Controlled fault injection (SIMULATED samples) | ✅ | `--enable-fault-injection` + `POST /v1/test/telemetry-override`; every overridden field is labelled |

## Resources & sharing

| Capability | Status |
|---|---|
| Five-layer capacity (physical/available/contributed/reserved/utilized) | ✅ |
| Owner sharing policy (CPU, memory, per-GPU + VRAM + power cap, storage, thermal caps, battery, availability windows, image allow-list, network) | ✅ |
| Policy is local-authoritative, persisted, versioned, audited | ✅ |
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
| Device key protected by DPAPI / TPM | ⏳ (file in user profile today; threat T9) |

## Networking, execution, storage, migration

| Capability | Status |
|---|---|
| QUIC peer fabric: one connection per peer pair, mutual TLS 1.3, pinned SPKI fingerprints, ALPN `nc/1` | ✅ |
| Peer authorization from the control plane (only devices sharing a room); revocation closes live connections | ✅ (verified on live agents: within one heartbeat) |
| Prioritized channels (control 100 … checkpoint 5), heartbeat datagrams | ✅ |
| Length-delimited Protobuf framing with a pre-allocation size limit | ✅ |
| Direct connection to advertised candidates (LAN / reachable addresses) | ✅ |
| STUN server-reflexive candidates (from the QUIC socket itself) | ✅ (RFC 5769 test vector; live agents against `nc-relay`) |
| Hole punching (dialer sends Initials, the other side punches) | 🧪 implemented; **not yet verified across real NATs** (needs two networks) |
| Ciphertext relay fallback (`nc-relay`, signed per-pair tickets, end-to-end pinned TLS, per-session rate cap) | ✅ (live agents relay-only: migration bitwise identical) |
| Network monitor: heartbeat RTT (EWMA, p50/p95/p99), RFC 3550 jitter, QUIC path RTT/loss/cwnd, transfer throughput, reconnects | ✅ |
| Relay overhead measurement | ✅ loopback: RTT 1.3 → 2.0 ms, throughput −15–25% (debug builds); WAN not yet measured |
| Sandboxed CPU workloads (Docker; WSL2 VM boundary on Windows): non-root, read-only root, cap-drop ALL, no-new-privileges, no network by default, workspace-only mounts | ✅ (verified from inside the container) |
| Execution leases with epoch fencing; self-fencing at L − margin; lease reaping; re-placement under a new epoch | ✅ |
| In-sandbox lease supervisor (orphaned containers stop when the agent dies) | ✅ for Ncompute worker images (ADR-0011); third-party images rely on fencing + restart reconciliation |
| Job submission, cancellation, retries, OOM exclusion, device rejection with exclusion | ✅ |
| GPU workloads in the sandbox | ⏳ Phase 6 (`--gpus` device requests implemented; passthrough verified manually on Device A) |
| Scheduler: hard filters (consent, availability window, image allow-list, network/GPU permission, sandbox, health, battery, reliability, capacity) + ECT scoring + per-candidate explanation | ✅ (p95 0.013 ms at 64 candidates) |
| Network-aware placement (measured link throughput/RTT in ECT; data locality: replica holders pay no transfer) | ✅ (links from probes and transfers, reported in heartbeats; verified on live agents) |
| Active link probes (4 MiB, lowest priority, 15 min, rate-limited by the holder) | ✅ |
| Temperature-aware placement: < 10 °C headroom to critical filtered; graded penalty below 25 °C | ✅ (CPU + the granted GPU; devices without temperatures get no headroom penalty) |
| Distributed CPU jobs, result aggregation | ⏳ Phase 5 |
| CUDA/PyTorch GPU workers, native kernels | ⏳ Phase 6 |
| Content-addressed store (FastCDC + BLAKE3 + zstd, atomic, verified, path-safe) | ✅ |
| Cooperative checkpoints (control-file protocol, atomic `<seq>.tmp` → `<seq>`, state digest), periodic + on demand | ✅ |
| PyTorch adapter (model, optimizer, scheduler, GradScaler, Python/NumPy/Torch/CUDA RNG, sampler position, steps; `weights_only` load) | ✅ verified bitwise-identical continuation |
| Checkpoint replication to other room devices; restore from replica when the creator is gone | ✅ |
| Checkpoint transfer peer-to-peer over QUIC with dedup + resume | ✅ |
| Multi-source transfer (all replica holders at once, work stealing, adaptive batches, corrupt/partial holders routed around) | ✅ (loopback: 1,085 → 1,945 Mbit/s with two holders; WAN gain not yet measured) |
| Owner upload cap (`max_upload_mbps`) enforced on transfers | ⏳ |
| CAS quotas / LRU eviction | ⏳ (stores grow until cleaned) |
| Incremental checkpoints | ✅ via CDC dedup (complete logical trees, no patch chains) |
| Manual migration: 13-state durable state machine, epoch-CAS ownership transfer, held destination, rollback that resumes the paused source | ✅ (interruption 5.8–6.5 s measured, dominated by destination cold start) |
| Destination pre-warming (start sandbox before checkpoint) | ⏳ |
| Automatic migration (control-plane rebalancer): sustained THROTTLING, predicted critical, low battery; HEALTHY destination, cooldown, budget, confirmations, gain > 1.25 × cost; decision log | ✅ (verified on live agents with SIMULATED throttling: moved 27.6 s after onset, bitwise identical; ADR-0012) |
| Rebalancing for utilization imbalance, memory pressure, link congestion | ⏳ (not triggers yet) |
| Measured per-device speed for a workload class in the cost model | ⏳ (both sides count as 1.0; only a throttled source differs) |
| Owner revocation saves a final checkpoint (10 s window) before stopping | ✅ |
| CRIU / cuda-checkpoint adapters | ⏳ experimental, Linux only (Device B) |
| Distributed object memory | ⏳ Phase 12 (interface designed) |
| Transparent remote RAM / VRAM pooling | ❌ by design: remote memory is a slower tier, not local RAM |
| Arbitrary process migration | ❌ by design: cooperative checkpoints only; CRIU stays experimental on Linux |

## Platform notes

- **Running several agents on one computer** (for testing) works: each gets its own `--data-dir`, `--api-port` and
  `--quic-bind`. Each agent reports the same physical hardware, so room-wide aggregates count that hardware once per
  agent. That is expected for single-machine tests and not a bug.
- **QUIC bind:** the default `0.0.0.0:47620/udp` requires an inbound firewall rule (the installer adds it). Windows
  shows a firewall prompt on first bind otherwise. Loopback binds (`127.0.0.1:…`) never prompt.

- **Windows 11 Home** has no Hyper-V Manager or Windows Sandbox. Workloads will run in Docker containers inside the
  WSL2 utility VM, which is a hypervisor boundary from the Windows host (ADR-0004).
- **Windows CPU temperature** comes from ACPI thermal zones (e.g. `TZ01`), at medium confidence.
- **Laptops on battery:** by default the owner policy does not share on battery. Below the minimum battery level,
  power health is CRITICAL.
