# Agentcluster 项目约定

本仓库只提供 [ADR 0017](docs/adr/0017-stateless-execution-environments.md) 定义的无状态执行环境。每个 Run 独占一份临时容器。模型、对话、会话恢复、Skills、HTTP MCP 和任务编排归外部 Harness。个人凭证由独立服务托管，节点只转发授权引用。

## 模块

- `src/blueprint/` 静态解析单文件 v2 声明，`nix/mk-environment.nix` 构建软件与 stdio MCP。
- `src/node_api.rs`、`src/node_api/environments.rs` 和 `src/stdio_client.rs` 实现管理接口和租约级 stdio。更新契约时执行 `cargo run --locked -- openapi > docs/api/openapi.json`。
- `src/scheduler.rs`、`src/resources.rs`、`src/network.rs` 管理代次、租约、实例和租户配额。节点状态由 `src/migrations.rs` 和 `migrations/` 维护。
- `src/instance_runtime.rs` 驱动 NixOS 容器，`src/artifact_publish.rs` 发布产物，`src/outbox.rs` 可靠投递终态事件。

## 安全边界

共享工作区必须只读。租约令牌不得写入容器、日志或模型上下文。环境包、Nix store、工作区和 Shell 不得接收用户原始凭据。管理请求必须认证。维护前排空节点。

## 验证

```sh
cargo fmt --check
cargo clippy --all-targets --locked -- -D warnings
cargo test --locked
nix flake check path:.
```
