# Write images.lock.json: the standard job images on this machine, pinned by image id
# (ADR-0017). The desktop installer ships it; devices accept job images from peers only if
# they match it.
#
# The archive options export the pinned images for a fresh desktop installation.
param([string]$Out = "", [string]$StarterArchive = "", [string]$EgressArchive = "", [string]$CudaArchive = "")
$ErrorActionPreference = "Continue"   # native stderr is not an error (PowerShell 5.1)
$repo = Split-Path -Parent $PSScriptRoot
if (-not $Out) { $Out = "$repo\apps\desktop\src-tauri\resources\images.lock.json" }
$previous = @()
$cudaReference = "ncompute/worker-pytorch:2.14.1-cu130"
if (Test-Path -LiteralPath $Out) {
    $previous = (Get-Content -LiteralPath $Out -Raw | ConvertFrom-Json).images
}
$standard = @(
    @{ ref = "ncompute/worker-python:3.12-cpu"; gpu = $false },
    @{ ref = "ncompute/worker-pytorch:2.5-cpu"; gpu = $false },
    @{ ref = "ncompute/worker-node:26"; gpu = $false },
    @{ ref = "ncompute/egress-proxy:1"; gpu = $false },
    @{ ref = "ncompute/worker-pytorch:2.5-cu121"; gpu = $true },
    @{ ref = $cudaReference; gpu = $true }
)
$locked = @()
foreach ($i in $standard) {
    $id = (docker image inspect --format "{{.Id}}" $i.ref 2>$null)
    if ($LASTEXITCODE -ne 0 -or -not $id) {
        Write-Host "  not built here, not pinned: $($i.ref)" -ForegroundColor Yellow
        continue
    }
    $image = [ordered]@{ reference = $i.ref; id = "$id".Trim(); gpu = $i.gpu; size = 0 }
    $known = $previous | Where-Object { $_.reference -eq $image.reference -and $_.id -eq $image.id } | Select-Object -First 1
    if ($known.archive_sha256 -match '^[0-9a-f]{64}$') {
        $image['archive_sha256'] = $known.archive_sha256
        $image.size = $known.size
    }
    $locked += $image
    Write-Host "  pinned $($i.ref) $("$id".Trim().Substring(0, 19))..."
}
if ($locked | Where-Object { $_.reference -eq $cudaReference }) {
    # Prefer the release runtime on installed workers. The old CUDA image remains
    # available for running the original developer scenarios with Docker.
    $locked = @($locked | Where-Object { $_.reference -ne 'ncompute/worker-pytorch:2.5-cu121' })
}
if ($locked.Count -eq 0) { Write-Host "STOP: no standard job images here (build deploy\docker first)" -ForegroundColor Red; exit 1 }
function Export-LockedImage([string]$Reference, [string]$Archive) {
    $Archive = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($Archive)
    $image = $locked | Where-Object { $_.reference -eq $Reference }
    if (-not $image) { throw "The desktop installer needs the local image $Reference." }
    New-Item -ItemType Directory -Force (Split-Path -Parent $Archive) | Out-Null
    $temp = "$Archive.$PID.tmp"
    try {
        docker image save --output $temp $image.reference
        if ($LASTEXITCODE -ne 0) { throw "Could not export $Reference." }
        $json = tar.exe -xOf $temp index.json
        if ($LASTEXITCODE -ne 0) { throw "The $Reference archive needs an OCI index." }
        $index = $json | ConvertFrom-Json -ErrorAction Stop
        if ($index.manifests.Count -ne 1 -or $index.manifests[0].digest -ne $image.id) {
            throw "The $Reference archive does not match the image lock."
        }
        $image.size = (Get-Item -LiteralPath $temp).Length
        Move-Item -LiteralPath $temp -Destination $Archive -Force -ErrorAction Stop
    } finally {
        if (Test-Path -LiteralPath $temp) { Remove-Item -LiteralPath $temp -Force }
    }
}
if ($StarterArchive) { Export-LockedImage 'ncompute/worker-python:3.12-cpu' $StarterArchive }
if ($EgressArchive) { Export-LockedImage 'ncompute/egress-proxy:1' $EgressArchive }
if ($CudaArchive) {
    Export-LockedImage $cudaReference $CudaArchive
    $image = $locked | Where-Object { $_.reference -eq $cudaReference }
    $image['archive_sha256'] = (Get-FileHash -LiteralPath $CudaArchive -Algorithm SHA256 -ErrorAction Stop).Hash.ToLowerInvariant()
}
New-Item -ItemType Directory -Force (Split-Path -Parent $Out) | Out-Null
$json = [ordered]@{ version = 1; images = $locked } | ConvertTo-Json -Depth 5
[IO.File]::WriteAllText($Out, $json, (New-Object Text.UTF8Encoding($false)))
Write-Host "image lock: $Out ($($locked.Count) images)"
exit 0
