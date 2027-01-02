# ADR 0017 由外部 Harness 驱动临时 NixOS 执行环境

**状态**　Rust 只提供无状态环境。NixOS 实机验收和外部凭证服务接入待完成。[ADR 0016](0016-persistent-agent-sessions.md) 中的节点会话恢复记录仅供历史参考。

## 决策

每次需要本地工具时，控制面为一个 Run 分配一份有期限的租约。单纯聊天和 HTTP MCP 不占容器。主 Agent 和子 Agent 可使用同一环境版本，各自使用不同的 Run、上下文和临时目录。是否委派、并发数、工具审批和费用上限由外部 Harness 与控制面决定。节点不自行生成子 Agent。

| 组件 | 职责与持久数据 |
| --- | --- |
| Java 控制面 | 鉴权、绑定用户和 workspace、选择节点、批准环境版本、分配 Run、申请受限凭证授权、对账 |
| 控制面 Harness | Java Client 投递任务引用，Python PydanticAI Worker 执行全部 Workflow 和 Activity，通过私有接口回写结果。会话、指令、Skills、HTTP MCP 和工具策略归控制面，stdio 令牌仅交给可信传输进程 |
| NixOS 节点 | Nix 构建、网络和资源限额、临时容器、进程 stdio、只读共享目录、发布产物、终态事件 |
| 受信凭证服务 | 对接 Vault / 1Password / Secure Form，独立持有浏览器 profile、Cookie 和 CLI 登录态，执行获准动作 |

无状态限定在 **Agent 执行环境**。SQLite 保留 workspace、epoch、IP、配额、环境版本摘要、实例、租约、终态与 outbox。磁盘保留 Nix 缓存及共享文件。节点重启使未完成租约中断，Harness 从自己的 Session 重建新 Run。节点不注册模型引擎、不签发模型 JWT，也不保存 Agent 对话或个人密钥。

## 环境声明

见 [media](../../environments/media/agent.nix) 和 [stdio 探针](../../tests/nix/environment/agent.nix)。用 `agentcluster pack environments/media` 生成 package。只收单个 `agent.nix`，版本为 2。允许 metadata、software、stdioMcp、network.dns。software 和 stdioMcp.package 均须来自[节点白名单](../../nix/allowed-packages.txt)。变更清单后同步重建 Rust 和 flake。每个 stdio 工具有唯一名称、顶层 pkgs 包、包内可执行文件名和固定 args。保留名称 shell。节点解析静态子集，将解析结果交给固定 flake 构建，拒绝 engine、skills、llm、HTTP MCP、额外文件、挂载、环境变量及 secrets。Nix 将入口链接到 `/run/current-system/sw/bin/ac-mcp-<name>`。

节点仅保存包摘要和构建路径。环境声明中的参数可能进入 Nix store 和进程列表。只允许控制面提交已审核、无秘密的环境版本，包括注释与参数。静态校验不能识别任意字符串中藏着的秘密，也不限制通用 Shell 自行下载或运行程序。该接口不能直接开放给模型或公网。

## 调用顺序

[环境 OpenAPI](../api/openapi.json) 使用 `/internal/v1` 前缀。除 healthz 和 stdio 外，由可信控制面携带节点 Bearer。用户身份由控制面根据已认证会话推导，禁止透传用户自报的租户或用户 ID。节点令牌有全节点权限。

