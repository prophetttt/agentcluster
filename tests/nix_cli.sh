#!/usr/bin/env bash
set -euo pipefail

cd "$(dirname "$0")/.."

cargo test --locked --test pack_cli

system="$(nix eval --raw --impure --expr builtins.currentSystem)"
case "$system" in
  x86_64-linux|aarch64-linux) ;;
  *) echo "NixOS Agent container checks require Linux, got $system" >&2; exit 1 ;;
esac

nix build --no-link "path:.#checks.${system}.single-file"
nix build --no-link "path:.#checks.${system}.folder"
