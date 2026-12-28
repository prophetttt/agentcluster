# agentcluster (NixOS Runtime Node Agent)

[![License](https://img.shields.io/badge/License-Apache_2.0-blue.svg)](LICENSE)

Declarative NixOS container runtime and workspace node agent for multi-host AI Agent clusters.

`agentcluster` 已精简为运行在每台 NixOS 宿主机上的 **Runtime Node Agent**。用户认证、中心调度路由、项目/任务编排以及 LLM 流式网关分别运行在独立微服务与各自数据库中，本服务只负责本机的：

- **Workspace 托管**：维护 `local_workspaces`（`workspace_id`、`storage_key` 与单调递增的 `epoch` fencing token），按租户锁节点，拒绝过期 `epoch` 请求。
- **NixOS 容器池运行时**：缓存并构建 `agent.nix` 角色包，使用 `nixos-container`、`machinectl` 与 `systemd` 按需创建、复用、限额调整和回收容器。
- **租户共享网络与端口互斥**：同一租户在本机共享一个 `/32` 私网 IPv4、一对 veth 与 Linux netns，并在 SQLite 事务中预留监听端口避免冲突。
- **三种 LLM 接入模式**：支持 `gateway`（平台网关 + Ed25519 Run JWT 与 JWKS 验签）、`runtime`（租户自带 API + API Key，按执行注入容器环境变量）和 `builtin`（角色包与引擎内置账号，如 Codex 自带 GPT/AGY 登录态）。设计取舍与安全边界见 [ADR 0013](docs/adr/0013-llm-modes-and-security-boundaries.md)。
- **Codex 单回合执行**：通过 systemd 模板 `codex-agent@<runId>.service` 与 Unix Socket 驱动容器内执行单轮任务。

## 数据库（仅本机 SQLite）

本节点只依赖 `rusqlite` 管理一个独立的本地 SQLite 文件（默认 `./agentcluster.sqlite3`），重启即可在本地自治对账，不连接任何远端数据库。迁移脚本位于 `migrations/`（`0001_node_runtime.sql`、`0002_debug_blueprints.sql`、`0003_llm_credentials.sql`），包含单例 `node_meta`（持久化 `draining` 开关）以及以下主要业务表：

1. `local_workspaces`：本地工作区目录映射、`epoch` 防脑裂代次和磁盘配额。
2. `local_tenant_networks`：本机网桥上的租户 `/32` IPv4 分配及租户级 cgroup 配额。
3. `revision_cache`：已校验的不可变 `agent.nix` 角色包缓存及 `/nix/store/...` 构建结果路径。
4. `instances`：本机容器状态与 cgroup 资源限额（`cpu_percent`、`memory_bytes`、`tasks_max`、`changing`）。
5. `instance_ports`：同租户共享 netns 内的 `(tenant_id, protocol, port)` 监听预留，实例进入 `stopped` / `failed` 时由触发器自动释放。
6. `executions`：本地 Run 租约、token 文件投递/清理状态及 Codex 回合结果；部分唯一索引限制同一 Session 只有一个活跃 Run。
7. `personal_blueprints`：按租户保存的未实例化个人蓝图配置（固定 `revision_id` 与覆盖后的 `runtime_settings`）。
8. `llm_credentials`：按租户保存的 `runtime` 模式 LLM API 地址与密钥（不进入 `agent.nix` 或 `/nix/store`）。
9. `codex_sessions` 保存节点本地会话绑定、版本和最近一次成功的加密检查点。

## 快速开始

### 启动节点服务

```sh
export AGENTCLUSTER_NODE_ID=nixos-01
export AGENTCLUSTER_NODE_TOKEN=your-node-token
export AGENTCLUSTER_DB=/var/lib/agentcluster/node.sqlite3
export AGENTCLUSTER_NODE_KEY_FILE=/var/lib/agentcluster/node.key
export AGENTCLUSTER_BRIDGE=br-agent
export AGENTCLUSTER_IP_POOL=10.247.0.128/25
export AGENTCLUSTER_INSTANCE_ROOT=/var/lib/agentcluster
export AGENTCLUSTER_FLAKE_REF="path:/nix/store/<agentcluster-flake-store-path>"
export AGENTCLUSTER_GATEWAY_URL="http://gateway.internal:8787/providers/openai/v1"

cargo run --locked -- serve --host 0.0.0.0 --port 8080
```

> CLI 保留 `control` 作为 `serve` 的兼容别名；`AGENTCLUSTER_NODE_TOKEN` 未设置时会回退读取 `AGENTCLUSTER_ADMIN_TOKEN`。本地调试也可传 `--no-auth` 或 `AGENTCLUSTER_NO_AUTH=1`。

### 打包角色包与导出 OpenAPI

```sh
# 打包内置示例角色包为 JSON
cargo run --locked -- pack agents/codex > codex.agent.json

# 导出节点内部 API 的 OpenAPI 3.1 描述
cargo run --locked -- openapi > docs/api/openapi.json
```

## 主要内部接口（`/internal/v1/...`）

除 `GET /healthz` 和 `GET /internal/v1/jwks.json` 外，所有接口均需 `Authorization: Bearer $AGENTCLUSTER_NODE_TOKEN`。完整契约见 [docs/api/openapi.json](docs/api/openapi.json)。

| 方法与路径 | 用途 |
| --- | --- |
| `GET /healthz` | 节点存活探针 |
| `GET /internal/v1/jwks.json` | 暴露节点 Ed25519 公钥（`kid = node_id`），供远端 LLM 网关验签 Run JWT |
| `GET /internal/v1/node` | 查询节点 `nodeId`、`draining` 状态与活跃执行/实例统计 |
| `PUT /internal/v1/node/drain` | 切换排空维护状态，设为 `true` 后拒绝接收新执行并返回 `503 node_draining` |
| `PUT/GET/DELETE /internal/v1/workspaces/{workspaceId}` | 登记/推进 `epoch`、查询或销毁工作区（销毁会清理本地目录） |
| `PUT/GET/DELETE /internal/v1/tenants/{tenantId}/network` | 指定、查询或释放租户 `/32` IPv4 |
| `GET/PUT /internal/v1/tenants/{tenantId}/resources` | 查询或设置租户在本机的 cgroup 配额上限 |
| `PUT /internal/v1/tenants/{tenantId}/instances/{instanceId}/resources` | 在线调整运行中容器的 CPU、内存、TasksMax 上限 |
| `POST /internal/v1/revisions/preview` | 静态解析并预览 `agent.nix` 角色包声明 |
| `PUT /internal/v1/revisions/{revisionId}` | 预缓存不可变角色包 |
| `GET/PUT/DELETE /internal/v1/personal-blueprints`、`/{blueprintId}` | 管理租户级未实例化个人蓝图配置 |
| `GET/PUT/DELETE /internal/v1/llm-credentials`、`/{credentialId}` | 管理租户级 `runtime` 模式 LLM API 凭证（响应仅含 `apiKeyHint`） |
| `POST /internal/v1/instances/retire` | 立即销毁匹配的空闲容器并释放端口 |
| `POST /internal/v1/executions` | 预留或复用容器；仅在 `gateway` 模式下签发并投递 Ed25519 Run JWT（响应不含原始 JWT） |
| `GET/DELETE /internal/v1/executions/{runId}` | 查询执行状态或取消执行/停止回合 |
| `POST /internal/v1/executions/{runId}/turn` | 触发容器内 `codex-agent@<runId>.service` 单回合执行 |

## 容器回收后继续 Codex 会话

在 `POST /internal/v1/executions` 的常规参数中加入 `"userId":"usr_a","sessionId":"ses_a","expectedSessionVersion":0`。成功结束后换新 runId，保留同一 sessionId，将 expectedSessionVersion 改为 1，然后照常提交 `/turn`。只传 sessionId 时节点自动使用最新版本，未知 ID 会新建。省略 sessionId 和版本仍为临时线程。

首版要求同一节点、用户、工作区代次、角色配置和独占实例（`maxConcurrentTasks=1`）。保留 SQLite 和 `$AGENTCLUSTER_INSTANCE_ROOT/.codex-session-key`，禁止将密钥放入共享目录。仅恢复上一成功版本的对话，不恢复进程、工具状态或未发布文件。详见 [Java 接入说明](docs/java-control-plane-readme.md#codex-原生恢复) 和 [ADR 0016](docs/adr/0016-persistent-agent-sessions.md)。

## 停机维护流程

从启用过常驻 Listener 的旧版本升级前，请先按 [ADR 0014 第 5.4 节](docs/adr/0014-event-triggers-and-resident-listeners.md#54-旧节点切换) 排空旧监听、备份并核对事件。新节点只接收 Run，监听配置迁到 Java Trigger Service。

1. 调 `PUT /internal/v1/node/drain` 传 `{"draining": true}`。
2. 轮询 `GET /internal/v1/node`，等待 `stats.activeExecutions` 归零。
3. 执行宿主机重启、内核或 NixOS 升级；本地 SQLite 与 `/var/lib/agentcluster/workspaces/` 保留在原盘。
4. 节点恢复后重启 `agentcluster serve`，调 `PUT /internal/v1/node/drain` 传 `{"draining": false}` 恢复接单。

## NixOS 测试

在启用 Flakes 的 x86_64 或 ARM64 NixOS 测试机上，从仓库根目录运行。Git Flake 只包含已跟踪的文件，新增源码和迁移文件应先加入 Git。

```sh
nix develop .#tests -c bash tests/nixos.sh
```

默认运行格式检查、Clippy、全部 Rust 测试（包括使用本地模拟响应的 Codex app-server）和当前架构的所有 Flake 检查。需要允许本机回环连接，无需启动节点或提供模型密钥。

加上 `--host` 会创建真实容器。请使用独立的测试数据库和网桥，按上面的节点配置启动本分支版本的 Runtime，确保 `AGENTCLUSTER_FLAKE_REF` 指向本分支的 Nix store 快照。只在测试节点的 **服务进程** 中设置以下 Run 回调地址，保留本机 18787 端口给测试脚本，不要使用生产回调凭证。

```sh
export AGENTCLUSTER_SCHEDULER_URL=http://127.0.0.1:18787
```

在同一宿主机的测试终端导出匹配的 `AGENTCLUSTER_NODE_TOKEN`，确认 sudo 可用。节点默认地址为 `http://127.0.0.1:8080`，可用 `AGENTCLUSTER_NODE_URL` 修改。若节点启用了 append-only，请在测试终端也导出 `AGENTCLUSTER_WORKSPACE_MODE=append-only`。

```sh
nix develop .#tests -c bash tests/nixos.sh --host
```

默认模式验证 Workspace 跨容器替换的持久性，append-only 模式验证两个容器的共享只读目录和独立输出目录。接收器对每个测试事件先返回 503，再返回 202，脚本核对重投内容、事件 ID 及节点发件箱状态。脚本结束时尝试取消 Run、回收容器并删除工作区。节点仍可保留缓存和事件历史。上述命令均不会调用真实 LLM Gateway。

单独重跑实机验收脚本：

```sh
# 验收 JWKS、Ed25519 Run JWT、共享 netns、端口冲突、cgroup 扩容、容器回收与 Workspace 持久化
AGENTCLUSTER_NODE_TOKEN=your-node-token bash tests/nixos_instance_smoke.sh

# 验收 Codex 容器内单回合执行与远端 LLM 网关链路
AGENTCLUSTER_NODE_TOKEN=your-node-token CODEX_MODEL=gpt-5.2 bash tests/nixos_codex_smoke.sh
```

### 在宿主机验证销毁后恢复 Codex 会话

使用本分支的 Runtime、持久化的 `AGENTCLUSTER_INSTANCE_ROOT` 和可访问 https://api.deepseek.com 的容器网络。脚本使用 runtime 模式直连 [DeepSeek Responses API](https://api-docs.deepseek.com/guides/responses_api/)，无需 Gateway。两轮真实推理会消耗 API 额度。需要 Bash、curl、jq、coreutils 和查看本机 `nixos-container list` 的 sudo 权限。打包时依次使用 `AGENTCLUSTER_BIN`、`./result/bin/agentcluster` 或 Cargo。

```sh
# 本地调试节点已使用 --no-auth 启动时，在另一个终端执行
AGENTCLUSTER_NO_AUTH=1 bash tests/nixos_session_resume.sh

# 开启认证时，预先导出 AGENTCLUSTER_NODE_TOKEN 并取消 AGENTCLUSTER_NO_AUTH
bash tests/nixos_session_resume.sh
```

默认模型为 `deepseek-flash`，可通过 `DEEPSEEK_MODEL` 覆盖。脚本在终端隐藏输入 API Key，也可读取已设置的 `DEEPSEEK_API_KEY`。两轮共用同一临时凭证，节点按现有 runtime 机制在 SQLite 中明文保存密钥并注入容器。脚本退出时尝试删除凭证记录，强制终止或清理失败可能留下记录。请使用独立测试密钥，无认证节点仅监听回环地址。脚本默认访问 `http://127.0.0.1:8080`，可用 `AGENTCLUSTER_NODE_URL` 指向同一宿主机上的其他端口。调试开关只影响脚本发送的请求，不修改节点鉴权配置。

每次测试都使用新租户，需要独立的 IPv4 地址。请在**启动节点服务的终端**设置 `AGENTCLUSTER_IP_POOL`，使用 `sudo --preserve-env` 时也要包含该变量。仅在脚本终端设置地址池对已运行的节点无效。若节点未配置地址池，可以在测试终端指定一个已确认空闲、可经测试网桥路由的私网地址，例如 `AGENTCLUSTER_SMOKE_CIDR=10.247.0.200/32`。请按实际网络替换示例，避免复用网关或其他租户地址。创建执行时 `ip_pool_missing` 表示未配置地址池且未绑定地址，`ip_pool_exhausted` 表示地址池已用尽。

若指定 /32 时 `PUT tenants/.../network` 返回 409，请检查之前的测试是否仍持有这个地址。确认旧测试已结束后，可在重跑时同时设置 `AGENTCLUSTER_PREVIOUS_SMOKE_TENANT=ten_resume_...` 和 `AGENTCLUSTER_SMOKE_CIDR`。从上次成功创建 Run 的日志复制完整租户 ID。仅当旧测试租户的地址匹配时，脚本才会回收其空闲实例并尝试解绑。不会取消旧 Run。新租户绑定成功后才提示输入密钥。

脚本创建独立租户和工作区，让 Run A 记住随机码并只回答 SAVED。确认旧容器已从宿主机列表消失后，Run B 使用同一 sessionId 和输入版本 1，在新实例回答原验证码。仅当输出匹配且清理完成时打印 PASS。退出时尝试取消未完成的 Run、回收测试容器、释放测试租户的 IP 并删除测试工作区。执行记录和角色缓存仍会保留。

## 事件触发与常驻监听

Trigger、Scheduler 和 Runtime 的开发分工、接口样例与联调顺序见 [ADR 0014](docs/adr/0014-event-triggers-and-resident-listeners.md)。

## Append-only Workspace

共享只读 Workspace、容器输出目录和原子发布的配置见 [Append-only Workspaces](docs/append-only-workspaces.md)。

## 验证命令

```sh
cargo fmt --check
cargo clippy --all-targets --locked -- -D warnings
cargo test --locked
nix flake check path:.
```
