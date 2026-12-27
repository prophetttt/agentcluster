# agentcluster

[![License](https://img.shields.io/badge/License-Apache_2.0-blue.svg)](LICENSE)

English | [中文](README.md)

Declarative AI Agent Clusters on NixOS.
Pack every Agent's Skills + Software dependencies into reproducible nix-container units.

A Rust control plane with a standalone LLM streaming gateway. Configuration and usage are stored in SQLite; Agent Nix definitions can be imported into the database. On a NixOS host, the first Run builds the system and starts the container.

Start with the [Project Design](docs/project-design.md) for components and permissions, and follow the [Multi-user Networks, Instance Scheduling, and Task Execution Roadmap](docs/agent-runtime-roadmap.md) to implement [user IP and port reservation](docs/adr/0007-user-networks-and-scale-out.md) and complete NixOS acceptance testing.

## Why Nix?

| Pain Point | Traditional Approach (Docker / Bare Metal) | agentcluster (Nix + nix-container) |
| --- | --- | --- |
| Do Skills work? | Copying only `SKILL.md` misses dependencies like `ffmpeg` / `python` / `rg` | Skills and required packages are declared in the same Nix expression and work out of the box |
| Environment consistency | "Works on my machine, fails on another" | Flake locks input revisions for reproducible builds across machines |
| Isolation & security | Agents run directly on the host and can accidentally delete files or read secrets | Each Agent runs in its own `nix-container` with clear boundaries |
| Multi-Agent orchestration | Multiple Dockerfiles are heavy and hard to maintain | Lightweight shared `/nix/store` enables fast builds, starts, and stops once cached |

> **Architecture & Platform Dependencies**: The architecture supports splitting into microservices (static frontend assets, Rust control plane, standalone model gateway, and Agent workloads can be deployed independently); however, **the core container layer strictly depends on NixOS** (relying on host capabilities such as `boot.enableContainers`, `nixos-container`, `machinectl`, and `systemd-run`). The underlying layer uses NixOS shared-kernel containers and does not yet provide strong isolation for untrusted code. Saving a draft does not automatically build, authorize, or start a container. See [Running](#running) and [Distribution](docs/distribution.md) for details.

## Core Concept: Declarative Agent Unit

An `agent.nix` file bundles the engine, Skills (each directory must contain a `SKILL.md`), and software dependencies into a single Nix derivation (`agentcluster.lib.mkAgent`), and `agentcluster.lib.mkAgentContainer` generates the host-side container configuration. The core fields below are excerpted from the repository example [agents/douyin/agent.nix](agents/douyin/agent.nix):

```nix
{ pkgs, ... }:
{
  schemaVersion = 1;
  metadata = {
    name = "douyin-agent";
    version = "1.0.0";
  };
  engine = {
    type = "codex";
    package = pkgs.codex;
    executable = "codex";
    instructions = ./AGENTS.md;
  };
  skills = [
    { name = "douyin-data"; source = ./skills; }
  ];
  software = with pkgs; [ curl jq ];
  network = { mode = "bridge"; ports = [ ]; };
}
```

- **Tightly bound Skills and software**: `skills`, `software`, and `engine.package` are packaged into the same `/nix/store` artifact, with `share/agentcluster/manifest.json` recording software versions and the passed `nixpkgsRev`.
- **Separation of credentials and packages**: Files inside a package are treated as public and enter the Nix Store. API credentials are managed by SQLite and the control plane; `secrets` / `databases` only declare references and do not automatically grant access.
- See [Agent v1 Definition and Distribution](docs/distribution.md) for full fields and override rules.

## Quick Start

On a Linux environment with Nix Flakes enabled (`x86_64-linux` / `aarch64-linux`):

```sh
# 1. Verify runtime, Agent packages, and container config evaluation
nix flake check github:prophetttt/agentcluster

# 2. Clone the repository and pack the built-in example Agent (outputs distributable JSON)
git clone https://github.com/prophetttt/agentcluster.git
cd agentcluster
nix run . -- pack agents/douyin > douyin.agent.json

# 3. Start the Rust control plane (SQLite defaults to ./agentcluster.sqlite3)
AGENTCLUSTER_ADMIN_TOKEN=your-token nix run . -- control --host 127.0.0.1 --port 8080
```

> For running locally with Cargo, configuring the standalone model gateway, or running containers on a NixOS host, see [Running](#running) and [Sending Instructions to Codex](#sending-instructions-to-codex) below.

## Running

Set `AGENTCLUSTER_DB` to specify the SQLite file (defaults to `./agentcluster.sqlite3`). The control plane requires an admin token:

```sh
AGENTCLUSTER_ADMIN_TOKEN=your-token cargo run -- control --host 127.0.0.1 --port 8080
```

Pages and static assets in `frontend/` are served by NGINX; the Rust control plane only exposes `/api/v1/` endpoints. The import page supports single files, text directories, standalone Agent packages, and commit-pinned GitHub packages. Rust statically parses declarations so administrators can preview and override deployment parameters. Saving does not build Nix, start containers, or grant resource access.

The control plane and model gateway share the same SQLite database. After creating a Source at `/sources`, run `cargo run --bin model_gateway`. To configure a default upstream, run `cargo run -- api-config set model-gateway https://api.openai.com/v1 /path/to/provider-key.txt`.

`/api/v1/assets` registers types and symbolic references for generic assets. When saving a definition, database, directory, and secret requirements are written to `blueprint_asset_requirements` and type-checked; `instance_asset_grants` is reserved for future runtime authorization. Registering and declaring assets does not automatically grant container access.

## Upgrading from 0010 to 0011

1. Pause dispatch, wait for active Runs and model streams to finish, and confirm there are no running executions or unexported files left in old containers. Stop the control plane and gateway, and back up the full SQLite database along with any container data you need to keep. Do not mix old and new versions.
2. Start the new control plane to run migrations. Migration refuses to proceed if legacy active grants still exist. Legacy instances lack a trusted revision and are marked for reclamation; the control plane will destroy those containers. Existing runnable blueprints are written as their first immutable revision. To roll back, stop the new version and restore the pre-upgrade backup.
3. Legacy projects remain in the database and are not returned to any user until ownership is confirmed. After verifying the project ID and owner, stop the control plane and run `cargo run --locked -- assign-project 42 alice` against the same `AGENTCLUSTER_DB`. Re-assigning the same owner is safe; transferring ownership via this command is forbidden. Then start the control plane and gateway.

Each SQLite path allows only one control plane and one gateway to hold their respective local file locks. Do not delete active lock files. This protection applies to a single host; multi-replica rolling upgrades are not yet supported.

## Projects and Revisions

Project listing and creation APIs are admin-only. A trusted service sets `X-Agentcluster-User` after authenticating the user session; omitting it defaults to the admin UI user `admin`. External headers with the same name must be overwritten. A Run's optional `projectId` must belong to the `userId` in the request. Project isolation currently covers metadata and instance selection. Blueprints, Sources, and assets remain managed by administrators and are not yet exposed directly to end users.

Each configuration save creates a new immutable revision. A Run pins its `revisionId` at reservation time so subsequent configuration updates do not affect reserved tasks. New tasks currently track the latest revision. The blueprint API's `agentId` keeps the legacy template identifier, while Runs return a user-specific `agentId`. Usage can be aggregated by template or filtered by user Agent. Within the same user, a `taskId` binds to one Agent and project; retries increment `generation`.

## Instance Credentials

Stop the old gateway before upgrading. Migration 0005 clears legacy shared tokens; migration 0008 revokes legacy scheduled Run credentials that are not backed by a real container. Each instance must be issued a fresh credential.

Save a definition bound to a Source at `/agent-import`. By default, instances are allocated per user, with up to 20 instances per definition and at most one unfinished Run per instance. When busy, the pool scales out within quota (legacy positive concurrency settings are normalized to 1), and idle instances are reclaimed after 600 seconds. Per-task allocation is also supported. Cross-user instance sharing is disabled. Reclamation checks run every 15 seconds and before each allocation. Disabling reclamation keeps slots occupied indefinitely.

A trusted dispatcher obtains `userId` from an authenticated user session and sends a `POST /api/v1/runs` request to the control plane using the admin Bearer token. Do not expose admin credentials to end users. An example payload can be saved as `scope.json`:

```json
{"blueprintId":1,"userId":"alice","taskId":"task-1","ttlSeconds":900}
```

TTL ranges from 1 to 3600 seconds. The first request builds and starts the container before returning `agentId`, `instanceId`, `containerName`, `runId`, credential `id`, and `expiresAt`; the response does not contain the gateway token. The control plane delivers the one-time token into the container at `/run/agentcluster/runs/<runId>.token`, storing only its hash and delivery status in SQLite. The credential is valid for gateway authentication only after successful delivery. Build, start, or delivery failures return `503` and the credential does not take effect. Duplicate active tasks, insufficient capacity, or missing usable Sources return `409`. Use `DELETE /api/v1/agent-credentials/{id}` to cancel the current lease. For running Runs, the slot is released only after process exit is confirmed, while already-started streams may continue; expired or revoked token files are periodically cleaned up by the control plane. Retries receive a new Run. The usage API supports filtering by `userId`.

The host must enable NixOS `boot.enableContainers` and provide `AGENTCLUSTER_BRIDGE`, an absolute path for `AGENTCLUSTER_INSTANCE_ROOT`, and `AGENTCLUSTER_FLAKE_REF` pointing to an immutable `/nix/store` flake source. The control process requires `nix`, `nixos-container`, `machinectl`, `systemd-run`, and `systemctl`, along with host privileges to create containers. The current driver supports bridge networking, user workspaces, plain environment variables, tmpfs, and CPU/memory/process limits. Custom mounts, secrets, and database bindings are rejected at startup. Build results are cached in the Nix store using a key covering package files, the generated flake, and the effective build configuration. Changing scheduling quotas or model bindings alone does not alter the build key; the current request waits for build and startup to finish. Codex blueprints also require configuring the Gateway URL described below.

When the Codex service starts, it reads the credential file inside the container and sends requests with `Authorization: Bearer <token>` to a container-reachable model gateway URL. The gateway automatically populates Agent, Instance, Source, Task, and Run. The corresponding `X-*` headers may be omitted; conflicts return `403`, and invalid or expired credentials return `401`. `X-Client-Request-ID` is still provided by the caller. Because the credential file is read by the `agent` account within the same instance, instance policy currently allows isolation only per user or per task.

The usage overview on `/sources` calls `GET /api/v1/usage/summary`. Request and attempt records are written to SQLite for future aggregation by Agent, Task, and Run.

## User Deployment Settings

Under **Imported Agents** on `/agent-import`, select **User Deployment**, enter a user ID, and load the configuration. You can adjust blueprint-exposed ports, plain environment variables, model source, model, and idle reclamation policy. This page requires administrator privileges. See [User Deployment Settings, API, and Acceptance Steps](docs/adr/0009-user-deployment-settings.md) for details.

**Back up `/workspace` from old containers and drain old instances before upgrading.** Migration 0017 does not automatically move legacy files. After saving an effective change, the control plane immediately schedules destruction of that user's idle legacy instances and reclaims busy instances after their active Runs finish. Repeatedly saving identical settings does not trigger a rebuild.

## User IPs, Instances, and Ports

Migration 0015 creates `users` records for existing personal tenants, and scheduled instances reference `user_agents` via `agent_instances.user_agent_id`. `agent_id` continues to be used for the Gateway. Only historical containers with verifiable ownership appear in the `user_instances` view. `users` records identity mapping; login authentication remains the responsibility of the trusted control plane caller.

The control process requires `ip` and `bridge` from `iproute2`. Before starting, you can set `export AGENTCLUSTER_IP_POOL=10.247.0.128/25` (preserve this variable when running through `sudo`). The example assumes `br-agent` is `10.247.0.1/24` and that the pool is excluded from DHCP and other allocations. On first run an address is assigned automatically and retained persistently. If no pool is configured, you must assign addresses manually first; otherwise startup returns `409`.

Drain old containers before upgrading. Previously registered legacy subnets must be reassigned as individual private `/32` addresses. Administrators can also bind an address manually:

```sh
url=http://127.0.0.1:8080/api/v1/users/alice/network
auth="Authorization: Bearer $AGENTCLUSTER_ADMIN_TOKEN"
curl -fsS -H "$auth" -H 'Content-Type: application/json' -X PUT -d '{"cidr":"10.247.0.16/32"}' "$url"
curl -fsS -H "$auth" "$url"
```

`DELETE` on the same path releases the address. Non-private `/32` addresses return `400`; address conflicts or modifying while the user has live instances return `409`. Re-registering the same address is idempotent and safe to retry.

All containers belonging to the same user share one IP and `localhost`. Rust allocates the address and reserves listening ports inside a SQLite transaction, the Run response returns `assignedCidr`, and inside the container you can read `/run/agentcluster/assigned-cidr`. The `/32` represents address ownership; `eth0` uses the bridge prefix. See [ADR 0007](docs/adr/0007-user-networks-and-scale-out.md) for details.

Declare listening ports at the top level of `agent.nix`. When there are no TCP or UDP services, write `network = { ports = [ ]; };`; Codex's Unix socket does not require reserving a port.

```nix
network = {
  mode = "bridge";
  ports = [
    { name = "web"; default = 8080; protocol = "tcp"; environment = "PORT"; editable = true; }
    { container = 5353; protocol = "udp"; }
  ];
};
```

If another instance for the same user already occupies the same protocol and port, creating a Run returns `409`. Idle instances still hold their ports. Declarations do not automatically start services, change bind addresses, or open host ports. Use the SQL below to inspect users and instances:

```sql
SELECT u.id AS user_id, n.cidr AS current_cidr, i.user_agent_id, i.instance_id,
       i.container_name, i.state, i.assigned_cidr AS instance_cidr
FROM users u LEFT JOIN tenant_networks n ON n.tenant_id=u.tenant_id
LEFT JOIN user_instances i ON i.user_id=u.id
WHERE u.id='alice';
```

On an isolated test database, you can set `AGENTCLUSTER_SMOKE_CIDR=10.247.0.16/32` and run `tests/nixos_instance_smoke.sh`. The script registers and keeps that address for `smoke-user`, verifying consistency across the API, Run response, and container file.

## Host Resource Quotas

Before upgrading, drain Runs, back up SQLite, and stop Control and Gateway. Both share the same database and automatically run migrations 0013 through 0015 on startup. Update the Nix build artifacts, `AGENTCLUSTER_FLAKE_REF`, and the NGINX-hosted frontend. Uncommitted new files can be built with `nix build path:.` — make sure the source directory does not contain private files such as databases or tokens.

Legacy `resources` fields in Agent packages and deployment settings are ignored. Migrations backfill prior limits from each existing instance's pinned revision. For new instances, Rust allocates 100% CPU, 512 MiB memory, and 128 tasks (processes plus threads). The default tenant quota is 20 instances, 2000% CPU, and 10 GiB memory, counted across blueprints. Each blueprint's instance cap still applies separately. When the tenant total is smaller than the per-instance default, the new instance's CPU and memory caps take the smaller value. Creation is forbidden if any quota is zero.

The endpoints below use the admin Bearer token. `GET` returns budgets and instance reservations; live usage can be inspected on the host with `systemd-cgtop`.

```sh
url=http://127.0.0.1:8080/api/v1/users/alice
auth="Authorization: Bearer $AGENTCLUSTER_ADMIN_TOKEN"
curl -fsS -H "$auth" "$url/resources"
curl -fsS -H "$auth" -H 'Content-Type: application/json' -X PUT \
  -d '{"maxInstances":4,"maxCpuPercent":400,"maxMemoryBytes":4294967296}' "$url/resources"

# INSTANCE_ID comes from the GET above or the instanceId returned by creating a Run
curl -fsS -H "$auth" -H 'Content-Type: application/json' -X PUT \
  -d '{"cpuPercent":150,"memoryBytes":1073741824,"tasksMax":192}' \
  "$url/instances/$INSTANCE_ID/resources"
```

Quotas are summed over allocated limits; creating and pending-destruction instances still consume quota. Updating the total budget does not reconfigure existing containers. Insufficient quota or lowering a limit below the allocated total returns `409`. Per-instance adjustments take effect immediately via systemd without rebuilding. Before shrinking memory, `MemoryCurrent` is checked and requests below current usage return `409`. Because usage can keep growing, shrinking while idle is recommended. Host reboots clear systemd `--runtime` settings; persistent container recovery is not yet implemented.

When a quota adjustment fails, the larger of the old and new limits is retained. `allocation=retry` in `GET` indicates the `PUT` must be retried, and reuse of that instance is paused until it succeeds. `unknown` indicates a legacy revision lacks backfillable limits and the instance must be reclaimed first. Adjust quotas through Control; manually overriding systemd properties causes quota records and actual limits to drift.

## Sending Instructions to Codex

Before upgrading, drain old Runs and stop both services. Migration 0012 adds the `codex_turns` table. Already-started containers do not have the new service template; import the new [Codex blueprint](agents/codex/agent.nix) or re-save settings after old Runs finish so subsequent Runs use the new build. Save any files inside containers that you need to keep before upgrading.

1. On `/sources`, add an **OpenAI Responses** source (protocol `openai-responses`). Set the upstream API base URL, for example `https://api.openai.com/v1`. The Gateway appends `/responses`. Upstreams that only support Chat Completions cannot run Codex tasks.
2. By default, the gateway listens on all IPv4 interfaces (`0.0.0.0:8787`). Restrict access with a firewall, or set `MODEL_GATEWAY_HOST` to listen only on the host's bridge address. Replace `10.1.0.1` in `AGENTCLUSTER_GATEWAY_URL` below with the actual bridge address reachable from containers. Start the control plane and gateway in separate terminals using the same `AGENTCLUSTER_DB`.

```sh
./result/bin/model_gateway
```

```sh
# Keep the admin token, bridge, and Nix environment required to start the control plane
export AGENTCLUSTER_GATEWAY_URL=http://10.1.0.1:8787/providers/openai/v1
./result/bin/agentcluster control --host 127.0.0.1 --port 8080
```

3. Import `agents/codex` and bind that source. After creating a Run with `POST /api/v1/runs` above, use the `runId` from the response. `alice` below must match the `userId` used when creating the Run. The model is taken from the blueprint's `llm.model`; if unset, you must supply `model` in the request.

```sh
turn="http://127.0.0.1:8080/api/v1/runs/$RUN_ID/turn"
auth=(-H "Authorization: Bearer $AGENTCLUSTER_ADMIN_TOKEN" -H "X-Agentcluster-User: alice")
curl -i "${auth[@]}" -H 'Content-Type: application/json'   -d '{"goal":"Describe the current working directory","model":"gpt-5.2"}' "$turn"
curl -sS "${auth[@]}" "$turn"
```

After `POST` returns `202`, poll `GET`. Keep waiting while `status` is `running`, and read `output` on success. `failed`, `expired`, `cancelled`, and `interrupted` are terminal states. Each Run accepts only one submission; create a new Run to execute again. `DELETE /api/v1/agent-credentials/{id}` cancels execution. Restarting the control plane stops unfinished services and marks them `interrupted` without automatic replay. Result text is stored in SQLite and queried by user and Run.

Container PID 1 remains `systemd`. On submission, `codex-agent@<runId>.service` is started and runs as the `agent` user in `/workspace`. The service waits for local filesystems and `/workspace` and `/home/agent` dependencies; its isolated `CODEX_HOME` and Unix socket live under `/run/ac-<runId>`. The host looks up the container leader via `machinectl` and accesses the socket through `/proc/<pid>/root`. No Codex control port is exposed on the bridge. Each execution creates an ephemeral thread with the `danger-full-access` sandbox mode and `never` approval policy. Commands run with the permissions of the container's `agent` user. Once the service exits, its process group and runtime directory are cleaned up, and the control plane periodically cleans up credential files. New instances bind-mount the user's host directory to `/workspace`, which persists across container destruction; intra-user project isolation is not yet implemented. `/home/agent` and sessions are not guaranteed to persist. Custom host mounts still require separate asset authorization.

Verify on NixOS with the command below. The script creates a new blueprint, creates a Run, and sends a real model request to the specified source.

```sh
CODEX_SOURCE_ID=primary CODEX_MODEL=gpt-5.2 bash tests/nixos_codex_smoke.sh
```

The local protocol test uses an installed Codex binary and a mock upstream without using real provider keys.

```sh
cargo test --locked --bin agentcluster real_app_server_with_mock_responses -- --ignored
```

## Nix Packages

[Agent v1 Format and Distribution](docs/distribution.md) explains fields, resource bindings, and NixOS configuration examples. A standalone package can be generated directly from a dedicated directory:

```sh
cargo run --locked -- pack agents/douyin > douyin.agent.json
```

Import the file at `/agent-import`, or select the entire `agents/douyin` directory. The example declares the Codex engine, `curl`, `jq`, and one Skill. On the Nix side, `lib.mkAgent` produces the software closure and `lib.mkAgentContainer` provides the host-side container configuration; the Rust driver builds and starts/stops containers. Codex blueprints use App Server mode; the service startup command is fixed by the platform and does not use `engine.args`.

## Verification

```sh
cargo fmt --check
cargo test --locked
nix flake check path:.
```

Nix checks require Nix; real provider requests, target host networking, and container execution must be verified separately.

On an isolated development database with bridge networking, NixOS container support, and the control plane environment variables above, run `bash tests/nixos_instance_smoke.sh`. The script imports a test package via HTTP, starts a container, and checks systemd status, then revokes the Run credential. It writes a Source and an Agent definition to the database. When the control plane uses a custom database path, pass the same `AGENTCLUSTER_DB` when running the script; if a Run fails, the script attempts to print the instance error from that database, or prints the query command if the database is root-only.

## Topics

`nixos` · `nix-flakes` · `nix-container` · `ai-agents` · `agent-skills` · `reproducible`

## License

Licensed under the [Apache License, Version 2.0](LICENSE). Unless you explicitly state otherwise, any contribution intentionally submitted for inclusion in this repository shall be licensed under Apache-2.0 (see [CONTRIBUTING.md](CONTRIBUTING.md)).
