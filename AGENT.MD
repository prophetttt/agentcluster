# Agentcluster 项目约定

本仓库提供语言无关的无状态执行环境节点（[ADR 0018](docs/adr/0018-stateless-s3-profiles-and-firecracker-driver.md)）。每个 Run 独占一份临时隔离实例（当前实现 `systemd-nspawn`，驱动抽象已解耦以支持扩展 Firecracker microVM）。

节点完全不存储用户私人内容、不维护持久化工作区，也不耦合任何特定语言的控制面。任务状态、产物版本清单、用户 S3 凭证与 Profile 授权由外部微服务管理，节点只通过 HTTP/JSON 与 WebSocket 契约接入。

## 分层架构（找得到 · 读得少 · 不牵连）

源码严格按 `implementation -> application -> concept` 单向依赖组织：

- `src/concept/`（概念层）：纯领域模型与业务不变量（`artifact.rs`、`profile.rs`、`environment.rs`、`lease.rs`、`ids.rs`、`network.rs`、`resources.rs`、`events.rs`、`failure.rs`）。只依赖标准库与纯数据算法库，不引入数据库、HTTP/OpenAPI、异步运行时或宿主命令。
- `src/application/`（应用层）：运行时用例、后台回收巡检与后端无关抽象端口（`leases/`、`tenants.rs`、`outbox.rs`、`lifecycle.rs`、`runtime.rs`）。只依赖 `concept`，`RuntimeDriver` / `GuestProcess` / `ObjectTransfer` 不暴露 `systemd`、宿主机路径或特定数据库驱动。
- `src/implementation/`（实现层）：独立适配器（`sqlite/`、`http/`、`nixos/`、`blueprint/`、`artifacts.rs`、`object_transfer.rs`、`broker.rs`、`stdio_client.rs`、`transport.rs`、`ownership.rs`），仅在 `src/implementation/mod.rs` 装配依赖。`utoipa` 仅置于 `src/implementation/http/openapi.rs`，更新契约时执行 `cargo run --locked -- openapi > docs/api/openapi.json`。`nix/mk-environment.nix` 构建纯软件环境与 stdio MCP。

## 安全与无状态边界

- `agent.nix` 仅声明纯软件环境、stdio MCP 与 DNS，严禁写入用户 S3 地址、凭据或个人配置，确保 `/nix/store` 全局安全复用。
- 只读输入产物通过运行请求按引用拉取并强制校验 `sha256`，仅挂载至 `/workspace/inputs`。
- 最终产物仅在 `complete` 时从 `$ARTIFACT_DIR` 经 `openat2` 防逃逸收集、单遍计算 `sha256` 并上传至用户 S3 目标；临时工作目录销毁即删，绝不上传。
- 用户显式允许的 Profile（Cookies、authToken 等）通过初始声明或 `PUT/DELETE /environments/{runId}/profiles/{name}` 动态挂载至临时内存区 `/run/profiles`，绝不写入 SQLite 或持久磁盘，撤销或销毁即清零。
- 租约令牌不得写入容器、日志或模型上下文；管理请求必须认证；维护前排空节点。

## 验证

```sh
cargo fmt --check
cargo clippy --all-targets --locked -- -D warnings
cargo test --locked
nix flake check path:.
```
