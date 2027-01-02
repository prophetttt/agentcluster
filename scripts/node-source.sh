#!/usr/bin/env bash
# Stage only the execution node. Never use the control-plane checkout as a path: flake.
set -euo pipefail
cd "$(dirname "$0")/.."
dest="$(mktemp -d "${TMPDIR:-/tmp}/agentcluster-node.XXXXXXXX")"
dest="$(cd "$dest" && pwd -P)"
{
  printf '%s\0' Cargo.toml Cargo.lock rust-toolchain.toml flake.nix flake.lock LICENSE \
    nix/mk-environment.nix nix/allowed-packages.txt
  find src -type f -name '*.rs' -print0
  find migrations -type f -name '*.sql' -print0
  find tests -type f \( -name '*.rs' -o -name '*.nix' -o -name '*.sh' -o -name '*.py' \) -print0
  find environments -type f -name agent.nix -print0
} | COPYFILE_DISABLE=1 tar -cf - --null -T - | tar -xf - -C "$dest"
printf '%s\n' "$dest"
