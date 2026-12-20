# agentcluster

Rust 控制面与独立 LLM 流式网关。配置和用量保存在 SQLite；Agent Nix 定义目前可导入为草稿，尚未执行构建或启动容器。

## 运行

设置 `AGENTCLUSTER_DB` 可指定 SQLite 文件，默认 `./agentcluster.sqlite3`。控制面需要管理员令牌：

```sh
AGENTCLUSTER_ADMIN_TOKEN=your-token cargo run -- control --host 127.0.0.1 --port 8080
```

访问 `/projects`、`/sources` 和 `/agent-import`。前端资源嵌入 Rust 二进制。导入页可保存 Nix 内容、stream loop engine 引用、LLM Source、bridge/host 网络模式、文件系统访问模式和数据库资产引用。保存草稿不会构建 Nix、启动 Agent 或授予资源访问。

模型网关从同一个 SQLite 文件读取默认 `model-gateway` 配置；其客户端令牌用于认证。`set` 新增或更新配置，`get` 和 `list` 不展示密钥正文：

```sh
cargo run -- api-config set model-gateway https://api.openai.com/v1 /path/to/provider-key.txt /path/to/client-token.txt
cargo run -- api-config get model-gateway
cargo run -- api-config list
cargo run --bin model_gateway
```

也可在 `/sources` 添加、修改、停用或删除 LLM Source。对 `/providers/openai/v1/chat/completions` 的已认证请求可带 `X-LLM-Source-ID` 选择 Source，并带 `X-Agent-ID`、`X-Task-ID`、`X-Run-ID`、`X-Instance-ID`、`X-Client-Request-ID` 记录归属。网关逐块转发响应，旁路记录供应商报告的 token usage；没有报告的用量保持未知。当前仅支持 OpenAI Chat Completions 协议，不计算费用。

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
