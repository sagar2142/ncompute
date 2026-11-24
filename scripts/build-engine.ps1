# Build the Ncompute engine root filesystem (ADR-0017) for the desktop installer:
#   deploy/engine (Dockerfile) -> docker build -> docker export -> gzip
#   -> apps/desktop/src-tauri/resources/engine/{engine-rootfs.tar.gz, VERSION}
#
#   .\scripts\build-engine.ps1 [-Version 0.1.0]
param(
    [string]$Version = "0.1.0",
    [string]$Out = ""
)
# Not "Stop": Windows PowerShell 5.1 turns docker's progress output on stderr into errors.
# Failures are checked by exit code instead.
$ErrorActionPreference = "Continue"
$repo = Split-Path -Parent $PSScriptRoot
if (-not $Out) { $Out = "$repo\apps\desktop\src-tauri\resources\engine" }
$tag = "ncompute/engine-rootfs:$Version"
$dockerVersion = (Select-String -Path "$repo\deploy\engine\Dockerfile" -Pattern 'ARG DOCKER_VERSION=(\S+)').Matches[0].Groups[1].Value
$engineVersion = "$Version-docker$dockerVersion"

docker build --build-arg "ENGINE_VERSION=$engineVersion" -t $tag "$repo\deploy\engine"
if ($LASTEXITCODE -ne 0) { throw "engine image build failed" }

New-Item -ItemType Directory -Force $Out | Out-Null
$tar = Join-Path $Out "engine-rootfs.tar"
$gz = "$tar.gz"
$cid = (docker create $tag /bin/true)
if ($LASTEXITCODE -ne 0) { throw "docker create failed" }
try {
    docker export -o $tar $cid
    if ($LASTEXITCODE -ne 0) { throw "docker export failed" }
}
finally { docker rm $cid | Out-Null }

# gzip (wsl --import reads .tar.gz).
$in = [IO.File]::OpenRead($tar)
$outStream = [IO.File]::Create($gz)
$z = New-Object IO.Compression.GZipStream($outStream, [IO.Compression.CompressionLevel]::Optimal)
try { $in.CopyTo($z) } finally { $z.Dispose(); $outStream.Dispose(); $in.Dispose() }
Remove-Item $tar

Set-Content -Path (Join-Path $Out "VERSION") -Value $engineVersion -NoNewline -Encoding ascii
$hash = (Get-FileHash $gz -Algorithm SHA256).Hash.ToLower()
Set-Content -Path (Join-Path $Out "engine-rootfs.sha256") -Value $hash -NoNewline -Encoding ascii
$mb = [math]::Round((Get-Item $gz).Length / 1MB, 1)
Write-Host "engine $engineVersion -> $gz ($mb MB, sha256 $hash)"
