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
| 5 | Distributed CPU computing and result aggregation | planned |
| 6 | CUDA/PyTorch GPU workers; native C++/CUDA where beneficial | planned |
| 7 | Checkpointing (CAS, manifests, PyTorch adapter, replication) | ✅ done (see benchmarks/phase-7-8.md) |
| 8 | Manual workload migration (durable state machine, rollback) | ✅ done: bitwise-identical continuation verified |
| 9 | Network-aware scheduling, transfer optimization, NAT traversal | ✅ done on one machine (benchmarks/phase-9.md): measured links in placement and migration cost, multi-source transfers, STUN, relay fallback. Hole punching across real NATs awaits a second network |
| 10 | Temperature-aware load balancing | ✅ done: headroom filter + graded penalty; health digests in heartbeats |
| 11 | Automatic migration from resource pressure | ✅ done (see benchmarks/phase-10-11.md): rebalancer for throttling, predicted critical, low battery; drain on revocation/CRITICAL. Imbalance/memory/link triggers later |
| 12 | Distributed object memory, advanced distributed AI | planned |

Device B for the first real two-network test: **Linux with an NVIDIA GPU**
(runbook: `runbooks/two-device-test.md`, written when Phase 8 lands).
