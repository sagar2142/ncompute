# Host a group from this computer (Device A) for a two-computer test on one network:
# the control plane over HTTPS with its own key (ADR-0018), agent A sharing this computer
# and offering the pinned job environments (ADR-0017), a group, and a JOIN CODE for the
# other computer, which only needs the Ncompute app (docs/runbooks/two-device-test.md).
#
#   . .\scripts\dev-env.ps1; .\scripts\lan-host.ps1 [-Gpu] [-Fresh]
#   .\scripts\lan-host.ps1 -Down
param(
    [string]$Root = "C:\dev\ncompute-lan",
    [string]$Database = "nc_lan",
    [string]$Ip,
    [switch]$Gpu,
    [switch]$Fresh,
    [switch]$Down,
    # Dry run on one computer: skip the firewall rules (no administrator prompt).
    [switch]$NoFirewall
)
$ErrorActionPreference = "Continue"   # native stderr is not an error (PowerShell 5.1)
$repo = Split-Path -Parent $PSScriptRoot
$cp = "$repo\target\release\nc-control-plane.exe"
$ag = "$repo\target\release\nc-agent.exe"
$lock = "$repo\apps\desktop\src-tauri\resources\images.lock.json"
function Fail($m) { Write-Host "STOP: $m" -ForegroundColor Red; exit 1 }

Get-Process nc-control-plane, nc-agent -ErrorAction SilentlyContinue |
    Where-Object { $_.Path -like "$repo\target\*" } | Stop-Process -Force -ErrorAction SilentlyContinue
if ($Down) { Write-Host "stopped"; return }

$power = Get-CimInstance -Namespace root/wmi -ClassName BatteryStatus -ErrorAction SilentlyContinue | Select-Object -First 1
if ($power -and -not $power.PowerOnline) { Write-Host "Note: on battery. Tests need both laptops plugged in (work is refused on battery)." -ForegroundColor Yellow }
if (Get-NetUDPEndpoint -LocalPort 47620 -ErrorAction SilentlyContinue) { Fail "UDP 47620 is in use (is the Ncompute app open on this computer? close it first)." }

cargo build --release -p nc-control-plane -p nc-agent
if ($LASTEXITCODE -ne 0) { Fail "build failed" }
if (-not (Test-Path $lock)) {
    & "$repo\scripts\image-lock.ps1"
    if ($LASTEXITCODE -ne 0) { Fail "no image lock" }
}

if (-not $Ip) {
    $Ip = (Get-NetIPConfiguration | Where-Object { $_.IPv4DefaultGateway -and $_.NetAdapter.Status -eq "Up" } |
        Select-Object -First 1).IPv4Address.IPAddress
}
if (-not $Ip) { Fail "could not find this computer's LAN address; pass -Ip 192.168.x.y" }
$url = "https://${Ip}:47700"

docker compose -f "$repo\deploy\compose\dev.yml" up -d postgres 2>$null | Out-Null
function Psql($sql) { docker exec ncompute-postgres psql -q -U ncompute -d ncompute -tAc $sql 2>$null }
if ($Fresh) { Psql "DROP DATABASE IF EXISTS $Database WITH (FORCE)" | Out-Null }
if ("$(Psql "SELECT 1 FROM pg_database WHERE datname = '$Database'")".Trim() -ne "1") { Psql "CREATE DATABASE $Database" | Out-Null }
if ("$(Psql "SELECT 1 FROM pg_database WHERE datname = '$Database'")".Trim() -ne "1") { Fail "could not create database $Database (is Docker running?)" }
if ($Fresh -and (Test-Path $Root)) { Remove-Item -Recurse -Force $Root }
New-Item -ItemType Directory -Force "$Root\logs" | Out-Null

