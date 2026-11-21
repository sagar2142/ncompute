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
| Health actions → stop or migrate running workloads | ⏳ | actions are emitted, notified and audited today; enforced once the executor lands (Phase 3) |
| Controlled fault injection (SIMULATED samples) | ✅ | `--enable-fault-injection` + `POST /v1/test/telemetry-override`; every overridden field is labelled |

## Resources & sharing

| Capability | Status |
|---|---|
| Five-layer capacity (physical/available/contributed/reserved/utilized) | ✅ |
| Owner sharing policy (CPU, memory, per-GPU + VRAM + power cap, storage, thermal caps, battery, availability windows, image allow-list, network) | ✅ |
| Policy is local-authoritative, persisted, versioned, audited | ✅ |
| Reservation ledger that never over-reserves (property-tested) | ✅ |
| Owner revocation evicts newest reservations first | ✅ (ledger level; container stop in Phase 3) |
| Emergency stop (works without the control plane) | ✅ |
| Enforcement inside containers (cgroups, CPU/memory/PID quotas) | ⏳ Phase 3 |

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
| STUN server-reflexive candidates, hole punching | ⏳ Phase 9 (peers behind two NATs cannot connect yet) |
| Ciphertext relay fallback | ⏳ Phase 9 |
| Network monitor: heartbeat RTT (EWMA, p50/p95/p99), RFC 3550 jitter, QUIC path RTT/loss/cwnd, transfer throughput, reconnects | ✅ |
| Relay overhead measurement | ⏳ with relay |
| Sandboxed CPU/GPU workloads (Docker; WSL2 VM boundary on Windows) | ⏳ Phase 3 — GPU passthrough verified on Device A |
| Scheduler (hard filters + ECT scoring + explanations) | ⏳ Phase 4 |
| Distributed CPU jobs, result aggregation | ⏳ Phase 5 |
| CUDA/PyTorch GPU workers, native kernels | ⏳ Phase 6 |
| Content-addressed store, checkpoints, PyTorch adapter | ⏳ Phase 7 |
| Manual and automatic migration | ⏳ Phases 8, 11 |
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
