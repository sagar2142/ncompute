# Build the PyTorch image for NVIDIA cards. Run from PowerShell with Docker ready.
# release.ps1 exports it for the release page. This does not build an app installer.
$ErrorActionPreference = "Continue"
$repo = Split-Path -Parent $PSScriptRoot
# --provenance=false: see build-desktop.ps1
docker build --provenance=false --file "$repo\deploy\docker\worker-pytorch-cuda\Dockerfile" `
    --build-arg TORCH_VERSION=2.14.1 --build-arg TORCH_WHEEL=cu130 `
    --tag "ncompute/worker-pytorch:2.14.1-cu130" $repo
if ($LASTEXITCODE -ne 0) { throw "PyTorch CUDA runtime build failed." }
& "$PSScriptRoot\image-lock.ps1"
if ($LASTEXITCODE -ne 0) { throw "PyTorch CUDA runtime could not be pinned." }
