# Publish a preview of the app as a ZIP for your own test computers: no installer, no update.
#
#   . .\scripts\dev-env.ps1
#   .\scripts\preview.ps1 -Version 0.6.0-preview.1 -NoPublish              # build the ZIP, try it
#   .\scripts\preview.ps1 -Version 0.6.0-preview.1 -Built -Notes "What to try"   # publish that ZIP
#
# Download, unzip, start Ncompute\nc-desktop.exe. The GitHub release is marked "pre-release":
# installed apps only take the latest release, so nobody is updated to a preview. A later
# release.ps1 -Version 0.6.0 is newer than every 0.6.0-preview.N, so computers that run a
# preview are offered that release.
#
# Uses the engine, job images and image lock that build-desktop.ps1 prepared last.
param(
    [Parameter(Mandatory)][string]$Version,
    [string]$Notes = "",
    [string]$GitHubRepo = "sagar2142/ncompute-releases",
    [switch]$NoPublish,
    # Publish the ZIP of an earlier -NoPublish run as it is, instead of building again.
    [switch]$Built
)
$ErrorActionPreference = "Continue"   # native stderr is not an error (PowerShell 5.1)
$repo = Split-Path -Parent $PSScriptRoot
$tauri = "$repo\apps\desktop\src-tauri"
$bin = "$repo\target\release"
$out = "$repo\release\$Version"
$name = "Ncompute_${Version}_x64.zip"
function Fail($m) { Write-Host "STOP: $m" -ForegroundColor Red; exit 1 }

if ($Version -notmatch '^\d+\.\d+\.\d+-preview\.\d+$') { Fail "the version must look like 1.2.3-preview.1" }
$current = (Get-Content "$tauri\tauri.conf.json" -Raw -Encoding UTF8 | ConvertFrom-Json).version
if ([version]($Version -split '-')[0] -le [version]$current) { Fail "a preview must be of a version newer than the released $current" }
if ($Built -and -not (Test-Path "$out\$name")) { Fail "no $out\$name yet: run without -Built first" }
foreach ($f in "engine\engine-rootfs.tar.gz", "engine\VERSION", "images.lock.json", "python-worker.tar", "egress-proxy.tar") {
    if (-not (Test-Path "$tauri\resources\$f")) { Fail "missing $f (run scripts\build-desktop.ps1 once)" }
}
if (-not $Built -and (Get-Process nc-desktop, nc-agent, nc-control-plane -ErrorAction SilentlyContinue | Where-Object { $_.Path -like "$bin\*" })) {
    Fail "programs from target\release are running (the app, or scripts\lan-host.ps1 -Down)"
}
if (-not $NoPublish) {
    gh auth status 2>&1 | Out-Null
    if ($LASTEXITCODE -ne 0) { Fail "not logged in to GitHub: run  gh auth login" }
    gh release view "v$Version" -R $GitHubRepo 2>&1 | Out-Null
    if ($LASTEXITCODE -eq 0) { Fail "v$Version already exists: choose a higher preview number" }
}

