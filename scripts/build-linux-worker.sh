#!/usr/bin/env bash
# Build a native Linux worker kit. Docker uses the containerd image store.
set -euo pipefail
repo=$(CDPATH='' cd -- "$(dirname -- "$0")/.." && pwd -P)
cd "$repo"

output=${1:-"$repo/release/linux-worker"}
binary=${2:-}
mkdir -p -- "$output"
output=$(CDPATH='' cd -- "$output" && pwd -P)
if [[ $(uname -s) != Linux ]]; then
    echo "Run the worker kit build on a Linux build machine." >&2
    exit 1
fi
storage=$(docker info --format '{{json .DriverStatus}}')
if [[ $storage != *io.containerd.snapshotter.v1* ]]; then
    echo "Enable Docker Engine's containerd image store for reproducible image IDs." >&2
    exit 1
fi
if [[ -z $binary ]]; then
    cargo build --release --locked -p nc-agent
    binary=${CARGO_TARGET_DIR:-"$repo/target"}/release/nc-agent
fi
arch=$(python3 - "$binary" <<'PY'
from pathlib import Path
import sys

with Path(sys.argv[1]).open("rb") as file:
    header = file.read(20)
arch = {62: "amd64", 183: "arm64"}.get(int.from_bytes(header[18:20], "little"))
if header[:6] != b"\x7fELF\x02\x01" or arch is None:
    raise SystemExit("The worker binary must be a Linux x64 or ARM64 ELF executable.")
print(arch)
PY
)

stage=$(mktemp -d "$output/.ncompute-worker.XXXXXXXX")
trap 'rm -rf -- "$stage"' EXIT
kit=$stage/ncompute-worker
mkdir -p "$kit/bin" "$kit/images"
install -m 0755 "$binary" "$kit/bin/nc-agent"
install -m 0755 deploy/linux-worker/ncompute-worker "$kit/ncompute-worker"
install -m 0644 deploy/linux-worker/ncompute-worker.service "$kit/"
install -m 0644 docs/runbooks/linux-worker.md "$kit/README.md"

python_ref=ncompute/worker-python:3.12-cpu
proxy_ref=ncompute/egress-proxy:1
# Docker must export one runnable manifest whose ID the agent can verify after loading.
docker build --platform "linux/$arch" --provenance=false --file deploy/docker/worker-python/Dockerfile --tag "$python_ref" .
docker build --platform "linux/$arch" --provenance=false --file deploy/docker/egress-proxy/Dockerfile --tag "$proxy_ref" .
docker image save --output "$kit/images/python-worker.tar" "$python_ref"
docker image save --output "$kit/images/egress-proxy.tar" "$proxy_ref"
python3 - "$kit/images" "$arch" "$python_ref" "$proxy_ref" <<'PY'
import hashlib
import json
from pathlib import Path
import subprocess
import sys
import tarfile

directory, arch, *references = sys.argv[1:]
directory = Path(directory)
images = []
for ref, name in zip(references, ("python-worker.tar", "egress-proxy.tar"), strict=True):
    archive = directory / name
    image = subprocess.check_output(
        ["docker", "image", "inspect", "--format", "{{.Id}} {{.Os}} {{.Architecture}}", ref],
        text=True,
    ).split()
    if image[1:] != ["linux", arch]:
        raise SystemExit(f"{ref} does not target linux/{arch}")
    with tarfile.open(archive) as bundle:
        descriptors = json.load(bundle.extractfile("index.json"))["manifests"]
        if [member["digest"] for member in descriptors] != [image[0]]:
            raise SystemExit(f"{ref} export did not preserve its pinned image ID")
    with archive.open("rb") as stream:
        sha = hashlib.file_digest(stream, "sha256").hexdigest()
    images.append(dict(reference=ref, id=image[0], gpu=False, size=archive.stat().st_size, archive_sha256=sha))
(directory / "images.lock.json").write_text(json.dumps(dict(version=1, images=images)) + "\n")
PY

name="ncompute-worker-linux-$arch.tar.gz"
tar -C "$stage" -czf "$stage/$name" ncompute-worker
mv -f -- "$stage/$name" "$output/$name"
(
    cd "$output"
    sha256sum "$name" > "$name.sha256"
)
printf 'Worker kit: %s/%s\n' "$output" "$name"
