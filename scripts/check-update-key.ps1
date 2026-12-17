# Installed apps accept an update only if it is signed with the key whose public half is built into
# them (ADR-0020), and a published release cannot be changed. So release.ps1 stops when this PC's
# key is another one. Compares key numbers, which are public; never opens the private key.
#   check-update-key.ps1                      this PC's key (its .pub file) against the app's
#   check-update-key.ps1 -Signature <x.sig>   the key that made a signature against the app's
param(
    [string]$Signature = "",
    [string]$PublicKey = (Join-Path $env:USERPROFILE ".ncompute\updater\ncompute-updater.key.pub"),
    [string]$Config = (Join-Path (Split-Path -Parent $PSScriptRoot) "apps\desktop\src-tauri\tauri.conf.json")
)
$ErrorActionPreference = "Stop"
# Tauri keeps minisign files as one base64 line. Their second line is base64 too: two letters for
# the method, then the key's number (8 bytes, lowest first), then the key or signature itself.
function Get-KeyNumber([string]$Text) {
    $lines = [Text.Encoding]::UTF8.GetString([Convert]::FromBase64String($Text.Trim())) -split "`r?`n"
    $number = [Convert]::FromBase64String($lines[1].Trim())[2..9]
    [array]::Reverse($number)
    return -join ($number | ForEach-Object { $_.ToString("X2") })
}
try {
    $app = Get-KeyNumber (Get-Content -LiteralPath $Config -Raw -Encoding UTF8 | ConvertFrom-Json).plugins.updater.pubkey
    $file = if ($Signature) { $Signature } else { $PublicKey }
    if (-not (Test-Path -LiteralPath $file)) { Write-Host "STOP: not found: $file (docs/runbooks/releasing-updates.md, Your signing key)" -ForegroundColor Red; exit 1 }
    $mine = Get-KeyNumber (Get-Content -LiteralPath $file -Raw)
} catch { Write-Host "STOP: could not read the update key's number: $_" -ForegroundColor Red; exit 1 }
if ($mine -ne $app) {
    $what = if ($Signature) { "the installer is signed with key $mine" } else { "the update key on this PC is $mine" }
    Write-Host "STOP: $what, but installed apps only accept $app. They would refuse this release. Release from the PC that has key $app, or copy that key here (docs/runbooks/releasing-updates.md, Your signing key)." -ForegroundColor Red
    exit 1
}
Write-Host "update key: $app, the one installed apps accept"
exit 0
