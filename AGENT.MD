# Agentcluster 项目约定

## 目标与结构
以 NixOS 原生 nixos-container 为 Agent 工作环境；Rust 网关将 OpenAI 兼容请求分流至容器，由 Rust worker 连接 LLM 并逐块返回 SSE。

- `src/lib.rs`：Axum 路由、Reqwest 流式代理、轮询、profile/skill 注入。
- 根目录 `index.html`、`dashboard.css`、`dashboard.js`：无构建步骤的静态面板；在编译时嵌入 Rust，Nix source fileset 必须包含这些资源。
- `/api/status` 聚合只读探测；`/status` 仅暴露配置元数据，不返回密钥、提示词和 skill 正文，不调用 LLM。构建进度尚未接入。
- `src/main.rs`：启动参数、环境配置、优雅退出。
- `tests/integration.rs`：本机 HTTP 集成测试，包括受控上游验证首块提前到达。
- `flake.nix`：Rust 包、开发环境和检查；同时提交 Cargo.lock 和 flake.lock。
- `nix/module.nix`：容器网络、服务、profile 和密钥挂载。
- `nix/mk-agent.nix`：skill、软件、提示词组合成可分发包。
- `agents/douyin/agent.nix`：示例 Agent 配置；`docs/distribution.md` 描述发布部署方案。

## 更新后的目标架构

- 以 `docs/dynamic-agent-management.md` 为动态管理目标：轻量 Linux 容器默认 HOST，TUN 按实例隔离；不在共享 HOST 网络里改全局默认路由。
- 网页和 SQLite 管理 Agent 配置及生命周期，支持版本化导入导出；Nix 仅打包软件/skill/rootfs，不将每个实例固化为 NixOS module。
- 模型接入区分 Rust 代理 `gateway` 与原生客户端 `builtin`；后者定义待确认，无法观测的 usage 显示 unknown。
- OS/后端能力决定可用选项；VM 不支持真正的 HOST namespace，共享 Linux 内核的容器不能运行 Windows/macOS 内核。
- 当前 Rust 与 NixOS 模块仍是静态原型。文档与 `examples/` 的拟议接口不能描述为已实现，不自动迁移正在运行的服务。

## 实现边界
- 按请求轮询或 X-Agent-ID 分流；流开始后不重试，不整段缓存或改写供应商数据帧。
- 客户端断开后丢弃上游流；流中故障直接终止，不拼接 JSON 错误。
- worker 加载可信 profile，把 skill 加入 system 消息。工具执行循环、实际抖音采集器、队列及扩缩容尚未实现；不要将打包软件描述成已经支持工具调用。
- 密钥只从运行时文件或环境注入，不放入 Nix store、Git、skill 或日志。
- 网关默认监听 0.0.0.0，可用 --host 覆盖；NixOS 服务显式绑定所有 IPv4 网卡，模块默认放行网关端口，可用 services.agentcluster.openFirewall = false 关闭自动放行。容器共享宿主机内核。
- 工作目录 /var/lib/agentcluster 使用 DynamicUser/StateDirectory；保持每实例独立。
- 不自动执行 nixos-rebuild switch；软件回滚不回滚数据或外部副作用。

## 验证
```sh
nix develop path:.
cargo fmt --check
cargo test --locked
nix flake check path:.
```
还需评估示例 NixOS 配置，并在目标宿主机验证容器启动、DNS、NAT 和真实 LLM；Nix 构建不能替代这些运行验证。
