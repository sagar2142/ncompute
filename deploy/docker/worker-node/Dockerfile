# ncompute/worker-node:26 — sandbox image for JavaScript workloads (Node.js 26 LTS).
#
# The Node.js runtime is copied from the official image onto the same Debian base as the
# Python worker, so the lease supervisor (Python) and its hardening are identical: the
# agent adds a read-only root filesystem, no capabilities, no-new-privileges, CPU/memory/PID
# limits and (by default) no network. npm is left out: jobs have no network to install
# packages, so a project brings its own node_modules. Build from the repository root:
#   docker build -f deploy/docker/worker-node/Dockerfile -t ncompute/worker-node:26 .
FROM node:26.14.0-bookworm-slim AS node
# node links libatomic, which the Python base image does not have.
RUN mkdir /runtime && cp -L /usr/local/bin/node /usr/lib/*-linux-gnu/libatomic.so.1 /runtime/

FROM python:3.12-slim-bookworm

ENV PYTHONDONTWRITEBYTECODE=1 \
    PYTHONUNBUFFERED=1 \
    PIP_NO_CACHE_DIR=1 \
    PIP_DISABLE_PIP_VERSION_CHECK=1 \
    NODE_ENV=production

COPY --from=node /runtime/node /usr/local/bin/node
COPY --from=node /runtime/libatomic.so.1 /usr/local/lib/libatomic.so.1
# The SDK is pure Python with no dependencies: copied in directly, so rebuilding after an SDK
# change needs no network (no build backend to download).
COPY python/ncompute-sdk/src/ncompute /usr/local/lib/python3.12/site-packages/ncompute
RUN ldconfig \
    && node --version \
    && node -e "require('node:crypto').createHash('sha256')" \
    && python -c "import ncompute, ncompute.supervise" \
    && mkdir -p /nc/in /nc/out /nc/ckpt /nc/control \
    && chmod 0777 /nc/out /nc/ckpt /nc/control

# No com.ncompute.prewarm: that label promises the Python SDK's restore() wait, which a
# Node.js script does not make, so migrations of these jobs start cold.
LABEL org.opencontainers.image.vendor="Ncompute" \
      org.opencontainers.image.title="ncompute worker (Node.js 26)" \
      com.ncompute.sandbox="1"

USER 65534:65534
WORKDIR /nc/out
# The supervisor runs .js/.mjs/.cjs entry scripts with node (ncompute/supervise.py).
ENTRYPOINT ["python", "-u", "-m", "ncompute.supervise"]
CMD ["/nc/in/main.mjs"]
