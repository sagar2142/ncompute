#!/usr/bin/env bash
# Start an isolated system-test environment (Linux/macOS; scripts/e2e-up.ps1 on Windows): a
# fresh database, the control plane, and agents A and B with their own data directories.
# Both agents have fault injection enabled (test-only telemetry overrides).
#
#   scripts/e2e-up.sh          # build + start + setup
#   scripts/e2e-up.sh --down   # stop everything
#
# Environment: NC_E2E_ROOT (default /tmp/ncompute-e2e), NC_E2E_ADMIN_URL (a PostgreSQL URL
# with CREATEDB; default postgres://ncompute:ncompute@127.0.0.1:55432/ncompute),
# NC_E2E_CP_ARGS (default "--lease-ttl-s 15 --lease-grace-s 5").
set -euo pipefail
repo="$(cd "$(dirname "$0")/.." && pwd)"
root="${NC_E2E_ROOT:-/tmp/ncompute-e2e}"
admin="${NC_E2E_ADMIN_URL:-postgres://ncompute:ncompute@127.0.0.1:55432/ncompute}"
db="nc_e2e"
cp_args="${NC_E2E_CP_ARGS:---lease-ttl-s 15 --lease-grace-s 5}"

# By command line: Linux cuts process names to 15 characters, so -x nc-control-plane never matches.
pkill -9 -f '/nc-control-plane( |$)' 2>/dev/null || true
pkill -9 -x nc-agent 2>/dev/null || true
[[ "${1:-}" == "--down" ]] && exit 0

cargo build -p nc-control-plane -p nc-agent
# psql from a throwaway container: no client install needed on the host.
docker run --rm --network host postgres:17-alpine psql "$admin" -q \
  -c "DROP DATABASE IF EXISTS $db WITH (FORCE)" -c "CREATE DATABASE $db"
rm -rf "$root" && mkdir -p "$root/logs"

export NC_DATABASE_URL="${admin%/*}/$db"
# shellcheck disable=SC2086
nohup "$repo/target/debug/nc-control-plane" --bind 127.0.0.1:47700 $cp_args >"$root/logs/cp.log" 2>&1 &
nohup "$repo/target/debug/nc-agent" --data-dir "$root/agent-a" --api-port 47612 --quic-bind 127.0.0.1:47622 \
  --device-name agent-a --enable-fault-injection >"$root/logs/agent-a.log" 2>&1 &
nohup "$repo/target/debug/nc-agent" --data-dir "$root/agent-b" --api-port 47613 --quic-bind 127.0.0.1:47623 \
  --device-name agent-b --enable-fault-injection >"$root/logs/agent-b.log" 2>&1 &

for _ in $(seq 120); do
  [[ -f "$root/agent-a/agent.json" && -f "$root/agent-b/agent.json" ]] && break
  sleep 0.5
done
[[ -f "$root/agent-a/agent.json" && -f "$root/agent-b/agent.json" ]] || { echo "agents did not start; see $root/logs" >&2; exit 1; }
NC_E2E_ROOT="$root" node "$repo/tests/e2e/00-setup.mjs"
echo "Ready: NC_E2E_ROOT=$root NC_DATABASE_URL=$NC_DATABASE_URL node tests/e2e/run-all.mjs"
