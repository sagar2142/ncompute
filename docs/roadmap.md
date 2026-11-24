# Roadmap

Each phase ships only when it compiles, its automated tests pass, its limitations are documented in
`capabilities.md`, and benchmarks that apply are recorded in `benchmarks/`.

| Phase | Scope | Status |
|---|---|---|
| 0 | Monorepo, architecture docs, ADRs, threat model, test strategy, CI | ✅ done |
| 1 | Desktop app, Rust control plane, node agent, hardware discovery, real telemetry, health engine, resource ledger, sharing policy | ✅ done (see benchmarks/phase-1.md) |
| 2 | Device identity, authentication, compute rooms, secure direct networking (QUIC fabric, pinned mTLS, peer authorization + revocation, network monitor) | ✅ done (see benchmarks/phase-2.md). NAT traversal + relay moved to Phase 9 |
| 3 | Remote CPU workloads in isolated workers (nc-executor, leases + fencing, in-sandbox supervisor) | ✅ done (see benchmarks/phase-3-4.md) |
| 4 | Resource-aware multi-device scheduling (filters, ECT scoring, explanations) | ✅ done (network inputs arrive with Phase 9) |
| 5 | Distributed CPU computing and result aggregation | ✅ done (see benchmarks/phase-5.md): DISTRIBUTED map jobs over `partitions` (each partition an ordinary leased, fenced, migratable job), ordered aggregation, optional reduce stage. Not included: automatic choice of k, data-parallel training |
| 6 | CUDA/PyTorch GPU workers; native C++/CUDA where beneficial | ✅ done on Device A (see benchmarks/phase-6.md): CUDA PyTorch image, granted GPU in the hardened sandbox, GPU training migrated mid-run bitwise identical. Not done: two physical GPUs, VRAM enforcement, native kernels (nothing needs them yet) |
| 7 | Checkpointing (CAS, manifests, PyTorch adapter, replication) | ✅ done (see benchmarks/phase-7-8.md) |
| 8 | Manual workload migration (durable state machine, rollback) | ✅ done: bitwise-identical continuation verified |
| 9 | Network-aware scheduling, transfer optimization, NAT traversal | ✅ done on one machine (benchmarks/phase-9.md): measured links in placement and migration cost, multi-source transfers, STUN, relay fallback. Hole punching across real NATs awaits a second network |
| 10 | Temperature-aware load balancing | ✅ done: headroom filter + graded penalty; health digests in heartbeats |
| 11 | Automatic migration from resource pressure | ✅ done (see benchmarks/phase-10-11.md): rebalancer for throttling, predicted critical, low battery, memory pressure, imbalance (measured speeds); drain on revocation/CRITICAL. Link congestion: not applicable to single-device jobs |
| — | Hardening (between phases) | ✅ done (see benchmarks/hardening.md): upload cap, checkpoint retention/GC/storage cap, DPAPI, egress filtering, relay anti-reflection, relay→direct upgrade, peer key trust, destination pre-warming, durable command acks, system tests 13–14 + nightly CI |
| — | The app on its own (ADR-0017, ADR-0018) | ✅ done (see benchmarks/engine.md): own container engine in WSL 2 (no Docker Desktop), job images from peers pinned by id, HTTPS control plane pinned by join code, onboarding + redesigned app, per-user installer. Not done: code signing, engine data surviving upgrades, a run on a machine without WSL |
| 12 | Distributed object memory, advanced distributed AI | ✅ object memory done (see benchmarks/phase-12.md): named objects published by jobs, fetched peer-to-peer and mounted read-only for consumers, placement locality, pin, retention. Not included: a RAM tier, data-parallel training (needs network between sandboxes) |

Test hardware: **Device A** is a Windows 11 laptop with an RTX 3050 (development machine). **Device B** is a second
Windows laptop without a GPU. There is no Linux or second NVIDIA machine: GPU work (Phase 6) is developed and verified
on Device A alone, two-machine tests are Windows ↔ Windows with CPU workloads, and Linux-only items (CRIU,
cuda-checkpoint, gVisor/Kata, real Linux sensors) are verified only on CI's Linux runners or not at all.
Two-device runbook: `runbooks/two-device-test.md` (the second laptop installs only the app and joins with a code; two-network tests need a public control plane + relay).
