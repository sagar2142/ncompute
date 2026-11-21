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

COPY python/ncompute-sdk /opt/ncompute-sdk
RUN pip install /opt/ncompute-sdk && rm -rf /opt/ncompute-sdk \
    && mkdir -p /nc/in /nc/out /nc/ckpt /nc/control \
    && chmod 0777 /nc/out /nc/ckpt /nc/control

LABEL org.opencontainers.image.vendor="Ncompute" \
      org.opencontainers.image.title="ncompute worker (python, cpu)" \
      com.ncompute.sandbox="1"

USER 65534:65534
WORKDIR /nc/out
# The lease supervisor runs the workload and stops it if the agent's lease file goes
# stale (agent crash / partition), see python/ncompute-sdk/src/ncompute/supervise.py.
ENTRYPOINT ["python", "-u", "-m", "ncompute.supervise"]
CMD ["/nc/in/main.py"]
