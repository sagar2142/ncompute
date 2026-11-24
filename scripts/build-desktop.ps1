# Build the Ncompute desktop installer (NSIS, per user, no administrator rights) with:
#   - the agent (release build) as the app's sidecar,
#   - the Ncompute engine root filesystem (scripts\build-engine.ps1, ADR-0017),
#   - images.lock.json: the standard job images on this machine, pinned by image id.
#
#   . .\scripts\dev-env.ps1; .\scripts\build-desktop.ps1 [-RebuildEngine]
#
# Output: target\release\bundle\nsis\Ncompute_<version>_x64-setup.exe
param([switch]$RebuildEngine)
$ErrorActionPreference = "Continue"   # native stderr is not an error (PowerShell 5.1)
$repo = Split-Path -Parent $PSScriptRoot
$tauri = "$repo\apps\desktop\src-tauri"
function Fail($m) { Write-Host "STOP: $m" -ForegroundColor Red; exit 1 }

Write-Host "1/4 agent (release)"
cargo build --release -p nc-agent
if ($LASTEXITCODE -ne 0) { Fail "agent build failed" }
New-Item -ItemType Directory -Force "$tauri\binaries" | Out-Null
Copy-Item "$repo\target\release\nc-agent.exe" "$tauri\binaries\nc-agent-x86_64-pc-windows-msvc.exe" -Force

Write-Host "2/4 engine"
if ($RebuildEngine -or -not (Test-Path "$tauri\resources\engine\engine-rootfs.tar.gz")) {
    & "$repo\scripts\build-engine.ps1"
    if ($LASTEXITCODE -ne 0) { Fail "engine build failed" }
}

Write-Host "3/4 image lock"
& "$repo\scripts\image-lock.ps1"
if ($LASTEXITCODE -ne 0) { Fail "no image lock" }

Write-Host "4/4 installer (signed for updates, ADR-0020)"
# The update signing key stays in the developer's user folder; its password is stored
# DPAPI-protected for this Windows user and decrypted only for the build.
$keyFile = Join-Path $env:USERPROFILE ".ncompute\updater\ncompute-updater.key"
$pwFile = "$keyFile.password.dpapi"
if (-not (Test-Path $keyFile) -or -not (Test-Path $pwFile)) { Fail "no update signing key at $keyFile (docs/runbooks/releasing-updates.md)" }
$env:TAURI_SIGNING_PRIVATE_KEY = (Get-Content $keyFile -Raw).Trim()
$secure = Get-Content $pwFile | ConvertTo-SecureString
$bstr = [Runtime.InteropServices.Marshal]::SecureStringToBSTR($secure)
$env:TAURI_SIGNING_PRIVATE_KEY_PASSWORD = [Runtime.InteropServices.Marshal]::PtrToStringBSTR($bstr)
[Runtime.InteropServices.Marshal]::ZeroFreeBSTR($bstr)
if ($env:NC_UPDATE_URL) { Write-Host "  online update address: $env:NC_UPDATE_URL" } else { Write-Host "  online updates: GitHub releases of sagar2142/ncompute-releases (default), plus the group host" }
Push-Location "$repo\apps\desktop"
npm run tauri -- build --config src-tauri/tauri.bundle.json
$code = $LASTEXITCODE
Pop-Location
Remove-Item Env:TAURI_SIGNING_PRIVATE_KEY, Env:TAURI_SIGNING_PRIVATE_KEY_PASSWORD -ErrorAction SilentlyContinue
if ($code -ne 0) { Fail "installer build failed" }
$setup = Get-ChildItem "$repo\target\release\bundle\nsis\*-setup.exe" | Sort-Object LastWriteTime -Descending | Select-Object -First 1
$mb = [math]::Round($setup.Length / 1MB, 1)
Write-Host ""
Write-Host "Installer: $($setup.FullName) ($mb MB)" -ForegroundColor Green
