# agentcluster

[![License](https://img.shields.io/badge/License-Apache_2.0-blue.svg)](LICENSE)

Declarative AI Agent Clusters on NixOS.
Pack every Agent's Skills + Software dependencies into reproducible nix-container units.

基于 NixOS 与 nix-container 的声明式 AI Agent 集群：像打包软件一样，把 Agent 的 Skill 与依赖工具一次性锁死、随处复现。

Rust 控制面与独立 LLM 流式网关。配置和用量保存在 SQLite；Agent Nix 定义可导入数据库。在 NixOS 宿主上，首次 Run 会构建系统并启动容器。

从[项目设计](docs/project-design.md)了解组件与权限，按[多用户网络、实例调度与任务执行路线图](docs/agent-runtime-roadmap.md)实施[用户 IP 与端口预留](docs/adr/0007-user-networks-and-scale-out.md)，并完成 NixOS 验收。

## Why Nix?

| 痛点 | 传统方式（Docker / 本地裸跑） | agentcluster（Nix + nix-container） |
| --- | --- | --- |
| Skill 能跑吗？ | 只复制了 `SKILL.md`，缺 `ffmpeg` / `python` / `rg` 等依赖 | Skill 与所需软件包在同一个 Nix 表达式里声明，开箱即用 |
| 环境一致性 | “在我机器上能跑，换台机器就报错” | Flake 锁定输入版本，跨机器可复现 |
| 隔离与安全 | Agent 裸跑在宿主机，随时可能误删或读走密钥 | 每个 Agent 跑在独立的 `nix-container` 中，边界清晰 |
| 多 Agent 编排 | 多个 Dockerfile 又重又难维护 | 轻量共享 `/nix/store`，缓存命中后快速构建与启停多个容器 |

> **架构与平台依赖**：架构本身支持微服务拆分（前端静态资源、Rust 控制面、独立模型网关与 Agent 工作负载均可解耦部署）；但**核心容器层硬依赖 NixOS**（依赖 `boot.enableContainers`、`nixos-container`、`machinectl` 与 `systemd-run` 等宿主能力）。底层为 NixOS 共享内核容器，尚不提供面向不可信代码的强隔离；草稿保存不会自动构建、授权或启动容器，详见[当前运行说明](#运行)与[分发说明](docs/distribution.md)。

## 核心概念：声明式 Agent 单元

一个 `agent.nix` 把引擎、Skill（目录内须含 `SKILL.md`）与软件依赖打包进同一个 Nix derivation（`agentcluster.lib.mkAgent`），再由 `agentcluster.lib.mkAgentContainer` 生成宿主侧容器配置。以下摘自仓库真实示例 [agents/douyin/agent.nix](agents/douyin/agent.nix) 的核心字段：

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

- **Skill 与软件强绑定**：`skills`、`software` 与 `engine.package` 一起进入同一个 `/nix/store` 产物，并写入 `share/agentcluster/manifest.json`（记录软件版本及传入的 `nixpkgsRev`）。
- **凭证与包分离**：包内文件均视作公开内容并进入 Nix Store；API 凭证由 SQLite 与控制面管理，`secrets` / `databases` 只声明引用，不会自动授予访问权。
- 完整字段与覆盖规则见 [Agent v1 定义和分发](docs/distribution.md)。

## 快速开始

在支持 Nix Flakes 的 Linux 环境（`x86_64-linux` / `aarch64-linux`）下：

```sh
# 1. 验证运行时、Agent 包与容器配置求值
nix flake check github:prophetttt/agentcluster

# 2. 克隆仓库并打包内置示例 Agent（生成可分发 JSON）
git clone https://github.com/prophetttt/agentcluster.git
cd agentcluster
nix run . -- pack agents/douyin > douyin.agent.json

# 3. 启动 Rust 控制面（SQLite 默认 ./agentcluster.sqlite3）
AGENTCLUSTER_ADMIN_TOKEN=your-token nix run . -- control --host 127.0.0.1 --port 8080
```

> 仅在本地开发环境使用 Cargo 启动、配置独立模型网关或在 NixOS 宿主运行容器，见下方[运行](#运行)与[向 Codex 下发指令](#向-codex-下发指令)。

## 运行

设置 `AGENTCLUSTER_DB` 可指定 SQLite 文件，默认 `./agentcluster.sqlite3`。控制面需要管理员令牌：

```sh
AGENTCLUSTER_ADMIN_TOKEN=your-token cargo run -- control --host 127.0.0.1 --port 8080
```

`frontend/` 中的页面和静态资源由 NGINX 提供；Rust 控制面只提供 `/api/v1/` 接口。导入页支持单文件、文本目录、独立 Agent 包及固定提交的 GitHub 包。Rust 静态解析声明，管理员可以预览并覆盖部署参数。保存不会构建 Nix、启动容器或授予资源访问。

控制面和模型网关共用同一 SQLite 文件。在 `/sources` 创建 Source 后运行 `cargo run --bin model_gateway`。需要默认上游时可运行 `cargo run -- api-config set model-gateway https://api.openai.com/v1 /path/to/provider-key.txt`。

`/api/v1/assets` 登记通用资产的类型和符号引用。定义保存时，数据库、目录、密钥需求写入 `blueprint_asset_requirements` 并校验类型；`instance_asset_grants` 为后续运行时授权保留。登记和声明不会自动授予容器访问权。

## 从 0010 升级至 0011

1. 暂停派发，等待旧 Run 和模型流结束，确认旧容器中没有仍需保留的执行或未导出的文件。停止控制面和网关，备份完整 SQLite 数据库及容器内需保留的数据。禁止混跑新旧版本。
2. 启动新版控制面执行迁移。旧版仍有活动授权时迁移会拒绝继续。旧实例缺少可信版本，迁移将其标记为待回收，控制面会销毁这些容器。已有可运行蓝图会写入第一份不可变版本。回滚需停止新版并恢复升级前备份。
3. 旧项目保留在库中，归属未确认前不返回给任何用户。核对项目 ID 和所有者后，停止控制面并在相同 AGENTCLUSTER_DB 下执行 `cargo run --locked -- assign-project 42 alice`。重复指定同一所有者安全，禁止借此转移项目。随后启动控制面与网关。

每个 SQLite 路径只允许一个控制面和一个网关持有各自的本机文件锁。不要删除正在使用的锁文件。这项保护适用于单机，尚不支持多副本滚动升级。

## 项目和版本

项目列表和创建接口仅对管理员开放。可信服务在校验用户会话后设置 `X-Agentcluster-User`，省略时使用管理页面默认用户 `admin`。应覆盖外部同名头。Run 的可选 `projectId` 必须属于请求中的 userId。项目隔离当前覆盖元数据和实例选择。蓝图、Source、资产仍由管理员统一管理，尚未开放终端用户直接访问。

每次保存配置产生新的不可变版本。Run 在预留时固定 revisionId，后续配置更新不会改变已预留的任务。当前新任务跟随最新版本。蓝图 API 的 agentId 保留旧模板标识，Run 返回用户专属 agentId。用量可按模板汇总或按用户 Agent 过滤。taskId 在同一用户下绑定一个 Agent 和项目，重试时 generation 递增。

## 实例凭证

升级时先停止旧网关。迁移 0005 会清空旧共享令牌；迁移 0008 会撤销没有真实容器支撑的旧调度 Run 凭证。每个实例需要重新签发凭证。

在 /agent-import 保存绑定了 Source 的定义。当前默认按用户分配，每个定义最多 20 个实例，每实例最多一个未结束 Run，忙时在配额内扩容，旧版正数并发配置统一按 1 执行，空闲 600 秒回收。也可按任务分配。跨用户共享实例已禁用。回收每 15 秒检查一次，分配前也检查。关闭回收将长期占用名额。

可信调度方从已认证用户会话取得 userId，以管理员 Bearer 令牌向控制面 POST `/api/v1/runs`。不要把管理员凭证交给终端用户。Run 针对用户的安装（installation）而非蓝图：先用 `POST /api/v1/users/{user}/agents`（`{"blueprintId":1,"displayName":"dev"}`）安装，取响应中的 `userAgentId`。请求示例可保存为 scope.json，未知字段会被拒绝。

```json
{"userAgentId":"bp-agent-...","userId":"alice","taskId":"task-1","ttlSeconds":900,"projectId":null}
```

> 接口正在按 [ADR 0010](docs/adr/0010-identity-and-user-model.md)、[ADR 0011](docs/adr/0011-task-model-and-async-dispatch.md)、[ADR 0012](docs/adr/0012-api-contract.md) 重构为 `/api/v1/me`、`/api/v1/admin` 两层，并改为异步任务派发，清单见 [API v1](docs/api-v1.md)。本节描述的是当前实现。

有效期为 1 至 3600 秒。首次请求先构建并启动容器，成功后才返回 agentId、instanceId、containerName、runId、凭证 id 和 expiresAt；响应不含网关 token。控制面把一次性 token 交付到容器内 `/run/agentcluster/runs/<runId>.token`，数据库只保存哈希及交付状态。交付成功后凭证才可用于网关认证。构建、启动或交付失败返回 503，凭证不生效。重复活动任务、容量不足或未绑定可用 Source 返回 409。使用 DELETE `/api/v1/agent-credentials/{id}` 取消当前租约。执行中的 Run 需确认进程退出才释放名额，已开始的流可继续；过期或撤销的 token 文件由控制面定期清理。重试会获得新的 Run。用量接口支持 userId 筛选。

宿主需启用 NixOS 的 `boot.enableContainers`，提供 `AGENTCLUSTER_BRIDGE`、绝对路径的 `AGENTCLUSTER_INSTANCE_ROOT` 和指向不可变 `/nix/store` flake 源码的 `AGENTCLUSTER_FLAKE_REF`。控制进程需要 `nix`、`nixos-container`、`machinectl`、`systemd-run`、`systemctl` 命令及创建容器的宿主权限。当前驱动支持 bridge、用户工作区、普通环境变量、tmpfs 与 CPU、内存、进程数限制。自定义挂载、密钥和数据库绑定会在启动时拒绝。构建结果由 Nix store 缓存，缓存键包含包文件、生成的 flake 和实际构建配置。单独修改调度配额或模型绑定不会改变构建键；当前请求会等待构建和启动完成。Codex 蓝图还需配置下文的 Gateway 地址。

Codex 服务启动时读取容器内的凭证文件，以 `Authorization: Bearer <token>` 请求容器可达的模型网关地址。网关自动填充 Agent、实例、Source、Task 和 Run。对应的 X-* 请求头可省略，冲突返回 403，凭证无效或过期返回 401。X-Client-Request-ID 仍由调用方提供。凭证文件由同一实例内的 `agent` 账号读取，因此实例策略当前只允许按用户或按任务隔离。

`/sources` 的用量概览调用 `GET /api/v1/usage/summary`。请求与尝试记录写入 SQLite，供以后按 Agent、Task 和 Run 统计。

## 用户部署配置

通过 `/api/v1/users/{user}/agents/{installationId}/settings` 读取和修改配置（现有 /agent-import 页面仍按蓝图 ID 调用，已与后端不一致，将随前端重写）。可调整蓝图开放的端口、普通环境变量、模型来源、模型及空闲回收策略。此页面需要管理员权限。详见 [用户配置、API 和验收步骤](docs/adr/0009-user-deployment-settings.md)。

**升级前先备份旧容器的 /workspace 并排空旧实例。** 迁移 0017 不自动搬迁旧文件。保存生效变更后，控制服务立即安排销毁该用户的空闲旧实例，已有 Run 结束后回收忙碌实例。重复保存相同配置不会触发重建。

## 用户 IP、实例与端口

迁移 0015 为已有个人租户建立 users 记录，调度实例通过 agent_instances.user_agent_id 引用 user_agents。agent_id 继续用于 Gateway。仅能核实归属的历史容器进入 user_instances 视图。users 用于记录身份关联，登录鉴权仍由可信控制方负责。

控制进程需要 iproute2 的 ip 和 bridge 命令。可在启动前设置 `export AGENTCLUSTER_IP_POOL=10.247.0.128/25`，通过 sudo 时也要保留该变量。示例假设 br-agent 为 10.247.0.1/24，且该地址池已从 DHCP 和其他用途排除。首次运行自动分配，之后持久保留。未设置地址池时需先手动分配，否则启动返回 409。

升级前排空旧容器。已登记的旧网段需要重新指定为单个私网 /32。管理员也可按如下方式手动绑定。

```sh
url=http://127.0.0.1:8080/api/v1/users/alice/network
auth="Authorization: Bearer $AGENTCLUSTER_ADMIN_TOKEN"
curl -fsS -H "$auth" -H 'Content-Type: application/json' -X PUT -d '{"cidr":"10.247.0.16/32"}' "$url"
curl -fsS -H "$auth" "$url"
```

同一路径的 DELETE 释放地址。非私网 /32 返回 400，地址冲突或用户有存活实例时修改返回 409。重复登记相同地址可安全重试。

同用户的所有容器共享一个 IP 和 localhost。Rust 在 SQLite 事务中分配地址并预留监听端口，Run 返回 assignedCidr，容器内可以查看 /run/agentcluster/assigned-cidr。/32 表示地址归属，eth0 使用网桥前缀。详见 [ADR 0007](docs/adr/0007-user-networks-and-scale-out.md)。

在 agent.nix 顶层声明监听端口。无 TCP 或 UDP 服务时可写 `network = { ports = [ ]; };`，Codex 的 Unix Socket 无需预留端口。

```nix
network = {
  mode = "bridge";
  ports = [
    { name = "web"; default = 8080; protocol = "tcp"; environment = "PORT"; editable = true; }
    { container = 5353; protocol = "udp"; }
  ];
};
```

相同用户的另一实例占用相同协议和端口时，创建 Run 返回 409。空闲实例仍占用端口。声明不会自动启动服务、修改程序监听地址或开放宿主端口。查询用户和实例可使用下方 SQL。

```sql
SELECT u.id AS user_id, n.cidr AS current_cidr, i.user_agent_id, i.instance_id,
       i.container_name, i.state, i.assigned_cidr AS instance_cidr
FROM users u LEFT JOIN tenant_networks n ON n.tenant_id=u.tenant_id
LEFT JOIN user_instances i ON i.user_id=u.id
WHERE u.id='alice';
```

在独立测试库可设置 `AGENTCLUSTER_SMOKE_CIDR=10.247.0.16/32` 运行 `tests/nixos_instance_smoke.sh`。脚本会为 smoke-user 登记并保留该地址，核对接口、Run 和容器文件的一致性。

## 宿主机资源配额

升级前排空 Run，备份 SQLite，停止 Control 与 Gateway。两端使用同一数据库，启动时自动执行迁移 0013 至 0015。更新 Nix 构建产物、`AGENTCLUSTER_FLAKE_REF` 及 NGINX 托管的前端。未提交的新文件可用 `nix build path:.` 构建，注意只在不含数据库、令牌等私密文件的源码目录使用。

Agent 包和部署设置中的旧 `resources` 会被忽略。迁移按已有实例固定的版本回填原上限。新实例由 Rust 分配 100% CPU、512 MiB 和 128 个任务（进程与线程合计）。默认租户额度为 20 个实例、2000% CPU 和 10 GiB，跨蓝图统计。每个蓝图的实例数上限仍单独生效。租户总额小于单实例默认值时，新实例的 CPU、内存上限取两者中的较小值。任一额度为零时禁止新建。

以下接口使用管理员 Bearer 令牌。GET 返回预算和实例预留值，实时用量可在宿主机用 `systemd-cgtop` 查看。

```sh
url=http://127.0.0.1:8080/api/v1/users/alice
auth="Authorization: Bearer $AGENTCLUSTER_ADMIN_TOKEN"
curl -fsS -H "$auth" "$url/resources"
curl -fsS -H "$auth" -H 'Content-Type: application/json' -X PUT \
  -d '{"maxInstances":4,"maxCpuPercent":400,"maxMemoryBytes":4294967296}' "$url/resources"

# INSTANCE_ID 取自上方 GET 或创建 Run 返回的 instanceId
curl -fsS -H "$auth" -H 'Content-Type: application/json' -X PUT \
  -d '{"cpuPercent":150,"memoryBytes":1073741824,"tasksMax":192}' \
  "$url/instances/$INSTANCE_ID/resources"
```

配额按已分配的上限求和，创建中和等待销毁的实例占用额度。修改总额不会重配现有容器。额度不足或降额低于已分配量返回 409。单实例调整通过 systemd 立即生效，无需重建。缩容前检查 MemoryCurrent，低于当前用量的请求返回 409。用量可能继续增长，建议空闲时缩容。宿主机重启会清除 systemd 的 `--runtime` 设置，当前未实现常驻容器恢复。

调额失败时保留新旧上限中的较大值。GET 中 `allocation=retry` 表示需要重试 PUT，成功前暂停复用该实例。`unknown` 表示旧版本缺少可回填的限制，需先回收相关实例。请通过 Control 调额，手工覆盖 systemd 属性会导致额度记录和实际限制不一致。

## 向 Codex 下发指令

升级时先排空旧 Run 并停止两个服务。迁移 0012 增加 codex_turns 表。已启动的容器没有新服务模板，请导入新的 [Codex 蓝图](agents/codex/agent.nix) 或在旧 Run 结束后重新保存配置，让后续 Run 使用新构建。升级前保存容器内需要保留的文件。

1. 在 /sources 添加 **OpenAI Responses** 来源（协议 openai-responses）。填写上游 API 基址，例如 https://api.openai.com/v1。Gateway 会追加 /responses。仅支持 Chat Completions 的上游无法执行 Codex 任务。
2. 网关默认监听所有 IPv4 接口（`0.0.0.0:8787`）。请用防火墙限制访问，或设置 `MODEL_GATEWAY_HOST` 仅监听宿主机的网桥地址。下方 `AGENTCLUSTER_GATEWAY_URL` 中的 `10.1.0.1` 需换成容器可达的实际网桥地址。控制面与网关使用同一 AGENTCLUSTER_DB，分别在两个终端启动。

```sh
./result/bin/model_gateway
```

```sh
# 保留原来启动控制面所需的管理员令牌、网桥和 Nix 环境
export AGENTCLUSTER_GATEWAY_URL=http://10.1.0.1:8787/providers/openai/v1
./result/bin/agentcluster control --host 127.0.0.1 --port 8080
```

3. 导入 agents/codex 并绑定该来源。通过上文的 POST /api/v1/runs 创建 Run 后，使用响应里的 runId。下面的 alice 必须匹配创建 Run 的 userId。模型取蓝图 llm.model，未设置时须在请求里提供 model。

```sh
turn="http://127.0.0.1:8080/api/v1/runs/$RUN_ID/turn"
auth=(-H "Authorization: Bearer $AGENTCLUSTER_ADMIN_TOKEN" -H "X-Agentcluster-User: alice")
curl -i "${auth[@]}" -H 'Content-Type: application/json'   -d '{"goal":"请介绍当前工作目录","model":"gpt-5.2"}' "$turn"
curl -sS "${auth[@]}" "$turn"
```

POST 返回 202 后轮询 GET。status 为 running 时继续等待，成功时读取 output。failed、expired、cancelled 和 interrupted 为终态。每个 Run 只接受一次提交，重复执行需新建 Run。DELETE /api/v1/agent-credentials/{id} 取消执行。控制面重启会停止未完成的服务并标记 interrupted，不自动重放。结果文本保存在 SQLite，按用户和 Run 查询。

容器 PID 1 仍为 systemd。提交时才启动 `codex-agent@<runId>.service`，以 agent 用户在 /workspace 工作。服务等待本地文件系统及 /workspace 和 /home/agent 依赖，独立 CODEX_HOME 和 Unix Socket 位于 `/run/ac-<runId>`。宿主通过 machinectl 查询容器 Leader，经 `/proc/<pid>/root` 访问 Socket。没有向网桥开放 Codex 控制端口。每次执行创建临时线程，采用 workspace-write 和 never 审批策略，不支持交互式审批。服务退出后清理进程组和运行目录，凭证文件由控制面定期清理。新实例将同用户的宿主目录挂载到 /workspace，容器销毁后保留，用户内的项目尚未隔离。/home/agent 和会话不保证保留。自定义宿主挂载仍需独立的资产授权。

在 NixOS 上用以下命令验收。脚本会新建蓝图、创建 Run 并向指定来源发起真实模型调用。

```sh
CODEX_SOURCE_ID=primary CODEX_MODEL=gpt-5.2 bash tests/nixos_codex_smoke.sh
```

本地协议测试使用已安装的 Codex 和模拟上游，不使用真实供应商密钥。

```sh
cargo test --locked --bin agentcluster real_app_server_with_mock_responses -- --ignored
```

## Nix 包

[Agent v1 格式与分发说明](docs/distribution.md) 包含字段、资源绑定和 NixOS 配置示例。独立包可直接从专用目录生成。

```sh
cargo run --locked -- pack agents/douyin > douyin.agent.json
```

在 `/agent-import` 导入该文件，或选择整个 `agents/douyin` 目录。示例声明了 Codex 引擎、curl、jq 和一个 Skill。Nix 侧由 `lib.mkAgent` 生成软件闭包，`lib.mkAgentContainer` 提供宿主侧的容器配置；Rust 驱动负责构建和启停容器。Codex 蓝图使用 App Server 模式，服务启动命令由平台固定，未使用 engine.args。

## 验证

```sh
cargo fmt --check
cargo test --locked
nix flake check path:.
```

Nix 检查需安装 Nix；真实供应商请求和目标宿主机的网络、容器运行还需单独验收。

在配置好 bridge、NixOS 容器支持及上述控制面环境变量的独立开发数据库上，可运行 `bash tests/nixos_instance_smoke.sh`。它经 HTTP 导入测试包、启动容器并检查 systemd 状态，随后撤销 Run 凭证。该测试会向数据库写入一个 Source 和 Agent 定义。控制面使用自定义数据库路径时，运行脚本也要设置相同的 `AGENTCLUSTER_DB`；Run 失败时，脚本会尝试从该数据库打印实例错误，若数据库仅 root 可读则给出查询命令。

## Topics

`nixos` · `nix-flakes` · `nix-container` · `ai-agents` · `agent-skills` · `reproducible`

## License

Licensed under the [Apache License, Version 2.0](LICENSE). Unless you explicitly state otherwise, any contribution intentionally submitted for inclusion in this repository shall be licensed under Apache-2.0 (see [CONTRIBUTING.md](CONTRIBUTING.md)).
