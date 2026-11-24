# Store the MongoDB connection string the group host copies account activity to (ADR-0021),
# encrypted for this Windows user (DPAPI) in %USERPROFILE%\.ncompute\mongodb-uri.dpapi.
# It never goes into the repository, the app installer, a log or the command line.
#
#   .\scripts\set-mongodb.ps1            # asks for it (what you paste is not shown)
#   .\scripts\set-mongodb.ps1 -Remove    # stop copying (from the next group host start)
#
# Then restart the group host: .\scripts\lan-host.ps1
param(
    [switch]$Remove,
    # Read it from $env:NC_MONGODB_URI instead of asking (for automation); the variable is
    # cleared afterwards.
    [switch]$FromEnv
)
$ErrorActionPreference = "Stop"
$dir = Join-Path $env:USERPROFILE ".ncompute"
$file = Join-Path $dir "mongodb-uri.dpapi"

if ($Remove) {
    Remove-Item $file -ErrorAction SilentlyContinue
    Write-Host "Removed. The group host stops copying accounts to MongoDB at its next start."
    return
}

New-Item -ItemType Directory -Force $dir | Out-Null
if ($FromEnv) {
    if (-not $env:NC_MONGODB_URI) { Write-Host "STOP: NC_MONGODB_URI is not set" -ForegroundColor Red; exit 1 }
    $secure = ConvertTo-SecureString $env:NC_MONGODB_URI -AsPlainText -Force
    Remove-Item Env:NC_MONGODB_URI
} else {
    $secure = Read-Host -AsSecureString "MongoDB connection string (mongodb+srv://...)"
}

# Check its form without printing it.
$bstr = [Runtime.InteropServices.Marshal]::SecureStringToBSTR($secure)
$plain = [Runtime.InteropServices.Marshal]::PtrToStringBSTR($bstr)
[Runtime.InteropServices.Marshal]::ZeroFreeBSTR($bstr)
$ok = $plain -match '^mongodb(\+srv)?://[^@/\s]+@[^/\s]+'
$server = if ($ok) { ($plain -replace '^mongodb(\+srv)?://[^@]+@', '' -split '[/?]')[0] } else { "" }
$plain = $null
if (-not $ok) { Write-Host "STOP: that does not look like mongodb+srv://user:password@cluster.../" -ForegroundColor Red; exit 1 }

$secure | ConvertFrom-SecureString | Set-Content -Encoding ascii $file
icacls $file /inheritance:r /grant:r "$($env:USERNAME):F" | Out-Null
Write-Host "Saved, encrypted for $env:USERNAME (server $server, database ncompute)." -ForegroundColor Green
Write-Host "Restart the group host to use it: .\scripts\lan-host.ps1"
