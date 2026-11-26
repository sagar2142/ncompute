# Write images.lock.json: the standard job images on this machine, pinned by image id
# (ADR-0017). The desktop installer ships it; devices accept job images from peers only if
# they match it.
#
# The archive options export the pinned images for a fresh desktop installation.
param([string]$Out = "", [string]$StarterArchive = "", [string]$EgressArchive = "")
$ErrorActionPreference = "Continue"   # native stderr is not an error (PowerShell 5.1)
$repo = Split-Path -Parent $PSScriptRoot
if (-not $Out) { $Out = "$repo\apps\desktop\src-tauri\resources\images.lock.json" }
$standard = @(
    @{ ref = "ncompute/worker-python:3.12-cpu"; gpu = $false },
    @{ ref = "ncompute/worker-pytorch:2.5-cpu"; gpu = $false },
    @{ ref = "ncompute/egress-proxy:1"; gpu = $false },
    @{ ref = "ncompute/worker-pytorch:2.5-cu121"; gpu = $true }
)
$locked = @()
foreach ($i in $standard) {
    $id = (docker image inspect --format "{{.Id}}" $i.ref 2>$null)
    if ($LASTEXITCODE -ne 0 -or -not $id) {
        Write-Host "  not built here, not pinned: $($i.ref)" -ForegroundColor Yellow
        continue
    }
    $locked += [ordered]@{ reference = $i.ref; id = "$id".Trim(); gpu = $i.gpu; size = 0 }
    Write-Host "  pinned $($i.ref) $("$id".Trim().Substring(0, 19))..."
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
New-Item -ItemType Directory -Force (Split-Path -Parent $Out) | Out-Null
$json = [ordered]@{ version = 1; images = $locked } | ConvertTo-Json -Depth 5
[IO.File]::WriteAllText($Out, $json, (New-Object Text.UTF8Encoding($false)))
Write-Host "image lock: $Out ($($locked.Count) images)"
exit 0
