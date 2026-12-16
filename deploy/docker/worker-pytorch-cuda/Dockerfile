# ncompute/worker-pytorch:2.5-cu121 — sandbox image for PyTorch workloads on NVIDIA GPUs
# (Phase 6). The CUDA runtime ships inside the PyTorch wheels; the driver comes from the host
# (Linux: NVIDIA Container Toolkit; Windows: Docker Desktop's WSL2 GPU support). Same
# hardening as the CPU image: unprivileged user, and the agent adds a read-only root, no
# capabilities, no-new-privileges, limits and no network by default.
# The build arguments let the test harness retain its historic runtime while release
# runtime archives can use a current PyTorch and CUDA version.
FROM python:3.12-slim-bookworm

ARG TORCH_VERSION=2.5.1
ARG TORCH_WHEEL=cu121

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
# PyTorch 2.14 sends some eager CUDA ops (the bmm outer product in rotary embeddings, used by
# most chat models) to Triton kernels it compiles on first use. The sandbox cannot: the root is
# read-only (Triton's cache is in $HOME, /nonexistent), /tmp is noexec and there is no C
# compiler, so generation failed with "Read-only file system: '/nonexistent'". Use PyTorch's
# built-in kernels instead. (Set after the install, so changing it keeps that layer cached.)
ENV TORCH_DISABLE_NATIVE_JIT=1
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