# Firewall: the control plane (TCP 47700) and agent A (UDP 47620), local network only.
$rules = @(
    @{ n = "Ncompute control plane (LAN test)"; p = "TCP"; port = 47700; exe = $cp },
    @{ n = "Ncompute agent A (LAN test)"; p = "UDP"; port = 47620; exe = $ag }
)
$missing = $rules | Where-Object { -not (Get-NetFirewallRule -DisplayName $_.n -ErrorAction SilentlyContinue) }
if ($missing -and -not $NoFirewall) {
    $cmd = ($missing | ForEach-Object { "New-NetFirewallRule -DisplayName '$($_.n)' -Direction Inbound -Protocol $($_.p) -LocalPort $($_.port) -Program '$($_.exe)' -RemoteAddress LocalSubnet -Action Allow -Profile Any | Out-Null" }) -join "; "
    Write-Host "Windows will ask for administrator approval for the firewall rules."
    Start-Process powershell -Verb RunAs -Wait -ArgumentList "-NoProfile", "-Command", $cmd
}

$tlsDir = "$Root\cp-tls"
$env:NC_DATABASE_URL = "postgres://ncompute:ncompute@127.0.0.1:55432/$Database"
# Account activity copy to the developer's MongoDB (ADR-0021): the connection string is stored
# DPAPI-encrypted by scripts\set-mongodb.ps1 and handed to the control plane in its environment
# only (never on its command line, never logged).
$mongoFile = Join-Path $env:USERPROFILE ".ncompute\mongodb-uri.dpapi"
if (Test-Path $mongoFile) {
    $mongoBstr = [Runtime.InteropServices.Marshal]::SecureStringToBSTR((Get-Content $mongoFile | ConvertTo-SecureString))
    $env:NC_MONGODB_URI = [Runtime.InteropServices.Marshal]::PtrToStringBSTR($mongoBstr)
    [Runtime.InteropServices.Marshal]::ZeroFreeBSTR($mongoBstr)
}

# App updates published with scripts\release.ps1 are offered to the group from here (ADR-0020).
$updates = "$Root\updates"
New-Item -ItemType Directory -Force $updates | Out-Null
Start-Process -FilePath $cp -WindowStyle Hidden -ArgumentList "--bind", "0.0.0.0:47700", "--lease-ttl-s", "15", "--lease-grace-s", "5", "--tls-dir", "`"$tlsDir`"", "--updates-dir", "`"$updates`"" `
    -RedirectStandardOutput "$Root\logs\cp.log" -RedirectStandardError "$Root\logs\cp.err.log"
Remove-Item Env:NC_MONGODB_URI -ErrorAction SilentlyContinue
for ($i = 0; -not (Test-Path "$tlsDir\pin.txt"); $i++) { if ($i -gt 60) { Fail "control plane did not start; see $Root\logs" }; Start-Sleep -Milliseconds 500 }
$pin = (Get-Content "$tlsDir\pin.txt" -Raw).Trim()

# A force-stopped agent leaves its endpoint file behind: never read the old port and token.
Remove-Item "$Root\agent-a\agent.json" -ErrorAction SilentlyContinue
Start-Process -FilePath $ag -WindowStyle Hidden -ArgumentList "--data-dir", "`"$Root\agent-a`"", "--api-port", "47612", `
    "--quic-bind", "0.0.0.0:47620", "--device-name", "agent-a", "--image-lock", "`"$lock`"", "--enable-fault-injection" `
    -RedirectStandardOutput "$Root\logs\agent-a.log" -RedirectStandardError "$Root\logs\agent-a.err.log"
