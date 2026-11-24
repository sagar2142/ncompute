# ADR-0004: Workload isolation via OCI containers, VM boundary on Windows

- Status: accepted
- Date: 2026-11-21
- Owners: security, runtime

## Context
Remote workloads are untrusted. Device A runs Windows 11 **Home**, which has no Hyper-V
Manager and no Windows Sandbox but does support WSL2. On Device A we confirmed that
`docker run --gpus all nvidia/cuda:12.4.1-base-ubuntu22.04 nvidia-smi` sees the RTX 3050,
so GPU workloads run inside WSL2-backed containers.

## Decision
- Workloads run as OCI containers, driven through the Docker Engine API (`bollard`).
- On Windows the engine runs inside the WSL2 utility VM. The boundary to the Windows host is
  therefore a hypervisor; between workloads it is container-level.
- On Linux the runtime is configurable: `runc` (default), `runsc` (gVisor) or `kata`, the
  last two for a VM-strength boundary between untrusted tenants.
- Every launch is hardened: `--cap-drop=ALL`, `no-new-privileges`, read-only root, non-root
  user, PID/CPU/memory/swap limits, `--network none` unless policy allows it, no host mounts
  except the per-job workspace, and an image allow-list.
- Native processes are never launched on the host for remote work.

## Consequences
Contributing compute requires Docker Desktop (Windows) or Docker Engine (Linux). *Update: on
Windows the desktop app now brings its own engine (ADR-0017); Docker Desktop remains the
development engine.* CPU-only and
GPU devices use the same path. On Windows, checkpoint data crosses a bind mount, which is
slower; benchmarks measure the cost.

## Alternatives considered
- Windows Job Objects + AppContainer for native workloads. Rejected: weaker isolation and no
  GPU option for untrusted code.
- WASM. Rejected for now: no CUDA or PyTorch.
