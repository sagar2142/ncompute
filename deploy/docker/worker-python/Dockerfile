# ncompute/worker-python:3.12-cpu — base sandbox image for Python CPU workloads.
#
# Runs as an unprivileged user; the agent additionally drops all capabilities, sets
# no-new-privileges, a read-only root filesystem, CPU/memory/PID limits and (by default)
# no network. Build from the repository root:
#   docker build -f deploy/docker/worker-python/Dockerfile -t ncompute/worker-python:3.12-cpu .
FROM python:3.12-slim-bookworm

ENV PYTHONDONTWRITEBYTECODE=1 \
    PYTHONUNBUFFERED=1 \
    PIP_NO_CACHE_DIR=1 \
    PIP_DISABLE_PIP_VERSION_CHECK=1

# The SDK is pure Python with no dependencies: copied in directly, so rebuilding after an SDK
# change needs no network (no build backend to download).
COPY python/ncompute-sdk/src/ncompute /usr/local/lib/python3.12/site-packages/ncompute
RUN pip install --only-binary=:all: --no-deps Pillow==13.0.0 \
    && python -c "import ncompute, ncompute.checkpoint, ncompute.objects, ncompute.supervise, PIL" \
    && mkdir -p /nc/in /nc/out /nc/ckpt /nc/control \
    && chmod 0777 /nc/out /nc/ckpt /nc/control

LABEL org.opencontainers.image.vendor="Ncompute" \
      org.opencontainers.image.title="ncompute worker (python, cpu)" \
      com.ncompute.sandbox="1" \
      com.ncompute.prewarm="1"

USER 65534:65534
WORKDIR /nc/out
# The lease supervisor runs the workload and stops it if the agent's lease file goes
# stale (agent crash / partition), see python/ncompute-sdk/src/ncompute/supervise.py.
ENTRYPOINT ["python", "-u", "-m", "ncompute.supervise"]
CMD ["/nc/in/main.py"]
