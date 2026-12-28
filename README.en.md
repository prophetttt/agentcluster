# agentcluster

[中文](README.md) · [Apache 2.0](LICENSE)

The NixOS node leases one disposable container per Run. Nix supplies reviewed software and local stdio MCP executables. Rust handles workspace fencing, tenant networks, cgroup limits, stdio, artifact publication and terminal events. The external Harness owns models, sessions, skills, HTTP MCP and orchestration. Personal credentials belong to a separate trusted broker.

Build with `nix build .#agentcluster`. Follow [ADR 0017](docs/adr/0017-stateless-execution-environments.md) to configure a dedicated node, private token, database, instance root, bridge, IP pool and immutable flake reference. Drain and back up existing nodes first. Mixed deployment databases are rejected.

- Start with `./result/bin/agentcluster serve` on loopback.
- Package a [v2 environment](environments/media/agent.nix) with `agentcluster pack environments/media`. Only agent.nix is read.
- Use the [node API](docs/api/openapi.json) to allocate a lease. Pass its stdioToken to the trusted transport via a private file identified by `AGENTCLUSTER_STDIO_TOKEN_FILE`.
- Invoke `agentcluster stdio RUN_ID shell` or `agentcluster stdio RUN_ID MCP_NAME`. Keep all personal secrets outside the guest.
- Close processes and complete the lease to publish files in `$ARTIFACT_DIR`. Future Runs can read them under `/workspace/shared`. Cancellation discards scratch data.

See [security](SECURITY.md) and [test instructions](CONTRIBUTING.md).
