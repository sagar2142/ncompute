# Write images.lock.json: the standard job images on this machine, pinned by image id
# (ADR-0017). The desktop installer ships it; devices accept job images only if they match it.
#
# -StarterArchive and -EgressArchive export the two images the installer carries.
# -ReleaseUrl prepares the others for the release page, where the app downloads an image no computer
# of its group has: the archive (in parts if it is larger than GitHub takes) goes to -ReleaseDir and
# the lock gets its address and checksum. An image that an earlier release has
# (deploy\docker\published.json) keeps that address and is not uploaded again.
param(
    [string]$Out = "",
    [string]$StarterArchive = "",
    [string]$EgressArchive = "",
    [string]$ReleaseUrl = "",
    [string]$ReleaseDir = ""
)
$ErrorActionPreference = "Continue"   # native stderr is not an error (PowerShell 5.1)
$repo = Split-Path -Parent $PSScriptRoot
if (-not $Out) { $Out = "$repo\apps\desktop\src-tauri\resources\images.lock.json" }
if (-not $ReleaseDir) { $ReleaseDir = "$repo\release\ai-runtime" }
# The agent puts the parts together again and expects this size (RELEASE_PART_BYTES, images.rs).
$partBytes = [long]1900MB
$previous = @()
if (Test-Path -LiteralPath $Out) {
    $previous = @((Get-Content -LiteralPath $Out -Raw | ConvertFrom-Json).images)
}
$published = @((Get-Content -LiteralPath "$repo\deploy\docker\published.json" -Raw | ConvertFrom-Json).images)
$standard = @(
    @{ ref = "ncompute/worker-python:3.12-cpu"; gpu = $false },
    @{ ref = "ncompute/worker-pytorch:2.14.1-cpu"; gpu = $false; file = "Ncompute-PyTorch_2.14.1-cpu.tar" },
    @{ ref = "ncompute/worker-node:26"; gpu = $false; file = "Ncompute-Nodejs_26.tar" },
    @{ ref = "ncompute/egress-proxy:1"; gpu = $false },
    @{ ref = "ncompute/worker-pytorch:2.14.1-cu130"; gpu = $true; file = "Ncompute-PyTorch_2.14.1-cu130.tar" }
)
$locked = @()
foreach ($i in $standard) {
    $id = (docker image inspect --format "{{.Id}}" $i.ref 2>$null)
    if ($LASTEXITCODE -ne 0 -or -not $id) {
        Write-Host "  not built here, not pinned: $($i.ref)" -ForegroundColor Yellow
        continue
    }
    $image = [ordered]@{ reference = $i.ref; id = "$id".Trim(); gpu = $i.gpu; size = 0 }
    $same = { $_.reference -eq $image.reference -and $_.id -eq $image.id -and $_.archive_sha256 -match '^[0-9a-f]{64}$' }
    $known = $published | Where-Object $same | Select-Object -First 1
    if ($known) { $image['url'] = $known.url } else { $known = $previous | Where-Object $same | Select-Object -First 1 }
    if ($known) {
        $image.size = $known.size
        $image['archive_sha256'] = $known.archive_sha256
    }
    $locked += $image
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
        $image['archive_sha256'] = Get-Sha256 @($temp)
        Move-Item -LiteralPath $temp -Destination $Archive -Force -ErrorAction Stop
    } finally {
        if (Test-Path -LiteralPath $temp) { Remove-Item -LiteralPath $temp -Force }
    }
}

# The checksum of an archive, whether in one piece or in parts.
function Get-Sha256([string[]]$Files) {
    $sha = [Security.Cryptography.SHA256]::Create()
    $buffer = New-Object byte[] (4MB)
    foreach ($file in $Files) {
        $source = [IO.File]::OpenRead($file)
        try {
            while (($read = $source.Read($buffer, 0, $buffer.Length)) -gt 0) {
                [void]$sha.TransformBlock($buffer, 0, $read, $null, 0)
            }
        } finally { $source.Dispose() }
    }
    [void]$sha.TransformFinalBlock($buffer, 0, 0)
    return (($sha.Hash | ForEach-Object { $_.ToString('x2') }) -join '')
}

# Cut an archive into its parts from the end, so this needs room for one part, not for another copy.
function Split-Archive([string]$Archive) {
    $buffer = New-Object byte[] (4MB)
    $size = (Get-Item -LiteralPath $Archive).Length
    $source = [IO.File]::Open($Archive, 'Open', 'ReadWrite', 'None')
    try {
        for ($n = [int][Math]::Ceiling($size / $partBytes); $n -gt 1; $n--) {
            $start = ($n - 1) * $partBytes
            $source.Position = $start
            $dest = [IO.File]::Create(('{0}.{1:D3}' -f $Archive, $n))
            try {
                while (($read = $source.Read($buffer, 0, $buffer.Length)) -gt 0) { $dest.Write($buffer, 0, $read) }
            } finally { $dest.Dispose() }
            $source.SetLength($start)
        }
    } finally { $source.Dispose() }
    Move-Item -LiteralPath $Archive -Destination "$Archive.001" -Force -ErrorAction Stop
}

if ($StarterArchive) { Export-LockedImage 'ncompute/worker-python:3.12-cpu' $StarterArchive }
if ($EgressArchive) { Export-LockedImage 'ncompute/egress-proxy:1' $EgressArchive }
if ($ReleaseUrl) {
    foreach ($i in $standard | Where-Object { $_.file }) {
        $image = $locked | Where-Object { $_.reference -eq $i.ref }
        if (-not $image) { throw "The release needs the local image $($i.ref)." }
        if ($image['url']) { continue }
        $archive = Join-Path $ReleaseDir $i.file
        $files = @(if (Test-Path -LiteralPath $archive) { $archive } else {
                Get-ChildItem -Path "$archive.0*" -ErrorAction SilentlyContinue | Sort-Object Name | ForEach-Object { $_.FullName }
            })
        if ($files.Count -eq 0 -or $image['archive_sha256'] -ne (Get-Sha256 $files)) {
            $files | ForEach-Object { Remove-Item -LiteralPath $_ -Force }
            Export-LockedImage $i.ref $archive
        }
        if ($image.size -gt $partBytes -and (Test-Path -LiteralPath $archive)) { Split-Archive $archive }
        $image['url'] = "$($ReleaseUrl.TrimEnd('/'))/$($i.file)"
        Write-Host ("  for the release page: {0} ({1:N0} MB)" -f $i.file, ($image.size / 1MB))
    }
}
New-Item -ItemType Directory -Force (Split-Path -Parent $Out) | Out-Null
$json = [ordered]@{ version = 1; images = $locked } | ConvertTo-Json -Depth 5
[IO.File]::WriteAllText($Out, $json, (New-Object Text.UTF8Encoding($false)))
Write-Host "image lock: $Out ($($locked.Count) images)"
exit 0
