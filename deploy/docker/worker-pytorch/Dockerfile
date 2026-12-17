# ncompute/worker-pytorch:2.14.1-cpu — sandbox image for PyTorch workloads (CPU build).
# The same PyTorch version as the GPU image (../worker-pytorch-cuda), so a checkpoint or a model
# moves between them. Not below 2.6: until then torch.load could run code from a checkpoint even
# with weights_only=True (CVE-2025-32434), and transformers refuses .bin weights.
# Build from the repository root:
#   docker build -f deploy/docker/worker-pytorch/Dockerfile -t ncompute/worker-pytorch:2.14.1-cpu .
FROM python:3.12-slim-bookworm

ENV PYTHONDONTWRITEBYTECODE=1 \
    PYTHONUNBUFFERED=1 \
    PIP_NO_CACHE_DIR=1 \
    PIP_DISABLE_PIP_VERSION_CHECK=1 \
    OMP_NUM_THREADS=1

RUN pip install --timeout 120 --retries 10 "torch==2.14.1+cpu" "numpy==2.1.3" \
      --index-url https://download.pytorch.org/whl/cpu --extra-index-url https://pypi.org/simple
# As in the GPU image: no code compiled on first use, which the sandbox does not allow.
ENV TORCH_DISABLE_NATIVE_JIT=1
# The SDK is pure Python with no dependencies: copied in directly, so rebuilding after an SDK
# change needs no network (no build backend to download).
COPY python/ncompute-sdk/src/ncompute /usr/local/lib/python3.12/site-packages/ncompute
RUN python -c "import ncompute, ncompute.checkpoint, ncompute.objects, ncompute.supervise" \
    && mkdir -p /nc/in /nc/out /nc/ckpt /nc/control \
    && chmod 0777 /nc/out /nc/ckpt /nc/control

LABEL org.opencontainers.image.vendor="Ncompute" \
      org.opencontainers.image.title="ncompute worker (pytorch, cpu)" \
      com.ncompute.sandbox="1" \
      com.ncompute.prewarm="1"

USER 65534:65534
WORKDIR /nc/out
ENTRYPOINT ["python", "-u", "-m", "ncompute.supervise"]
CMD ["/nc/in/main.py"]
