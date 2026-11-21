# Source in bash (Git Bash on Windows, or Linux):  source scripts/dev-env.sh
export PATH="$HOME/.cargo/bin:$PATH"
if [ -z "${PROTOC:-}" ]; then
  if command -v protoc >/dev/null 2>&1; then
    export PROTOC="$(command -v protoc)"
  else
    for p in "$LOCALAPPDATA"/Microsoft/WinGet/Packages/Google.Protobuf_*/bin/protoc.exe; do
      [ -f "$p" ] && export PROTOC="$p" && export PATH="$(dirname "$p"):$PATH"
    done
  fi
fi
: "${RUST_LOG:=info,nc=debug}"
export RUST_LOG
export CARGO_TERM_COLOR="${CARGO_TERM_COLOR:-never}"

# Disk-constrained dev machines: incremental caches grow by GBs. Re-enable with CARGO_INCREMENTAL=1.
: "${CARGO_INCREMENTAL:=0}"
export CARGO_INCREMENTAL
