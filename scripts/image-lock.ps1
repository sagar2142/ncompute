# Write images.lock.json: the standard job images on this machine, pinned by image id
# (ADR-0017). The desktop installer ships it; devices accept job images from peers only if
# they match it.
#
#   .\scripts\image-lock.ps1 [-Out apps\desktop\src-tauri\resources\images.lock.json]
param([string]$Out = "")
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
New-Item -ItemType Directory -Force (Split-Path -Parent $Out) | Out-Null
$json = [ordered]@{ version = 1; images = $locked } | ConvertTo-Json -Depth 5
[IO.File]::WriteAllText($Out, $json, (New-Object Text.UTF8Encoding($false)))
Write-Host "image lock: $Out ($($locked.Count) images)"
