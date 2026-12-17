# The checks of .github/workflows on this PC, for when GitHub's minutes are used up, or before a push.
# Runs all of them, also after one failed, and ends with a list. Exit code 1 if one failed.
#
#   .\scripts\check.ps1             what ci.yml does (5 minutes, longer the first time)
#   .\scripts\check.ps1 -Linux      and the Rust code on Linux, in Docker (10 minutes, built in memory)
#   .\scripts\check.ps1 -System     and the system tests, like nightly-e2e.yml (1-2 hours, plugged in)
#   .\scripts\check.ps1 -System -Gpu     those on this PC's NVIDIA card too
#
# Not checked here: the desktop app on Linux and licenses (GitHub's rust-linux and deny jobs).
param(
    [switch]$Linux,
    [switch]$System,
    [switch]$Gpu,
    # Not the usual ports of e2e-up.ps1: a group may be hosted on this PC.
    [int]$CpPort = 47710,
    [int]$AgentAPort = 47614
)
$repo = Split-Path -Parent $PSScriptRoot
. "$PSScriptRoot\dev-env.ps1"
# The programs started from here get the same priority, so the PC stays usable.
(Get-Process -Id $PID).PriorityClass = "BelowNormal"
$results = New-Object System.Collections.Generic.List[object]

function Invoke-Check([string]$Name, [scriptblock]$Run) {
    Write-Host "`n=== $Name" -ForegroundColor Cyan
    $clock = [Diagnostics.Stopwatch]::StartNew()
    $global:LASTEXITCODE = 0
    $ok = $true
    try { & $Run | Out-Host } catch { Write-Host $_ -ForegroundColor Red; $ok = $false }
    $ok = $ok -and $LASTEXITCODE -eq 0
    $results.Add([pscustomobject]@{ Name = $Name; Ok = $ok; Seconds = [int]$clock.Elapsed.TotalSeconds })
}

Push-Location $repo
try {
    $database = "without the host's database tests: ncompute-postgres is not running"
    docker exec ncompute-postgres pg_isready -U ncompute 2>$null | Out-Null
    if ($LASTEXITCODE -eq 0) {
        $env:NC_TEST_DATABASE_URL = "postgres://ncompute:ncompute@127.0.0.1:55432/ncompute"
        $database = "with the host's database"
    }

    Invoke-Check "Rust: format" { cargo fmt --all -- --check }
    Invoke-Check "Rust: lint" { cargo clippy --workspace --all-targets -- -D warnings }
    Invoke-Check "Rust: tests ($database)" { cargo test --workspace --no-fail-fast }
    Invoke-Check "Known holes in packages" { py -3.12 -I "$PSScriptRoot\known_holes.py" $repo }
    Invoke-Check "App: types" { npm run -w apps/desktop typecheck }
    Invoke-Check "App: tests" { npm run -w apps/desktop test }
    Invoke-Check "App: build" { npm run -w apps/desktop build }
    Invoke-Check "VS Code extension: types" { npm run -w apps/vscode typecheck }
    Invoke-Check "VS Code extension: tests" { npm run -w apps/vscode test }
    Invoke-Check "VS Code extension: build" { npm run -w apps/vscode build }
    Invoke-Check "Python SDK" { py -3.12 -m pytest python/ncompute-sdk -q }
    # Its tests with PyTorch and those for Linux only, in the image and with the packages jobs get.
    $cli = Get-Content "$repo\python\ncompute-sdk\src\ncompute\cli.py" -Raw
    $image = [regex]::Match($cli, '(?m)^PYTORCH_CPU_IMAGE = "([^"]+)"').Groups[1].Value
    $models = [regex]::Match($cli, '(?m)^MODEL_PACKAGES = "([^"]+)"').Groups[1].Value
    Invoke-Check "Python SDK in $image" {
        docker run --rm --entrypoint sh --env HOME=/tmp --env PYTHONPATH=/sdk/src:/tmp/packages `
            --volume "$repo\python\ncompute-sdk:/sdk:ro" $image -c `
            "python -m pip install -q --target /tmp/packages pytest $models && python -m pytest /sdk -q -p no:cacheprovider"
    }
    Invoke-Check "Egress proxy" { py -3.12 -m pytest deploy/docker/egress-proxy -q }

    if ($Linux) {
        # With the database's network, so that its address is the same there as in its own container.
        $with = if ($env:NC_TEST_DATABASE_URL) { "--network", "container:ncompute-postgres", "--env", "NC_TEST_DATABASE_URL=postgres://ncompute:ncompute@127.0.0.1:5432/ncompute" } else { @() }
        $toolchain = [regex]::Match((Get-Content "$repo\rust-toolchain.toml" -Raw), 'channel = "([^"]+)"').Groups[1].Value
        Invoke-Check "Rust on Linux: lint and tests" {
            docker run --rm $with --memory 9g --tmpfs /target:size=7g,mode=1777,exec --tmpfs /usr/local/cargo/registry:size=2g,mode=1777 `
                --volume "${repo}:/repo:ro" --workdir /repo --env CARGO_TARGET_DIR=/target --env CARGO_INCREMENTAL=0 `
                --env CARGO_PROFILE_DEV_DEBUG=0 --env CARGO_PROFILE_TEST_DEBUG=0 "rust:$toolchain-slim-bookworm" sh -c `
                "apt-get update -qq && apt-get install -y -qq protobuf-compiler cmake pkg-config make g++ perl git > /dev/null && cargo clippy --locked -j 6 --workspace --exclude nc-desktop --all-targets -- -D warnings && cargo test --locked -j 6 --workspace --exclude nc-desktop --no-fail-fast"
        }
    }
    if ($System) {
        if ($Gpu) { $env:NC_E2E_GPU = "1" }
        Invoke-Check "System tests" {
            & "$PSScriptRoot\e2e-up.ps1" -CpPort $CpPort -AgentAPort $AgentAPort
            node tests\e2e\run-all.mjs
        }
        & "$PSScriptRoot\e2e-up.ps1" -Down
    }
} finally { Pop-Location }

Write-Host ""
foreach ($r in $results) {
    $word, $color = if ($r.Ok) { "ok    ", "Green" } else { "FAILED", "Red" }
    Write-Host ("{0}  {1}  ({2} s)" -f $word, $r.Name, $r.Seconds) -ForegroundColor $color
}
if (-not $System) { Write-Host "System tests not run (-System)" }
exit [int](@($results | Where-Object { -not $_.Ok }).Count -gt 0)
