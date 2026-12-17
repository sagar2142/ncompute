# Build the Ncompute desktop installer (NSIS, per user, no administrator rights) with:
#   - the agent, control plane and PostgreSQL runtime for desktop LAN hosting,
#   - the Ncompute engine root filesystem (scripts\build-engine.ps1, ADR-0017),
#   - images.lock.json and its pinned Python worker and egress proxy archives.
#
#   . .\scripts\dev-env.ps1; .\scripts\build-desktop.ps1 [-RebuildEngine]
#
# -ReleaseUrl (from release.ps1) also prepares the other job images for the release page
# (release\ai-runtime); without it the app gets them from computers of the group only.
#
# Output: target\release\bundle\nsis\Ncompute_<version>_x64-setup.exe
param([switch]$RebuildEngine, [string]$ReleaseUrl = "")
$ErrorActionPreference = "Continue"   # native stderr is not an error (PowerShell 5.1)
$repo = Split-Path -Parent $PSScriptRoot
$tauri = "$repo\apps\desktop\src-tauri"
function Fail($m) { Write-Host "STOP: $m" -ForegroundColor Red; exit 1 }

Write-Host "1/4 agent and LAN host (release)"
cargo build --release -p nc-agent -p nc-control-plane
if ($LASTEXITCODE -ne 0) { Fail "agent or control plane build failed" }
New-Item -ItemType Directory -Force "$tauri\binaries" | Out-Null
foreach ($binary in @("nc-agent", "nc-control-plane")) {
    $copy = "$tauri\binaries\$binary-x86_64-pc-windows-msvc.exe"
    Copy-Item "$repo\target\release\$binary.exe" $copy -Force
    # The app's own program: beforeBundleCommand in tauri.bundle.json.
    & "$repo\scripts\blank-user-name.ps1" $copy
    if ($LASTEXITCODE -ne 0) { Fail "could not blank the user name in $binary" }
}
try { & "$repo\scripts\bundle-postgres.ps1" } catch { Fail $_ }

Write-Host "2/4 engine"
if ($RebuildEngine -or -not (Test-Path "$tauri\resources\engine\engine-rootfs.tar.gz")) {
    & "$repo\scripts\build-engine.ps1"
    if ($LASTEXITCODE -ne 0) { Fail "engine build failed" }
}

Write-Host "3/4 image lock, Python, PyTorch (processor) and Node.js workers, egress proxy"
# Without Docker's build record: it holds the time, so an unchanged image would get a new id with every
# release (and every computer would download it again), and the address of the private source repository.
docker build --provenance=false --file "$repo\deploy\docker\worker-python\Dockerfile" --tag "ncompute/worker-python:3.12-cpu" $repo
if ($LASTEXITCODE -ne 0) { Fail "Python worker image build failed" }
# Not bundled, only pinned: computers get them from one in their group that has them, or from the
# release page. The large PyTorch image for NVIDIA cards changes only with build-ai-runtime.ps1.
docker build --provenance=false --file "$repo\deploy\docker\worker-node\Dockerfile" --tag "ncompute/worker-node:26" $repo
if ($LASTEXITCODE -ne 0) { Fail "Node.js worker image build failed" }
docker build --provenance=false --file "$repo\deploy\docker\worker-pytorch\Dockerfile" --tag "ncompute/worker-pytorch:2.14.1-cpu" $repo
if ($LASTEXITCODE -ne 0) { Fail "PyTorch worker image build failed" }
docker build --provenance=false --file "$repo\deploy\docker\egress-proxy\Dockerfile" --tag "ncompute/egress-proxy:1" $repo
if ($LASTEXITCODE -ne 0) { Fail "egress proxy image build failed" }
try {
    & "$repo\scripts\image-lock.ps1" -StarterArchive "$tauri\resources\python-worker.tar" `
        -EgressArchive "$tauri\resources\egress-proxy.tar" -ReleaseUrl $ReleaseUrl
} catch { Fail $_ }
if ($LASTEXITCODE -ne 0) { Fail "could not prepare job environments" }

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
# npx, not "npm run tauri --": PowerShell 7's npm.ps1 drops the "--", and npm then takes --config itself.
npx tauri build --config src-tauri/tauri.bundle.json
$code = $LASTEXITCODE
Pop-Location
Remove-Item Env:TAURI_SIGNING_PRIVATE_KEY, Env:TAURI_SIGNING_PRIVATE_KEY_PASSWORD -ErrorAction SilentlyContinue
if ($code -ne 0) { Fail "installer build failed" }
$setup = Get-ChildItem "$repo\target\release\bundle\nsis\*-setup.exe" | Sort-Object LastWriteTime -Descending | Select-Object -First 1
$mb = [math]::Round($setup.Length / 1MB, 1)
Write-Host ""
Write-Host "Installer: $($setup.FullName) ($mb MB)" -ForegroundColor Green
