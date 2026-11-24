# ncompute/egress-proxy:1 — the only way out for workloads the owner allows on the network
# (threat model T3, nc_egress.py). One per agent, attached to each networked job's
# internal network. Runs unprivileged; the agent also drops all capabilities, sets
# no-new-privileges, a read-only root filesystem and CPU/memory/PID limits.
# Build from the repository root:
#   docker build -f deploy/docker/egress-proxy/Dockerfile -t ncompute/egress-proxy:1 .
FROM python:3.12-slim-bookworm

ENV PYTHONDONTWRITEBYTECODE=1 \
    PYTHONUNBUFFERED=1

COPY deploy/docker/egress-proxy/nc_egress.py /opt/nc_egress.py

LABEL org.opencontainers.image.vendor="Ncompute" \
      org.opencontainers.image.title="ncompute egress proxy" \
      com.ncompute.sandbox="1"

USER 65534:65534
EXPOSE 3128
ENTRYPOINT ["python", "-I", "/opt/nc_egress.py"]
