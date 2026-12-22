# Agentcluster 项目约定

## 当前结构

- `src/main.rs` 启动控制面，提供项目、LLM Source、Agent Nix 草稿和用量管理；`api-config` 管理默认模型网关配置。
- `src/bin/model_gateway.rs` 启动独立模型网关，从 SQLite 读取 Source 和凭证，转发 OpenAI Chat Completions 与 Responses 请求并记录用量。
- `src/gateway_store.rs`、`src/source_store.rs`、`src/api_config.rs` 管理 SQLite 数据。
- `frontend/` 存放由 NGINX 提供的管理页面、样式和脚本；Rust 控制面只提供 API。
- `nix/mk-agent.nix` 构建 skill、软件和 manifest 包；`src/instance_runtime.rs` 在 NixOS 宿主上构建系统并启动容器。

## 目标与边界

目标是由网页与 SQLite 管理 Agent 生命周期，Nix 打包软件与 skill，运行时驱动创建实例。容器驱动已接入首次 Run。宿主通过 systemd 和 Unix Socket 按需启动 Codex App Server，执行单轮指令。NixOS 全链路、工具执行和完整资产授权仍待验收。不要将草稿保存描述为实际构建、资源授予或启动。

API 凭证统一存入 SQLite，不放进 Nix store、Git、skill 或日志。模型网关不转发客户端认证头；流开始后不重试。未收到供应商 usage 时将 token 保持未知。

## 验证

```sh
cargo fmt --check
cargo test --locked
nix flake check path:.
```
