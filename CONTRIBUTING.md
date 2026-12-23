# Contributing

Thank you for your interest in contributing to `agentcluster`.

## License for Contributions

This project is licensed under the [Apache License, Version 2.0](LICENSE).
Unless you explicitly state otherwise, any contribution intentionally submitted
for inclusion in this repository shall be licensed under Apache-2.0, without any
additional terms or conditions (see Section 5 of `LICENSE`).

## Development Checks

Run these checks before opening a pull request:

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
- Keep `AGENTCLUSTER_ADMIN_TOKEN` and upstream provider keys in SQLite or
  runtime environment variables, never in Nix store bundles or Skills.
- Clearly distinguish static draft import from container provisioning and runtime
  grants.
