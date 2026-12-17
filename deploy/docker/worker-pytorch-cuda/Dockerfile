# ncompute/worker-pytorch:2.14.1-cu130 — sandbox image for PyTorch workloads on NVIDIA GPUs
# (Phase 6). The CUDA runtime ships inside the PyTorch wheels; the driver comes from the host
# (Linux: NVIDIA Container Toolkit; Windows: Docker Desktop's WSL2 GPU support). Same
# hardening as the CPU image: unprivileged user, and the agent adds a read-only root, no
# capabilities, no-new-privileges, limits and no network by default.
# Build it with scripts/build-ai-runtime.ps1. Not below 2.6: until then torch.load could run code
# from a checkpoint even with weights_only=True (CVE-2025-32434).
FROM python:3.12-slim-bookworm AS torch

ARG TORCH_VERSION=2.14.1
ARG TORCH_WHEEL=cu130

ENV PYTHONDONTWRITEBYTECODE=1 \
    PYTHONUNBUFFERED=1 \
    PIP_NO_CACHE_DIR=1 \
    PIP_DISABLE_PIP_VERSION_CHECK=1 \
    OMP_NUM_THREADS=1 \
    # Read-only root: CUDA's kernel cache lives in the writable /tmp tmpfs.
    CUDA_CACHE_PATH=/tmp/.nv/ComputeCache \
    # Deterministic cuBLAS (with torch.use_deterministic_algorithms) for reproducible runs.
    CUBLAS_WORKSPACE_CONFIG=:4096:8

# ~2.5 GB of CUDA wheels: be patient with slow or flaky links.
RUN pip install --timeout 120 --retries 10 "torch==${TORCH_VERSION}+${TORCH_WHEEL}" "numpy==2.1.3" \
      --index-url "https://download.pytorch.org/whl/${TORCH_WHEEL}" --extra-index-url https://pypi.org/simple

# torch.compile needs a C compiler once, for the driver of Triton (which writes the programs for
# the card). A job has none, and /tmp is noexec: so the driver is compiled here and copied into
# the image, where `ncompute._triton` finds it. Nothing else of this stage is kept.
FROM torch AS driver
RUN apt-get update && apt-get install -y --no-install-recommends gcc libc6-dev
COPY python/ncompute-sdk/src/ncompute/_triton.py /build/nc_triton.py
RUN mkdir -p /usr/local/share/ncompute/triton \
    && if python -c "import triton" 2>/dev/null; then python /build/nc_triton.py; fi

FROM torch
COPY --from=driver /usr/local/share/ncompute/triton /usr/local/share/ncompute/triton
ENV TRITON_CACHE_MANAGER=ncompute._triton:Cache \
    # What the compiler writes: the job's /tmp, the only place besides its folders.
    TRITON_HOME=/tmp TORCHINDUCTOR_CACHE_DIR=/tmp/torch-compile \
    # It would look for a C++ compiler to find out what the processor can do.
    TORCHINDUCTOR_VEC_ISA_OK=0 \
    # One process compiles, not one per core: each takes some hundred MB of the job's memory.
    TORCHINDUCTOR_COMPILE_THREADS=1 \
    # What it cannot compile here (code for the processor needs C++) runs as usual, with a warning.
    TORCHDYNAMO_SUPPRESS_ERRORS=1 \
    # PyTorch 2.14 would also compile some single operations on first use (the product in rotary
    # embeddings, which most chat models have): seconds of waiting in every job for no gain.
    TORCH_DISABLE_NATIVE_JIT=1
# The SDK is pure Python with no dependencies: copied in directly, so rebuilding after an SDK
# change needs no network (no build backend to download).
COPY python/ncompute-sdk/src/ncompute /usr/local/lib/python3.12/site-packages/ncompute
RUN python -c "import ncompute, ncompute.checkpoint, ncompute.objects, ncompute.supervise, ncompute.training" \
    && mkdir -p /nc/in /nc/out /nc/ckpt /nc/control \
    && chmod 0777 /nc/out /nc/ckpt /nc/control

LABEL org.opencontainers.image.vendor="Ncompute" \
      org.opencontainers.image.title="ncompute worker (PyTorch ${TORCH_VERSION}, ${TORCH_WHEEL})" \
      com.ncompute.sandbox="1" \
      com.ncompute.prewarm="1" \
      com.ncompute.gpu="${TORCH_WHEEL}"

USER 65534:65534
WORKDIR /nc/out
ENTRYPOINT ["python", "-u", "-m", "ncompute.supervise"]
CMD ["/nc/in/main.py"]
