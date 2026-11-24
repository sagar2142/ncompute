# Ncompute engine (ADR-0017): the private Linux environment that the desktop app imports
# into WSL2 as the distro `ncompute-engine`. It holds the open-source Docker Engine (Moby),
# containerd and runc, plus NVIDIA's CDI tools for GPU jobs, and nothing else: no shell
# services, no SSH, no Windows drives, no Windows interop.
#
# Build (scripts/build-engine.ps1): docker build → docker export → engine-rootfs.tar.gz.
FROM debian:bookworm-slim AS base

# NVIDIA Container Toolkit (base): nvidia-ctk generates the CDI spec for WSL GPUs at start.
FROM base AS nvidia
ARG NVIDIA_CTK_VERSION=1.17.8-1
RUN apt-get update \
 && apt-get install -y --no-install-recommends ca-certificates curl gnupg \
 && curl -fsSL https://nvidia.github.io/libnvidia-container/gpgkey \
      | gpg --dearmor -o /usr/share/keyrings/nvidia-container-toolkit.gpg \
 && echo "deb [signed-by=/usr/share/keyrings/nvidia-container-toolkit.gpg] https://nvidia.github.io/libnvidia-container/stable/deb/amd64 /" \
      > /etc/apt/sources.list.d/nvidia-container-toolkit.list \
 && apt-get update \
 && apt-get install -y --no-install-recommends "nvidia-container-toolkit-base=${NVIDIA_CTK_VERSION}"

FROM base
ARG DOCKER_VERSION=29.9.3
ARG DOCKER_SHA256=3fb5d1f13014c18cc54945bc177c58a9056a482dada031e17d12cf2e6922c973
RUN apt-get update \
 && apt-get install -y --no-install-recommends iptables iproute2 ca-certificates \
 && update-alternatives --set iptables /usr/sbin/iptables-legacy \
 && update-alternatives --set ip6tables /usr/sbin/ip6tables-legacy \
 && rm -rf /var/lib/apt/lists/* /usr/share/doc/* /usr/share/man/* /usr/share/locale/* /var/cache/*
# Static Moby/containerd/runc binaries from download.docker.com, pinned by checksum.
ADD --checksum=sha256:${DOCKER_SHA256} \
    https://download.docker.com/linux/static/stable/x86_64/docker-${DOCKER_VERSION}.tgz /tmp/docker.tgz
RUN tar -xzf /tmp/docker.tgz -C /usr/local/bin --strip-components=1 --no-same-owner \
      docker/dockerd docker/containerd docker/containerd-shim-runc-v2 docker/runc \
      docker/docker-init docker/docker-proxy \
 && rm /tmp/docker.tgz
COPY --from=nvidia /usr/bin/nvidia-ctk /usr/bin/nvidia-cdi-hook /usr/bin/
COPY wsl.conf /etc/wsl.conf
COPY daemon.json engine-run /opt/ncompute/
ARG ENGINE_VERSION=dev
RUN chmod 0755 /opt/ncompute/engine-run \
 && chmod 0644 /etc/wsl.conf /opt/ncompute/daemon.json \
 && echo "${ENGINE_VERSION}" > /opt/ncompute/VERSION \
 && mkdir -p /etc/cdi /var/lib/ncompute /nc-work