if (-not $Built) {
Write-Host "1/3 programs"
Remove-Item Env:NC_ACCOUNT_SERVER -ErrorAction SilentlyContinue
cargo build --release -p nc-agent -p nc-control-plane
if ($LASTEXITCODE -ne 0) { Fail "agent or control plane build failed" }
New-Item -ItemType Directory -Force "$tauri\binaries" | Out-Null
foreach ($b in "nc-agent", "nc-control-plane") {
    Copy-Item "$bin\$b.exe" "$tauri\binaries\$b-x86_64-pc-windows-msvc.exe" -Force
}
try { & "$repo\scripts\bundle-postgres.ps1" } catch { Fail $_ }
# The version goes in by itself: tauri.conf.json keeps the number of the last release.
New-Item -ItemType Directory -Force $out | Out-Null
[IO.File]::WriteAllText("$out\version.json", "{`"version`":`"$Version`"}")
Push-Location "$repo\apps\desktop"
npx tauri build --no-bundle --config src-tauri/tauri.bundle.json --config "$out\version.json"
$code = $LASTEXITCODE
Pop-Location
Remove-Item "$out\version.json"
if ($code -ne 0) { Fail "app build failed" }

Write-Host "2/3 ZIP"
# Exactly the files the installer would put in its folder, and nothing else from target\release.
$resources = (Get-Content "$tauri\tauri.bundle.json" -Raw | ConvertFrom-Json).bundle.resources.PSObject.Properties.Value
$stage = "$out\Ncompute"
if (Test-Path $stage) { Remove-Item -Recurse -Force $stage }
New-Item -ItemType Directory $stage | Out-Null
foreach ($f in @("nc-desktop.exe", "nc-agent.exe", "nc-control-plane.exe") + $resources) {
    $f = $f.TrimEnd("/").Replace("/", "\")
    $to = Split-Path -Parent "$stage\$f"
    New-Item -ItemType Directory -Force $to | Out-Null
    try { Copy-Item -LiteralPath "$bin\$f" -Destination $to -Recurse -Force -ErrorAction Stop } catch { Fail "could not copy ${f}: $_" }
}
# Rust programs name the source files they were built from, under this user's folder. Blank the
# Windows user name, keeping the length (Latin-1 maps every byte to one character and back).
$latin1 = [Text.Encoding]::GetEncoding(28591)
$user = Split-Path -Leaf $env:USERPROFILE
foreach ($exe in Get-ChildItem "$stage\*.exe") {
    $text = $latin1.GetString([IO.File]::ReadAllBytes($exe.FullName))
    $clean = [regex]::Replace($text, "(?i)(?<=:[\\/]Users[\\/])$([regex]::Escape($user))(?=[\\/])", "x" * $user.Length)
    if ($clean.Length -ne $text.Length) { Fail "$($exe.Name) changed its size" }
    [IO.File]::WriteAllBytes($exe.FullName, $latin1.GetBytes($clean))
}
Remove-Item "$out\$name" -ErrorAction SilentlyContinue
# Windows' own tar writes ZIP files (-a: by the file name).
& "$env:SystemRoot\System32\tar.exe" -a -c -f "$out\$name" -C $out Ncompute
if ($LASTEXITCODE -ne 0) { Fail "could not write $name" }
Remove-Item -Recurse -Force $stage
}
$mb = [math]::Round((Get-Item "$out\$name").Length / 1MB, 1)
$sha = (Get-FileHash "$out\$name" -Algorithm SHA256).Hash
Write-Host "$out\$name ($mb MB)`nSHA-256 $sha"
if ($NoPublish) { Write-Host "not published"; exit 0 }

Write-Host "3/3 GitHub"
$body = @"
$Notes

**This is a preview for testing.** Installed Ncompute apps are not updated to it.

1. Close Ncompute if it is open on this PC (also in the tray, next to the clock).
2. Download ``$name`` below, right-click it, choose *Extract All*.
3. Open the ``Ncompute`` folder and start ``nc-desktop.exe``. Windows may warn about an unknown publisher: *More info* -> *Run anyway*.
4. When Windows asks about network access for ``nc-agent``, allow it.

Needs Windows 10/11, 64-bit. To remove it, close it and delete the folder; the job engine goes with ``wsl --unregister ncompute-engine``.

SHA-256: ``$sha``
"@
[IO.File]::WriteAllText("$out\release-notes.md", $body)
# A draft first: the releases repository locks a release once it is published.
gh release create "v$Version" "$out\$name" -R $GitHubRepo --title "Ncompute $Version" --notes-file "$out\release-notes.md" --prerelease --draft
if ($LASTEXITCODE -eq 0) { gh release edit "v$Version" -R $GitHubRepo --draft=false --prerelease }
if ($LASTEXITCODE -ne 0) { Fail "the GitHub upload failed. A draft may remain on github.com/$GitHubRepo/releases: delete it there and run this again." }
Write-Host "Published: https://github.com/$GitHubRepo/releases/tag/v$Version" -ForegroundColor Green
