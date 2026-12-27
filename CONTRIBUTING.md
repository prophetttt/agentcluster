# Contributing

Thank you for your interest in contributing to `agentcluster`.

## License for Contributions

This project is licensed under the [Apache License, Version 2.0](LICENSE).
Unless you explicitly state otherwise, any contribution intentionally submitted
for inclusion in this repository shall be licensed under Apache-2.0, without any
additional terms or conditions (see Section 5 of `LICENSE`).

## Development Checks

On x86_64 or ARM64 NixOS with flakes enabled, run the suite from the repository root.
Add new source files and migrations to Git first so the flake can see them.

```sh
nix develop .#tests -c bash tests/nixos.sh
```

This includes the normally ignored Codex app-server test with a loopback mock.
No running node or Gateway credentials are required.

For live containers use a dedicated NixOS test node with a separate database,
a configured bridge and the runtime and flake snapshot from this branch.
Set both `AGENTCLUSTER_SCHEDULER_URL` and `AGENTCLUSTER_TRIGGER_URL` to
`http://127.0.0.1:18787` **in the node service environment before starting it**.
Leave this port free for the mock receiver. Do not use production credentials.
In a second shell on the same host, export the matching `AGENTCLUSTER_NODE_TOKEN`,
set `AGENTCLUSTER_NODE_URL` if different from `http://127.0.0.1:8080`, and ensure
sudo is available. If the service uses `AGENTCLUSTER_WORKSPACE_MODE=append-only`,
export the same setting in the test shell.

```sh
nix develop .#tests -c bash tests/nixos.sh --host
```

This also runs the default suite. It checks the configured workspace mode,
container networking, JWT delivery, resource resizing, Listener socket reporting,
lease renewal and shutdown. The receiver returns 503 then 202 for each event.
The test checks stable retries against the node's HTTP outbox view. Cleanup
releases the test runs, containers and workspace. Cached revisions and event
history may remain. Neither command calls the live LLM Gateway.

To run the standard CI checks individually without the Codex loopback test:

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
