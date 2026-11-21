# ADR-0008: Cooperative application-level checkpoints first; CRIU experimental

- Status: accepted
- Date: 2026-11-21
- Owners: runtime, ai-runtime

## Context
Moving an arbitrary process transparently between machines with different GPUs, drivers and
kernels is not possible in general. CRIU is Linux-only, and cuda-checkpoint supports only
limited configurations.

## Decision
The supported migration path is cooperative. Workloads use the app-protocol, or the PyTorch
adapter built on it, to save and restore their complete logical state. The CRIU and
cuda-checkpoint adapters are experimental, Linux-only and opt-in, and are never chosen
automatically.

## Consequences
Only workloads written against the SDK, or that implement the protocol, are MIGRATABLE. The
UI and `docs/capabilities.md` say so explicitly. A PyTorch job saves its state
device-agnostically, so it can be restored on a CPU after running on a GPU.
