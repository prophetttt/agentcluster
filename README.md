# agentcluster

Rust 控制面与独立 LLM 流式网关。配置和用量保存在 SQLite；Agent Nix 定义可导入数据库。在 NixOS 宿主上，首次 Run 会构建系统并启动容器。

从[项目设计](docs/project-design.md)了解组件与权限，按[多用户网络、实例调度与任务执行路线图](docs/agent-runtime-roadmap.md)实施方案 B 和 NixOS 验收。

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

可信调度方从已认证用户会话取得 userId，以管理员 Bearer 令牌向控制面 POST `/api/v1/runs`。不要把管理员凭证交给终端用户。请求示例可保存为 scope.json。

```json
{"blueprintId":1,"userId":"alice","taskId":"task-1","ttlSeconds":900}
```

有效期为 1 至 3600 秒。首次请求先构建并启动容器，成功后才返回 agentId、instanceId、containerName、runId、凭证 id 和 expiresAt；响应不含网关 token。控制面把一次性 token 交付到容器内 `/run/agentcluster/runs/<runId>.token`，数据库只保存哈希及交付状态。交付成功后凭证才可用于网关认证。构建、启动或交付失败返回 503，凭证不生效。重复活动任务、容量不足或未绑定可用 Source 返回 409。使用 DELETE `/api/v1/agent-credentials/{id}` 取消当前租约。执行中的 Run 需确认进程退出才释放名额，已开始的流可继续；过期或撤销的 token 文件由控制面定期清理。重试会获得新的 Run。用量接口支持 userId 筛选。

宿主需启用 NixOS 的 `boot.enableContainers`，提供 `AGENTCLUSTER_BRIDGE`、绝对路径的 `AGENTCLUSTER_INSTANCE_ROOT` 和指向不可变 `/nix/store` flake 源码的 `AGENTCLUSTER_FLAKE_REF`。控制进程需要 `nix`、`nixos-container`、`machinectl`、`systemctl` 命令及创建容器的宿主权限。当前驱动仅支持 bridge、普通环境变量、tmpfs 与 CPU、内存、进程数限制；挂载、密钥和数据库绑定会在启动时拒绝。构建结果由 Nix store 缓存，缓存键包含包文件、生成的 flake 和实际构建配置。单独修改调度配额或模型绑定不会改变构建键；当前请求会等待构建和启动完成。容器内的 Agent 任务循环尚未接入，因此当前只完成凭证文件交付，尚无进程使用它。

后续接入的任务循环需读取容器内的凭证文件，以 `Authorization: Bearer <token>` 请求容器可达的模型网关地址。网关自动填充 Agent、实例、Source、Task 和 Run。对应的 X-* 请求头可省略，冲突返回 403，凭证无效或过期返回 401。X-Client-Request-ID 仍由调用方提供。凭证文件由同一实例内的 `agent` 账号读取，因此实例策略当前只允许按用户或按任务隔离。

`/sources` 的用量概览调用 `GET /api/v1/usage/summary`。请求与尝试记录写入 SQLite，供以后按 Agent、Task 和 Run 统计。

## Nix 包

[Agent v1 格式与分发说明](docs/distribution.md) 包含字段、资源绑定和 NixOS 配置示例。独立包可直接从专用目录生成。

```sh
cargo run --locked -- pack agents/douyin > douyin.agent.json
```

在 `/agent-import` 导入该文件，或选择整个 `agents/douyin` 目录。示例声明了 Codex 引擎、curl、jq 和一个 Skill。Nix 侧由 `lib.mkAgent` 生成软件闭包，`lib.mkAgentContainer` 提供宿主侧的容器配置；Rust 驱动负责构建和启停容器。Codex 任务循环及其到网关的协议适配尚未实现。

## 验证

```sh
cargo fmt --check
cargo test --locked
nix flake check path:.
```

Nix 检查需安装 Nix；真实供应商请求和目标宿主机的网络、容器运行还需单独验收。

在配置好 bridge、NixOS 容器支持及上述控制面环境变量的独立开发数据库上，可运行 `bash tests/nixos_instance_smoke.sh`。它经 HTTP 导入测试包、启动容器并检查 systemd 状态，随后撤销 Run 凭证。该测试会向数据库写入一个 Source 和 Agent 定义。控制面使用自定义数据库路径时，运行脚本也要设置相同的 `AGENTCLUSTER_DB`；Run 失败时，脚本会尝试从该数据库打印实例错误，若数据库仅 root 可读则给出查询命令。
