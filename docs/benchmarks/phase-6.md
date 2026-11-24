# Phase 6 results: GPU workers (Device A) — 2026-11-23

Environment: Device A, NVIDIA GeForce RTX 3050 Laptop GPU (4 GiB, driver 621.14), Windows 11 Home, Docker Desktop
(WSL2 GPU support), on mains power, debug builds. Image `ncompute/worker-pytorch:2.5-cu121` (PyTorch 2.5.1+cu121,
8.4 GB). Both test agents run on this one laptop and see the same physical GPU: the runs exercise the GPU code paths
(grant, sandbox, checkpoint, migration), not two GPUs.

## Granted GPU in the hardened sandbox (`nc-executor` test `granted_gpu_runs_cuda_in_the_hardened_sandbox`)

GPU passed by UUID (`DeviceRequest`), same hardening as CPU workloads:

| Check inside the container | Result |
|---|---|
| user | uid 65534 |
| root filesystem writable | no |
| `torch.cuda.is_available()` / device count | true / **1** (only the granted GPU) |
| device | NVIDIA GeForce RTX 3050 Laptop GPU, 4,294,443,008 B |
| 1024×1024 matmul on the GPU | finite |

A second CUDA context (hardened flags) initialized in 2.2 s while another container kept the GPU busy.

## GPU training migrated mid-run (`tests/e2e/16-gpu-migration.mjs`)

`train.py` with `TRAIN_DEVICE=cuda`, deterministic algorithms (`CUBLAS_WORKSPACE_CONFIG=:4096:8`), 400 steps.

| Run | Result |
|---|---|
| Reference, uninterrupted on GPU 0 | final loss 0.20755422, model digest `58d2cf33…` |
| Migrated A → B at step 60 (requested) | destination pre-warmed with CUDA in **4.7 s**; **interruption 805 ms**; resumed at step 86, 314 steps on B (GPU 0) |
| Migrated result vs reference | **bitwise identical** (same digest and loss) |

The GPU result differs from the CPU reference (0.20755415) in the last digits, as expected: different hardware,
different floating-point kernels. GPU → GPU on the same kind of device is bitwise reproducible.

## Bugs found by these runs (fixed)

- **Migration destinations never got a GPU.** `Prewarm` and `PrepareRestore` started the destination sandbox without
  the job's GPU (present since Phase 8; never exercised because every earlier migration was a CPU job). The
  destination's `X.to("cuda")` failed before `restore()`. The control plane now stores the scheduler's choice
  (`migrations.dest_gpu_index`), sends it with both commands, records it on the destination's execution and counts it
  in placement.
- **A destination whose workload died before `restore()` waited for the migration to be aborted.** The agent now fails
  the step as soon as the workload exits, with its last output line.
- **Memory-pressure ping-pong.** With host memory at 91% the new memory-pressure trigger moved the job B → A, onto a
  device under the same pressure (both agents share one laptop's RAM). Memory-pressure moves now require a HEALTHY
  destination (control-plane test `memory_pressure_moves_work_only_to_a_healthy_destination`).

## Not done

- Two physical GPUs (needs a second NVIDIA machine; there is none).
- VRAM is reserved by admission, not enforced: Docker cannot cap a container's GPU memory, and consumer GPUs have no
  MIG. A workload can use more VRAM than it requested.
- Native C++/CUDA kernels: nothing measured so far needs them (PyTorch's kernels run the GPU work).
