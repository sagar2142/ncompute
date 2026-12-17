# Start an isolated system-test environment on this machine: a fresh database, the control
# plane, and agents A and B with their own data directories (never the real agent's).
# Both agents have fault injection enabled (test-only telemetry overrides). Then run
# tests/e2e/00-setup.mjs. Then run the scenarios: node tests/e2e/run-all.mjs (or one by one).
# Linux/macOS: scripts/e2e-up.sh.
#
#   . .\scripts\dev-env.ps1; .\scripts\e2e-up.ps1          # build + start + setup
#   .\scripts\e2e-up.ps1 -Down                               # stop everything
param(
    [string]$Root = "C:\dev\ncompute-e2e",
    [string]$Database = "nc_e2e",
    [string[]]$ControlPlaneArgs = @("--lease-ttl-s", "15", "--lease-grace-s", "5"),
    [switch]$NoFaultInjection,
    # Other ports, to run beside a group hosted on this computer (lan-host.ps1 uses these two).
    [int]$CpPort = 47700,
    [int]$AgentAPort = 47612,
    [switch]$Down
)
# Native tools write progress to stderr; check exit codes instead of $ErrorActionPreference.
$repo = Split-Path -Parent $PSScriptRoot

function Stop-E2e {
    Get-Process nc-control-plane, nc-agent -ErrorAction SilentlyContinue |
        Where-Object { $_.Path -like "$repo\target\debug\*" } |
        Stop-Process -Force -ErrorAction SilentlyContinue
}

Stop-E2e
if ($Down) { return }

cargo build -p nc-control-plane -p nc-agent
if ($LASTEXITCODE -ne 0) { throw "build failed" }

docker exec ncompute-postgres psql -q -U ncompute -d ncompute -c "SET client_min_messages TO warning" -c "DROP DATABASE IF EXISTS $Database WITH (FORCE)" -c "CREATE DATABASE $Database" 2>$null | Out-Null
if ($LASTEXITCODE -ne 0) { throw "could not create database $Database (is the ncompute-postgres container running?)" }
if (Test-Path $Root) { Remove-Item -Recurse -Force $Root }
New-Item -ItemType Directory -Force "$Root\logs" | Out-Null

$env:NC_DATABASE_URL = "postgres://ncompute:ncompute@127.0.0.1:55432/$Database"
$env:NC_E2E_CP_URL = "http://127.0.0.1:$CpPort"
$cpArgs = @("--bind", "127.0.0.1:$CpPort") + $ControlPlaneArgs
Start-Process -FilePath "$repo\target\debug\nc-control-plane.exe" -ArgumentList $cpArgs -WindowStyle Hidden `
    -RedirectStandardOutput "$Root\logs\cp.log" -RedirectStandardError "$Root\logs\cp.err.log"

$fi = @()
if (-not $NoFaultInjection) { $fi = @("--enable-fault-injection") }
foreach ($a in @(@{ n = "a"; port = $AgentAPort; quic = 47622 }, @{ n = "b"; port = 47613; quic = 47623 })) {
    $args = @("--data-dir", "$Root\agent-$($a.n)", "--api-port", "$($a.port)", "--quic-bind", "127.0.0.1:$($a.quic)",
              "--device-name", "agent-$($a.n)") + $fi
    Start-Process -FilePath "$repo\target\debug\nc-agent.exe" -ArgumentList $args -WindowStyle Hidden `
        -RedirectStandardOutput "$Root\logs\agent-$($a.n).log" -RedirectStandardError "$Root\logs\agent-$($a.n).err.log"
}

# Wait for both agents' endpoint files.
$deadline = (Get-Date).AddSeconds(60)
while (-not ((Test-Path "$Root\agent-a\agent.json") -and (Test-Path "$Root\agent-b\agent.json"))) {
    if ((Get-Date) -gt $deadline) { throw "agents did not start; see $Root\logs" }
    Start-Sleep -Milliseconds 500
}
$env:NC_E2E_ROOT = $Root
node "$repo\tests\e2e\00-setup.mjs"
if ($LASTEXITCODE -ne 0) { throw "setup failed" }
Write-Host ""
Write-Host "Ready. In this shell (NC_E2E_ROOT, NC_DATABASE_URL and NC_E2E_CP_URL are set):"
Write-Host "  node tests\e2e\run-all.mjs        (or one scenario, e.g. node tests\e2e\05-migration.mjs)"