for ($i = 0; -not (Test-Path "$Root\agent-a\agent.json"); $i++) { if ($i -gt 120) { Fail "agent A did not start; see $Root\logs" }; Start-Sleep -Milliseconds 500 }
Start-Sleep -Seconds 2
$e = Get-Content "$Root\agent-a\agent.json" -Raw | ConvertFrom-Json
$h = @{ Authorization = "Bearer $($e.token)" }
function Api($method, $path, $body) {
    $call = @{ Method = $method; Uri = "http://127.0.0.1:$($e.port)$path"; Headers = $h; ContentType = "application/json" }
    if ($null -ne $body) { $call.Body = ($body | ConvertTo-Json -Depth 10) }
    Invoke-RestMethod @call
}
function SignIn {
    $req = @{ control_plane_url = $url; control_plane_pin = $pin; email = "owner-a@lan.test"; password = "lan-test-correct-horse-battery"; create_account = $true; display_name = "owner-a" }
    try { Api POST "/v1/account/sign-in" $req | Out-Null } catch { $req.create_account = $false; Api POST "/v1/account/sign-in" $req | Out-Null }
}
if (-not (Api GET "/v1/status").control_plane.registered) { SignIn }
# A restarted agent needs a moment to reach the control plane again; after some weeks its
# session there has expired too.
for ($i = 0; $i -lt 60; $i++) {
    try { $rooms = Api GET "/v1/rooms"; break } catch {
        Start-Sleep -Milliseconds 500
        if (-not (Api GET "/v1/status").control_plane.signed_in_as) { try { SignIn } catch { Write-Host "  signing in again: $_" } }
    }
}
if ($i -ge 60) { Fail "agent A cannot reach the control plane; see $Root\logs" }
$room = $rooms | Where-Object { $_.name -eq "lan" } | Select-Object -First 1
if (-not $room) { $room = Api POST "/v1/rooms" @{ name = "lan" } }
$inv = (Api GET "/v1/hardware").inventory
$p = Api GET "/v1/sharing"
$p.enabled = $true
$p.cpu.max_cores = [math]::Min(4, $inv.cpu.logical_cores); $p.cpu.max_utilization_pct = 100
$p.memory.max_bytes = [int64]4 * 1GB; $p.storage.max_bytes = [int64]10 * 1GB
$p.workloads.allowed_images = @("ncompute/worker-python:*", "ncompute/worker-pytorch:*")
if ($Gpu -and $inv.gpus.Count -gt 0) {
    $g = $inv.gpus[0]
    $p.workloads.allow_gpu = $true
    $p.gpus = @(@{ uuid = $g.uuid; shared = $true; max_vram_bytes = [int64][math]::Min(2GB, $g.vram_total_bytes); max_power_w = $null })
}
Api PUT "/v1/sharing" $p | Out-Null
Api POST "/v1/rooms/$($room.id)/share-this-device" | Out-Null
$join = (Api POST "/v1/rooms/$($room.id)/join-code").join_code
$self = (Api GET "/v1/peers/trust").self_code

Write-Host ""
Write-Host "Device A is hosting the group 'lan'." -ForegroundColor Green
Write-Host "  Control plane : $url (HTTPS, key $($pin.Substring(0, 16))...)"
Write-Host "  Safety code   : $self"
if (Test-Path $mongoFile) { Write-Host "  Accounts      : copied to your MongoDB (database ncompute); see $Root\logs\cp.log" }
Write-Host ""
Write-Host "On the other computer: install Ncompute, open it, and paste this join code:"
Write-Host "  $join" -ForegroundColor Yellow
Write-Host ""
Write-Host "Then run the scenarios here:"
Write-Host "  `$env:NC_E2E_A_DIR='$Root\agent-a'; `$env:NC_E2E_B_REMOTE='1'; `$env:NC_E2E_CP_BIND='0.0.0.0:47700'"
Write-Host "  `$env:NC_E2E_CP_BIN='$cp'; `$env:NC_E2E_CP_LOG='$Root\logs\cp.log'"
Write-Host "  `$env:NC_E2E_CP_ARGS='--lease-ttl-s 15 --lease-grace-s 5 --tls-dir $tlsDir --updates-dir $updates'"
Write-Host "  `$env:NC_DATABASE_URL='$env:NC_DATABASE_URL'"
Write-Host "  `$env:NC_E2E_B_NAME='<the other computer's Windows device name>'"
Write-Host "  node tests\e2e\run-all.mjs$(if ($Gpu) { '   (GPU: `$env:NC_E2E_GPU=''1'')' })"
