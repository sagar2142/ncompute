# Dot-source in a PowerShell session to get the Ncompute toolchain on PATH:
#   . .\scripts\dev-env.ps1
# Adds cargo, refreshes Machine/User PATH (protoc, cmake installed by winget) and sets
# sane defaults for local development.

$machine = [System.Environment]::GetEnvironmentVariable("Path", "Machine")
$user = [System.Environment]::GetEnvironmentVariable("Path", "User")
$env:Path = "$env:USERPROFILE\.cargo\bin;$machine;$user"

if (-not $env:PROTOC) {
    $protoc = Get-Command protoc -ErrorAction SilentlyContinue
    if ($protoc) { $env:PROTOC = $protoc.Source }
}

if (-not $env:RUST_LOG) { $env:RUST_LOG = "info,nc=debug" }
$env:CARGO_TERM_COLOR = "always"

# Disk-constrained dev machines: incremental caches grow by GBs. Set to 1 to re-enable.
if (-not $env:CARGO_INCREMENTAL) { $env:CARGO_INCREMENTAL = "0" }
