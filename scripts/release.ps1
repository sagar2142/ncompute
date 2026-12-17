# Publish a signed app release (ADR-0020). Every installed Ncompute app finds it, checks your
# signature, and updates itself; new users download the installer from the release page.
#
#   . .\scripts\dev-env.ps1
#   .\scripts\release.ps1 -Version 0.1.5 -Notes "What changed, in one or two sentences"
#
# GitHub access uses the GitHub CLI and its own login (one-time: winget install --id GitHub.cli,
# then gh auth login); this script never handles your GitHub login itself.
#
# Steps: checks first (the update key is the one installed apps accept, GitHub is logged in, the
# releases repository is public and not empty, the version is not released yet), sets the app
# version, builds and signs the installer (scripts\build-desktop.ps1 with your key from
# %USERPROFILE%\.ncompute\updater), writes release\<version>\ (installer,
# signature, latest.json), then publishes it:
#   - online: a GitHub release v<version> in the public releases-only repository (every
#     installed app checks its latest release; the page is where new users download);
#   - to the group host's updates folder (scripts\lan-host.ps1 serves it on the home network).
# -NoGitHub skips the online release (group host only); -NoPublish only builds.
# -Built publishes what an earlier -NoPublish run built, byte for byte: build, install and try that
# installer, then publish it. A published release cannot be changed any more.
# Job images the installer does not carry (PyTorch, Node.js) go up with the release too, unless an
# earlier release has the same build (deploy\docker\published.json, which this updates: commit it).
# -ExtraFiles attaches more files. Published releases are immutable, so every file must go up with
# the release itself.
# -NewKey when the update key was replaced since the last release: the release page then says that
# earlier versions cannot update themselves to this one (they refuse the new key).
# -AccountServer https://... builds the release with your Ncompute account server switched on
# (ADR-0022): users can connect an existing account under Settings. Leave it out
# to keep the switch off (the default); every later release must pass it again to keep it on.
param(
    [Parameter(Mandatory)][string]$Version,
    [string]$Notes = "",
    [string]$GitHubRepo = "sagar2142/ncompute-releases",
    [string]$UpdatesDir = "C:\dev\ncompute-lan\updates",
    [switch]$NoGitHub,
    [switch]$NoPublish,
    [switch]$Built,
    [switch]$NewKey,
    [string]$AccountServer,
    [string[]]$ExtraFiles = @()
)
$ErrorActionPreference = "Continue"   # native stderr is not an error (PowerShell 5.1)
$repo = Split-Path -Parent $PSScriptRoot
$conf = "$repo\apps\desktop\src-tauri\tauri.conf.json"
function Fail($m) { Write-Host "STOP: $m" -ForegroundColor Red; exit 1 }

if ($Version -notmatch '^\d+\.\d+\.\d+$') { Fail "the version must look like 1.2.3" }
$current = (Get-Content $conf -Raw -Encoding UTF8 | ConvertFrom-Json).version
$out = "$repo\release\$Version"
$name = "Ncompute_${Version}_x64-setup.exe"
if ($Built) {
    if ($NoPublish) { Fail "-Built publishes; leave -NoPublish out" }
    if ($AccountServer) { Fail "-AccountServer is compiled in: give it to the -NoPublish run" }
    if ($Version -ne $current) { Fail "the app is at version $current, not ${Version}: run without -Built" }
    foreach ($f in @($name, "$name.sig", "images.lock.json")) {
        if (-not (Test-Path -LiteralPath "$out\$f" -PathType Leaf)) { Fail "no $out\$f yet: run with -NoPublish first" }
    }
} elseif ([version]$Version -le [version]$current) { Fail "version $Version must be newer than the current $current" }
$online = -not $NoGitHub -and -not $NoPublish
# The wrong key makes a release that every installed app refuses, and it could not be taken back.
& "$repo\scripts\check-update-key.ps1"
if ($LASTEXITCODE -ne 0) { exit 1 }
# Check extra files now, not after a 10-minute build: a published release cannot take more files.
foreach ($f in $ExtraFiles) {
    if (-not (Test-Path -LiteralPath $f -PathType Leaf)) { Fail "extra file not found: $f" }
    if ((Get-Item -LiteralPath $f).Length -ge 2GB) { Fail "GitHub takes files under 2 GiB: $f" }
}
if ($ExtraFiles.Count -gt 0 -and -not $online) { Write-Host "Note: -ExtraFiles only go to the GitHub release, which this run skips." -ForegroundColor Yellow }
if ($AccountServer) {
    $accountUri = $null
    if (-not [uri]::TryCreate($AccountServer, [UriKind]::Absolute, [ref]$accountUri) -or
        $accountUri.Scheme -ne 'https' -or -not $accountUri.Host -or
        $accountUri.UserInfo -or $accountUri.Query -or $accountUri.Fragment) {
        Fail "-AccountServer must be an HTTPS address with a public certificate, e.g. https://accounts.example.com"
    }
}

