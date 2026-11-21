# ncompute/worker-pytorch:2.5-cpu — sandbox image for PyTorch workloads (CPU build).
# GPU variant (CUDA) arrives with Phase 6. Build from the repository root:
#   docker build -f deploy/docker/worker-pytorch/Dockerfile -t ncompute/worker-pytorch:2.5-cpu .
FROM python:3.12-slim-bookworm

ENV PYTHONDONTWRITEBYTECODE=1 \
    PYTHONUNBUFFERED=1 \
    PIP_NO_CACHE_DIR=1 \
    PIP_DISABLE_PIP_VERSION_CHECK=1 \
    OMP_NUM_THREADS=1

RUN pip install "torch==2.5.1" "numpy==2.1.3" --index-url https://download.pytorch.org/whl/cpu \
      --extra-index-url https://pypi.org/simple
COPY python/ncompute-sdk /opt/ncompute-sdk
RUN pip install /opt/ncompute-sdk && rm -rf /opt/ncompute-sdk \
    && mkdir -p /nc/in /nc/out /nc/ckpt /nc/control \
    && chmod 0777 /nc/out /nc/ckpt /nc/control

LABEL org.opencontainers.image.vendor="Ncompute" \
      org.opencontainers.image.title="ncompute worker (pytorch, cpu)" \
      com.ncompute.sandbox="1"

USER 65534:65534
WORKDIR /nc/out
ENTRYPOINT ["python", "-u", "-m", "ncompute.supervise"]
CMD ["/nc/in/main.py"]