1. 先 PUT `workspaces/{workspaceId}`，带 tenantId 和 epoch。使用节点 IP 池，或 PUT `tenants/{tenantId}/network` 绑定空闲的私网 /32。
2. POST `environments`，提交 runId、tenantId、userId、workspaceId、workspaceEpoch、revisionId、package、ttlSeconds（1 到 3600，含构建耗时）。复用 revisionId 时包必须完全一致。每次使用新的 runId。响应 201 含 instanceId、containerName、expiresAt、workDir、artifactDir、stdioMcp 名称和仅在此响应发放的 stdioToken。响应丢失时先 GET 对账，再 DELETE 并换 runId。禁止把响应整体放入日志、聊天或 Temporal 历史。
3. 把 stdioToken 交给可信 Harness 传输进程，保存在仅该进程可读的临时文件，权限 0600，设置 `AGENTCLUSTER_STDIO_TOKEN_FILE`。通过本机或可信隧道的回环地址 `AGENTCLUSTER_STDIO_ADDR`（默认 127.0.0.1:8080）调用 `agentcluster stdio RUN_ID shell` 或 `agentcluster stdio RUN_ID MCP_NAME`。后者可直接作为 Harness 的 stdio MCP 启动命令。协议协商、initialize 和工具调用由 Harness 完成。Shell 为非交互 bash，每次调用启动新进程。**持有令牌即可使用该 Run 的 Shell**，不能当作单个 MCP 工具的受限令牌。
4. 进程以 agent 身份在 workDir 运行。共享目录 `/workspace/shared` 只读。临时写目录 `/workspace/out/<container>/runs/<runId>` 来自宿主机 `workspace-outputs/<instanceId>/runs/<runId>`。将需交付的普通文件放在 `$ARTIFACT_DIR` 顶层。租约内进程共享 UID、HOME 和文件，互不隔离。同租户容器沿用共享网络命名空间，禁止依赖 localhost 隔离凭证服务。
5. 所有进程退出后，由控制面 POST `environments/{runId}/complete` 确认成功。仍有进程或凭证操作时返回 409。节点收集并发布只读文件，GET `environments/{runId}` 返回 outcome 与 artifacts，下一 Run 用清单里的 path 读取 `/workspace/shared/published/<runId>/...`。终态沿用 run.ended.v1，消费者按 runId 查询此接口。进程退出本身不会自动宣告任务成功。
6. 放弃或失败时 DELETE `environments/{runId}` 取消且不发布。完成、取消或超时后令牌失效，异步销毁容器并清理临时输出。销毁失败需排查节点日志。清理不等于安全擦除。Harness 删除临时令牌。