# GitHub before the 10-minute build, so a missing setup stops at once (docs/runbooks/releasing-updates.md).
if ($online) {
    if (-not (Get-Command gh -ErrorAction SilentlyContinue)) { Fail "the GitHub CLI is not installed: run  winget install --id GitHub.cli  then open a new PowerShell and run  gh auth login" }
    gh auth status 2>&1 | Out-Null
    if ($LASTEXITCODE -ne 0) { Fail "not logged in to GitHub: run  gh auth login" }
    $info = gh repo view $GitHubRepo --json visibility,isEmpty 2>$null | ConvertFrom-Json
    if (-not $info) { Fail "repository $GitHubRepo not found or not accessible with your GitHub login" }
    if ($info.visibility -ne "PUBLIC") { Fail "$GitHubRepo must be public, or installed apps cannot download updates" }
    if ($info.isEmpty) { Fail "$GitHubRepo is empty: add a README file on github.com (a release needs one commit)" }
    gh release view "v$Version" -R $GitHubRepo 2>&1 | Out-Null
    if ($LASTEXITCODE -eq 0) { Fail "release v$Version already exists on ${GitHubRepo}: choose a higher version" }
    Write-Host "GitHub: $GitHubRepo is ready"
}

$hostStopped = $false
function Restore-Host {
    if ($script:hostStopped) {
        Write-Host "starting the group host again"
        & "$repo\scripts\lan-host.ps1" | Select-String -Pattern "hosting|STOP" | ForEach-Object { Write-Host "  $_" }
    }
}
function Undo-Version {
    if (-not $Built) { [IO.File]::WriteAllText($conf, $text.Replace("`"version`": `"$Version`"", "`"version`": `"$current`"")) }
}
$base = "https://github.com/$GitHubRepo/releases/download/v$Version"
$environments = "$repo\release\ai-runtime"

if (-not $Built) {
    # Account server switch: compiled into the agent (ADR-0022).
    if ($AccountServer) {
        $env:NC_ACCOUNT_SERVER = $accountUri.AbsoluteUri.TrimEnd('/')
        Write-Host "account server: $env:NC_ACCOUNT_SERVER (switched ON in this release)" -ForegroundColor Yellow
    } else {
        Remove-Item Env:NC_ACCOUNT_SERVER -ErrorAction SilentlyContinue
        Write-Host "account server: off (users join with a join code)"
    }

    # The app version lives in tauri.conf.json (the updater compares it with latest.json).
    $text = Get-Content $conf -Raw -Encoding UTF8
    $text = [regex]::Replace($text, '"version":\s*"[^"]+"', "`"version`": `"$Version`"", 1)
    [IO.File]::WriteAllText($conf, $text)
    Write-Host "app version $current -> $Version"

    # The group host (scripts\lan-host.ps1) runs the agent from target\release. Should Windows
    # refuse to replace it while it runs, stop the host for the build and start it again after.
    cargo build --release -p nc-agent -p nc-control-plane 2>&1 | Select-Object -Last 2 | Out-Null
    if ($LASTEXITCODE -ne 0) {
        $hostAgent = Get-Process nc-agent, nc-control-plane -ErrorAction SilentlyContinue | Where-Object { $_.Path -like "$repo\target\*" }
        if ($hostAgent) {
            Write-Host "the group host is using the agent being rebuilt: stopping it while building (about 10 minutes)"
            & "$repo\scripts\lan-host.ps1" -Down | Out-Null
            $hostStopped = $true
            cargo build --release -p nc-agent -p nc-control-plane 2>&1 | Select-Object -Last 3 | Out-Host
        }
        if ($LASTEXITCODE -ne 0) { Undo-Version; Restore-Host; Fail "agent or control plane build failed (version set back to $current)" }
    }

    & "$repo\scripts\build-desktop.ps1" -ReleaseUrl $(if ($NoGitHub) { "" } else { $base })
    if ($LASTEXITCODE -ne 0) {
        Undo-Version
        Restore-Host
        Fail "build failed (version set back to $current)"
    }

    $setup = "$repo\target\release\bundle\nsis\$name"
    if (-not (Test-Path $setup) -or -not (Test-Path "$setup.sig")) { Undo-Version; Restore-Host; Fail "missing $name or its signature $name.sig" }
    New-Item -ItemType Directory -Force $out | Out-Null
    Copy-Item $setup, "$setup.sig" $out -Force
    # The list of job images that is inside this installer (-Built checks the files against it).
    Copy-Item "$repo\apps\desktop\src-tauri\resources\images.lock.json" $out -Force
}

# The job images the app expects on this release's page, and their files.
$lock = Get-Content "$out\images.lock.json" -Raw | ConvertFrom-Json
$new = @($lock.images | Where-Object { $_.url -like "$base/*" })
$imageFiles = @()
foreach ($image in $new) {
    $file = Join-Path $environments ($image.url -split '/')[-1]
    $parts = @(Get-ChildItem -Path "$file.0*" -ErrorAction SilentlyContinue | Sort-Object Name | ForEach-Object { $_.FullName })
    $found = @(if (Test-Path -LiteralPath $file) { $file } else { $parts })
    $bytes = ($found | ForEach-Object { (Get-Item -LiteralPath $_).Length } | Measure-Object -Sum).Sum
    if ($bytes -ne $image.size) { Undo-Version; Restore-Host; Fail "the files of $($image.reference) in $environments are not complete (version set back to $current)" }
    $imageFiles += $found
}

$setup = "$out\$name"
& "$repo\scripts\check-update-key.ps1" -Signature "$setup.sig"
if ($LASTEXITCODE -ne 0) { Undo-Version; Restore-Host; Fail "the signature is not from the key that installed apps accept (version set back to $current)" }
# One manifest for both channels: the group host's agent relay keeps only the file name.
$manifest = [ordered]@{
    version   = $Version
    notes     = $Notes
    pub_date  = (Get-Date).ToUniversalTime().ToString("yyyy-MM-ddTHH:mm:ssZ")
    platforms = [ordered]@{
        "windows-x86_64" = [ordered]@{
            signature = (Get-Content "$setup.sig" -Raw).Trim()
            url       = "https://github.com/$GitHubRepo/releases/download/v$Version/$name"
        }
    }
}
$json = $manifest | ConvertTo-Json -Depth 5
[IO.File]::WriteAllText("$out\latest.json", $json)
$mb = [math]::Round((Get-Item $setup).Length / 1MB, 1)
$sha = (Get-FileHash "$out\$name" -Algorithm SHA256).Hash

if ($NoPublish) {
    Write-Host ""
    Write-Host "Release $Version ($mb MB) is ready in $out (not published)" -ForegroundColor Green
    Write-Host "Try it, then publish the same files: .\scripts\release.ps1 -Version $Version -Built -Notes `"...`""
    Restore-Host
    exit 0
}

# Group host (home network).
New-Item -ItemType Directory -Force $UpdatesDir | Out-Null
Copy-Item "$out\$name", "$out\$name.sig" $UpdatesDir -Force
# latest.json last, and atomically: devices never see a release whose file is missing.
[IO.File]::WriteAllText("$UpdatesDir\latest.json.tmp", $json)
Move-Item -Force "$UpdatesDir\latest.json.tmp" "$UpdatesDir\latest.json"
Get-ChildItem $UpdatesDir -Filter "Ncompute_*_x64-setup.exe*" | Where-Object { $_.Name -notlike "Ncompute_${Version}_*" } | Remove-Item -Force
Write-Host ""
Write-Host "Released $Version ($mb MB) to the group host." -ForegroundColor Green

# Online (GitHub release; installed apps check the latest one).
if ($online) {
    $installed = if ($NewKey) { "Already installed, or using a preview? Close Ncompute (also next to the clock) and run this installer once: earlier versions cannot update themselves to this one. From then on, Ncompute updates itself." } else { "Already installed? Ncompute updates itself." }
    $body = @"
$Notes

**Install:** download ``$name`` below and run it (Windows 10/11, 64-bit; no administrator rights needed).

$installed

Windows may warn about an unknown publisher: choose *More info* -> *Run anyway*.

SHA-256 of the installer: ``$sha``
"@
    $notesFile = "$out\release-notes.md"
    [IO.File]::WriteAllText($notesFile, $body)
    $total = $mb + [math]::Round((($imageFiles | ForEach-Object { (Get-Item -LiteralPath $_).Length } | Measure-Object -Sum).Sum) / 1MB)
    Write-Host "uploading to GitHub ($GitHubRepo, $total MB)..."
    # A draft first: installed apps only see the release once all its files are there. Every file
    # goes up while it is a draft, because the releases repository locks a release once published.
    gh release create "v$Version" "$out\$name" "$out\$name.sig" "$out\latest.json" @imageFiles @ExtraFiles -R $GitHubRepo --title "Ncompute $Version" --notes-file $notesFile --draft
    if ($LASTEXITCODE -eq 0) { gh release edit "v$Version" -R $GitHubRepo --draft=false --latest }
    if ($LASTEXITCODE -ne 0) {
        Restore-Host
        Fail "the GitHub upload failed (the group host has the release). A draft may remain on github.com/$GitHubRepo/releases: delete it and run release.ps1 again with a higher version."
    }
    if ($new.Count -gt 0) {
        # From now on these builds are downloaded from this release.
        $record = "$repo\deploy\docker\published.json"
        $references = @($new | ForEach-Object { $_.reference })
        $kept = @((Get-Content $record -Raw | ConvertFrom-Json).images | Where-Object { $references -notcontains $_.reference })
        $json = [ordered]@{ images = @($kept) + @($new) } | ConvertTo-Json -Depth 5
        [IO.File]::WriteAllText($record, "$json`n")
    }
    Write-Host "Released $Version online: https://github.com/$GitHubRepo/releases/tag/v$Version" -ForegroundColor Green
    Write-Host "Download page for new users: https://github.com/$GitHubRepo/releases/latest"
}
if ($NewKey) {
    Write-Host "Computers with an earlier version: download and run the installer there once (new update key)."
} else {
    Write-Host "Installed apps find it at their next check (at start and every 4 hours, or Settings > About & updates > Check now)."
}
Restore-Host
Remove-Item Env:NC_ACCOUNT_SERVER -ErrorAction SilentlyContinue
