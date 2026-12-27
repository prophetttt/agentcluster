# Agentcluster 项目约定

## 当前定位

本仓库已精简为面向多台 NixOS 宿主机的 **NixOS Runtime Node Agent**（单机运行时节点服务），只负责：

- 管理本机 `local_workspaces` 目录绑定与 `epoch` 防脑裂校验；
- 维护本机 `br-agent` 上的租户私网 `/32` IPv4、共享 netns 和端口预留；
- 构建并缓存 NixOS `agent.nix` 角色包镜像，按需启停、复用与回收 `nixos-container` 容器；
- 通过本机 Ed25519 私钥签发短期 Run JWT 并投递到容器内 `/run/agentcluster/runs/<runId>.token`，同时对外暴露 `/internal/v1/jwks.json` 供远端 LLM Stream 网关验签；
- 通过 systemd 与 Unix Socket 驱动容器内的 `codex-agent@<runId>.service` 执行单回合指令。

用户认证（Auth）、全局项目/任务编排（Central Control Plane / Router）、上游 API 密钥与流式转发（LLM Stream Gateway）以及管理前端均拆到独立微服务和各自数据库中，本仓库不再包含这些模块。

## 模块结构

- `src/main.rs`：CLI 入口，支持 `serve`（保留 `control` 别名）、`pack`、`openapi`、`publish`。
- `src/node_api.rs`、`src/node_api/turns.rs`、`src/node_api/openapi.rs`：节点内部 HTTP API（`/healthz`、`/internal/v1/**`）与 OpenAPI 3.1 文档生成。
- `src/listeners.rs`、`src/listener-service.nix`、`src/outbox.rs`：常驻 Listener 专用容器生命周期、单调时钟租约守护、`/run/agentcluster/listener.sock` 本地事件套接字，以及 `run.ended.v1` / `listener-events` 持久化发件箱与退避重投（[ADR 0014](docs/adr/0014-event-triggers-and-resident-listeners.md)）。
- `src/run_token.rs`：节点级 Ed25519 密钥持久化、RFC 8037 JWKS 与 Run JWT 签发/验签。
- `src/migrations.rs`、`migrations/0001_node_runtime.sql`..`0006_listeners_and_outbox.sql`：统一使用 `rusqlite` 管理的本机 SQLite `STRICT` 表（含 `node_meta`、常驻 `listeners` 与两个事件发件箱）。
- `src/scheduler.rs`、`src/network.rs`、`src/resources.rs`：工作区 `epoch` 校验、角色包缓存、容器池复用、租户私网 IP/端口互斥、cgroup 配额与运行时扩容。
- `src/instance_runtime.rs`、`src/instance_runtime/user_network.rs`、`src/codex-service.nix`、`src/engine/`：NixOS 容器驱动、网络命名空间挂载、凭证投递与可插拔 Agent Engine 客户端。

## 安全与约束

- 平台 LLM Gateway 的上游供应商 API 凭证永不进入本节点、SQLite 或 Nix store。
- `runtime` 模式的用户自带 LLM API 凭证仅存于本机 SQLite `llm_credentials` 表（按租户隔离），永不进入 `agent.nix` 或 Nix store。
- 节点 HTTP 响应永不返回原始 Run JWT 或明文 `apiKey`（凭证接口仅返回脱敏 `apiKeyHint`）。
- 三种 LLM 模式（`gateway`、`runtime`、`builtin`）的设计思想与攻击面边界见 [ADR 0013](docs/adr/0013-llm-modes-and-security-boundaries.md)。
- `AGENTCLUSTER_NODE_KEY_FILE` 保存 Ed25519 PKCS#8 私钥（`0600`），`/internal/v1/jwks.json` 只暴露公钥。
- 停机维护前调用 `PUT /internal/v1/node/drain` 设为 `draining: true`，拒绝接新执行并等本地 `activeExecutions` 归零。

## 验证

```sh
cargo fmt --check
cargo clippy --all-targets --locked -- -D warnings
cargo test --locked
nix flake check path:.
```
