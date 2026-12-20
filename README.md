# agentcluster

Rust 控制面与独立 LLM 流式网关。配置和用量保存在 SQLite；Agent Nix 定义目前可导入为草稿，尚未执行构建或启动容器。

## 运行

设置 `AGENTCLUSTER_DB` 可指定 SQLite 文件，默认 `./agentcluster.sqlite3`。控制面需要管理员令牌：

```sh
AGENTCLUSTER_ADMIN_TOKEN=your-token cargo run -- control --host 127.0.0.1 --port 8080
```

访问 `/projects`、`/sources` 和 `/agent-import`。前端资源嵌入 Rust 二进制。导入页可保存 Nix 内容、stream loop engine 引用、LLM Source、bridge/host 网络模式、文件系统访问模式和数据库资产引用。保存草稿不会构建 Nix、启动 Agent 或授予资源访问。

控制面和模型网关共用同一 SQLite 文件。在 `/sources` 创建 Source 后运行 `cargo run --bin model_gateway`。需要默认上游时可运行 `cargo run -- api-config set model-gateway https://api.openai.com/v1 /path/to/provider-key.txt`。

## 实例凭证

升级时先停止旧网关。迁移 0005 会清空旧共享令牌，已运行的旧进程仍可能缓存它。每个实例需要重新签发凭证。

在 /agent-import 保存绑定了 Source 的定义。默认按用户分配，每个定义最多 20 个调度实例，每实例并发 3 个任务，空闲 600 秒回收。也可按任务分配或显式共享。回收每 15 秒检查一次，分配前也检查。关闭回收将长期占用名额。

可信调度方从已认证用户会话取得 userId，以管理员 Bearer 令牌向控制面 POST `/api/v1/runs`。不要把管理员凭证交给终端用户。请求示例可保存为 scope.json。

```json
{"blueprintId":1,"userId":"alice","taskId":"task-1","ttlSeconds":900}
```

有效期为 1 至 3600 秒。响应包含 agentId、instanceId、runId、凭证 id、expiresAt 和一次性返回的 token。重复活动任务、容量不足或未绑定可用 Source 返回 409。使用 DELETE `/api/v1/agent-credentials/{id}` 结束授权并释放并发名额，已开始的流可继续。重试会获得新的 Run。用量接口支持 userId 筛选。直接 POST `/api/v1/agent-credentials` 仅用于独立的非调度 Agent，保留 bp- 命名空间。

本地可信进程可用 `python3 scripts/run-agent.py scope.json /path/to/runtime` 启动。脚本读取 AGENTCLUSTER_ADMIN_TOKEN，连接本机 8080，向子进程传入 PATH、AGENT_INSTANCE_ID、AGENT_RUN_ID 和 GATEWAY_TOKEN_FILE。退出时吊销，异常中断由凭证过期兜底。每次调用启动独立进程，复用的是数据库实例标识。调度接口不启动容器、不提供文件系统隔离，也不会终止外部进程。

运行时读取文件内容，以 `Authorization: Bearer <token>` 请求 `http://127.0.0.1:8787/providers/openai/v1/chat/completions`。网关自动填充 Agent、实例、Source、Task 和 Run。对应的 X-* 请求头可省略，冲突返回 403，凭证无效或过期返回 401。X-Client-Request-ID 仍由调用方提供。

`/sources` 的用量概览调用 `GET /api/v1/usage/summary`。请求与尝试记录写入 SQLite，供以后按 Agent、Task 和 Run 统计。

## Nix 包

`lib.mkAgent` 将 skill、软件、提示词和版本打成可检查的 Nix 包；`douyin-agent` 是示例。该包目前只提供 manifest 与软件闭包，不包含可运行的 Agent runtime。导入草稿与容器驱动之间的连接、工具执行循环、动态实例管理仍待实现。本项目目前不导出旧静态 NixOS 容器模块。

## 验证

```sh
cargo fmt --check
cargo test --locked
nix flake check path:.
```

Nix 检查需安装 Nix；真实供应商请求和目标宿主机的网络、容器运行还需单独验收。
