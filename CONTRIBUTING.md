# Contributing

Thank you for your interest in contributing to `agentcluster`.

## License for Contributions

This project is licensed under the [Apache License, Version 2.0](LICENSE).
Unless you explicitly state otherwise, any contribution intentionally submitted
for inclusion in this repository shall be licensed under Apache-2.0, without any
additional terms or conditions (see Section 5 of `LICENSE`).

## Development Checks

From the checkout, run `bash scripts/node-source.sh`. Run the Nix suite from the exported directory on x86_64 or ARM64 NixOS with flakes enabled. Keep the control plane out of the node flake. Java and Python integration tests live in the independent agentcluster-control repository.

```sh
nix develop .#tests -c bash tests/nixos.sh
```

The suite includes local WebSocket and Unix socket tests. No model account is required.
For live containers, configure a dedicated [NixOS test node](docs/adr/0017-stateless-execution-environments.md)
and use the same private node token in the test shell. Leave the production Scheduler disconnected.

```sh
nix develop .#tests -c bash tests/nixos.sh --host
```

The host test allocates two leases, exercises stdio, checks workspace isolation and published artifacts, and releases the temporary workspace and network.

```sh
cargo fmt --check
cargo clippy --all-targets --locked -- -D warnings
cargo test --locked
nix flake check path:.
```

`nix flake check` requires a Linux host (`x86_64-linux` or `aarch64-linux`) with
Nix Flakes enabled.

## Boundaries

- Never commit API keys, tokens, SQLite databases, or local absolute paths.
- Use only public, reviewed v2 environment declarations. Store personal credentials outside the node.
- Regenerate the [API](docs/api/openapi.json) with `cargo run --locked -- openapi > docs/api/openapi.json`.
