#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."

usage() {
  echo 'Usage: nix develop .#tests -c bash tests/nixos.sh [--host]'
}

host=false
for option in "$@"; do
  case "$option" in
    --host) host=true ;;
    -h|--help) usage; exit 0 ;;
    *) usage >&2; exit 2 ;;
  esac
done

if [[ $(uname -s) != Linux ]]; then
  echo 'Run on x86_64-linux or aarch64-linux with Nix flakes enabled.' >&2
  exit 1
fi
if $host; then
  : "${AGENTCLUSTER_NODE_TOKEN:?Set AGENTCLUSTER_NODE_TOKEN}"
fi

cargo fmt --check
cargo clippy --all-targets --locked -- -D warnings
# Include loopback WebSocket and Unix socket tests.
cargo test --locked -- --include-ignored
nix flake check --print-build-logs .

if $host; then
  nix build .#agentcluster
  bash tests/nixos_environment_smoke.sh
fi
