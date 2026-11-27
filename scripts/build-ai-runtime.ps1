# Build the optional CUDA environment and pin the exported archive for the desktop engine.
# Run from PowerShell with Docker ready. This does not build an app installer.
param(
    [string]$Archive = "",
    [switch]$ReleaseParts
)

$ErrorActionPreference = "Continue"
$repo = Split-Path -Parent $PSScriptRoot
if (-not $Archive) {
    $Archive = Join-Path $repo "release\ai-runtime\Ncompute-PyTorch_2.14.1-cu130.tar"
}

docker build --file "$repo\deploy\docker\worker-pytorch-cuda\Dockerfile" `
    --build-arg TORCH_VERSION=2.14.1 --build-arg TORCH_WHEEL=cu130 `
    --tag "ncompute/worker-pytorch:2.14.1-cu130" $repo
if ($LASTEXITCODE -ne 0) { throw "PyTorch CUDA runtime build failed." }

& "$PSScriptRoot\image-lock.ps1" -CudaArchive $Archive
if ($LASTEXITCODE -ne 0) { throw "PyTorch CUDA runtime export failed." }
Write-Host "Runtime archive: $Archive"

if ($ReleaseParts) {
    # GitHub permits files under 2 GiB. Keep each part at 1900 MiB and use the same
    # size in the agent so it can validate each file before reassembling the archive.
    $partBytes = 1900MB
    $absolute = (Resolve-Path -LiteralPath $Archive -ErrorAction Stop).Path
    $buffer = New-Object byte[] (4MB)
    $source = [IO.File]::OpenRead($absolute)
    try {
        for ($index = 1; $source.Position -lt $source.Length; $index++) {
            $remaining = [Math]::Min([long]$partBytes, $source.Length - $source.Position)
            $path = '{0}.{1:D3}' -f $absolute, $index
            $temp = "$path.$PID.tmp"
            try {
                $dest = [IO.File]::Create($temp)
                try {
                    while ($remaining -gt 0) {
                        $read = $source.Read($buffer, 0, [int][Math]::Min($buffer.Length, $remaining))
                        if ($read -le 0) { throw "The runtime archive ended early." }
                        $dest.Write($buffer, 0, $read)
                        $remaining -= $read
                    }
                } finally {
                    $dest.Dispose()
                }
                Move-Item -LiteralPath $temp -Destination $path -Force -ErrorAction Stop
                Write-Host "Release part: $path"
            } finally {
                if (Test-Path -LiteralPath $temp) { Remove-Item -LiteralPath $temp -Force }
            }
        }
    } finally {
        $source.Dispose()
    }
}