自建传输时使用 WebSocket GET `environments/{runId}/stdio/{tool}` 和 `Authorization: Bearer <stdioToken>`，不带 Origin。单租约最多 8 个并发进程。客户端发送二进制 stdin（每帧及每消息最多 1 MiB），文本 `eof` 关闭 stdin 并继续读取。返回二进制首字节 1 为 stdout、2 为 stderr，剩余为原始字节。最终文本为 `{"exitCode":0}` 或错误，提前断开视为未确认。[MCP stdio 规范](https://modelcontextprotocol.io/specification/2025-06-18/basic/transports) 的消息边界由客户端和服务端处理，不能按 WebSocket 帧切分 JSON。节点不记录 stdio 内容。日志、命令回显和工具输出仍须在 Harness 侧控制。

## 凭证只按授权执行

本地用合成测试值验证，同 UID 的 Shell 能同时读到传入的环境变量和属主权限 0400 的文件。[1Password CLI 的环境变量注入](https://developer.1password.com/docs/cli/secrets-environment-variables/) 也会让子进程获得已解析的值。普通 Shell 还可以调用网络可达的调试端口。即使只读挂载也会暴露原值。故不向执行容器交付登录态、浏览器调试端口、Vault 令牌或凭证文件。Nix 可以打包客户端程序。持有原始凭证的操作需要独立的服务、账户和网络边界。

1. 用户通过独立 Secure Form 直接向受信服务提交值，或选择已有 Vault / 1Password 条目。聊天只得到不敏感的描述。控制面申请短期、单次、不可猜的 grantId，将租户、用户、节点、Run、工作区代次、期限和批准目标绑定在服务端。浏览器动作固定站点 origin、页面与字段，跳转后重新校验。CLI 动作固定程序、参数和可返回的字段。
2. 控制面 POST `environments/{runId}/credential-actions`，请求仅为 `{"grantId":"grant_…","action":"browser_fill"}`。另支持 `browser_session`、`cli_operation`。stdioToken 无权调用。节点查本地租约并向宿主机 `AGENTCLUSTER_CREDENTIAL_BROKER_SOCKET` 指定的绝对 Unix socket 发送单个 JSON，随后关闭写半边。

```json
{
  "version": 1, "nodeId": "node1", "runId": "run_1", "tenantId": "tenant1",
  "userId": "user1", "workspaceId": "ws1", "workspaceEpoch": 1,
  "deadline": 1798388780,
  "request": {"grantId": "grant_example", "action": "browser_fill"}
}
```

3. 受信服务应限制 socket 目录权限、验证对端身份、核对授权全部绑定及最新撤销状态、原子消费 grantId，在受控浏览器或 CLI 中执行。禁止向模型暴露原始 DOM、密码字段读回、截图敏感区域、Cookie、CDP、任意脚本、任意 CLI 参数和调试日志。需要业务结果时另行设计审核过的结构化输出。
4. 只接受三个字节 `OK\n` 加 EOF，对外返回 204。其他回复拒绝且不透传。未配置或通信失败返回 503。10 秒超时或异常响应后动作可能已经执行，按 grantId 查询受信服务，禁止盲重试。当前仓库只实现节点端协议，未实现 Vault、1Password、Secure Form、受控浏览器或 CLI 代理。

## 部署与验证

从已提交的发布版本导出节点源码。只把该目录交付给 NixOS，避免 `path:.` 连同控制面源码、角色和本地虚拟环境一起复制进 Nix store。后面的构建命令均在导出目录运行。

```sh
node_src="$(bash scripts/node-source.sh)"
cd "$node_src"
```

节点只支持 `serve` 和同义入口 `control` 启动的环境服务，禁止免认证。切换前先 drain、等待任务结束、停止旧服务，再备份数据库及实例目录。不要让两台节点并行管理同一地址池。

- 新库直接创建环境表。曾使用 0009 且标记为 environment 的节点，启动时在单个事务内迁移工作区、网络、版本摘要、实例、租约、产物清单与原始 outbox 记录。旧的包源码和默认配置不再缓存，请保留控制面的原始包。
- 更早的库、混合部署库或含旧会话、凭据等不兼容记录的库拒绝升级。为新服务设置新的 `AGENTCLUSTER_DB` 和 `AGENTCLUSTER_INSTANCE_ROOT`。旧库与目录由管理员另行归档。工作区文件、会话、模型密钥和签名私钥不会跨根目录自动搬迁。

在启用容器且已配置网桥、独立可用地址池的 NixOS 测试机上运行。节点令牌由受信服务管理器注入，节点和测试端需要相同值。请将示例网桥和地址池换成测试机实际配置，使用受保护的宿主机管理员 Shell 启动服务。

```sh
nix flake check path:.
nix build .#agentcluster
unset AGENTCLUSTER_NO_AUTH
export AGENTCLUSTER_NODE_ID=env-test
export AGENTCLUSTER_INSTANCE_ROOT=/var/lib/agentcluster-env
install -d -m 0700 "$AGENTCLUSTER_INSTANCE_ROOT"
export AGENTCLUSTER_DB="$AGENTCLUSTER_INSTANCE_ROOT/node.sqlite3"
export AGENTCLUSTER_FLAKE_REF="path:$(nix flake metadata --json . | jq -er .path)"
export AGENTCLUSTER_BRIDGE=br-agent
export AGENTCLUSTER_IP_POOL=10.247.0.128/25
./result/bin/agentcluster serve --host 127.0.0.1 --port 8080
```

在另一个受信终端运行 `bash tests/nixos_environment_smoke.sh`。脚本创建独立测试租户，使用两份真实租约，结束后删除测试工作区和网络绑定。也可指定空闲的 `AGENTCLUSTER_SMOKE_CIDR`。测试节点不要连接生产 Scheduler。

| 验证 | 能证明的范围 |
| --- | --- |
| `cargo test --locked -- --include-ignored`（需要回环和 Unix socket） | 路由隔离、拒绝混合声明、授权、真实回环 WebSocket 与本地子进程、CLI 双向传输、模拟凭证服务异常回复 |
| `nix flake check path:.` | 构建包含软件和固定入口的示例环境，检查默认不带 Codex 和 Skills |
| `tests/nixos_environment_smoke.sh` | 真实 nspawn、临时 HOME、只读挂载、进程通信、令牌失效、跨 Run 发布读取。jq 探针仅验证 JSON-RPC 通道 |
| 尚需外部联调 | 真实 MCP 初始化、Harness 会话恢复、浏览器防读回、跨站重定向拒绝、授权重放拒绝和撤销、真实 Vault / 1Password 提交 |

没有实机延迟、峰值内存或吞吐测量。按 Run 分配容器会引入冷启动成本。共享内核和同租户共享网络也不能提供独立虚拟机的隔离强度。
