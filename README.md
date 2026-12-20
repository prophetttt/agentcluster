# agentcluster

## 项目管理入口（早期实现）

设置 `AGENTCLUSTER_ADMIN_TOKEN` 后可运行 `cargo run -- control --host 127.0.0.1`，打开 `/projects` 创建与查看项目。`AGENTCLUSTER_DB` 可指定 SQLite 文件位置，默认写入当前目录的 `agentcluster.sqlite3`。管理员令牌只保存在当前浏览器标签页。旧的 `gateway`/`worker` 行为保持原样；给网关配置同一令牌时也会增加 `/projects` 入口。这一入口目前只管理项目记录，不创建 Agent 或容器。

Rust（Tokio + Axum + Reqwest）实现的 LLM 流式网关与 worker，使用 NixOS 原生 `nixos-container` 提供工作环境。

```text
客户端 → Rust 网关 → Agent 容器 → LLM 供应商
       ←          SSE 流逐块返回       ←
                      ↑
          Agent 包：skill + 软件 + 提示词
```

网关支持按请求轮询及 `X-Agent-ID` 指定 Agent；HTTP 响应体直接流式转发，保留供应商状态码和数据帧。没有上游配置时返回 mock 响应。`/healthz` 是进程存活检查，`/agents` 列出网关路由。请求体上限 4 MiB，连接超时 10 秒，上游读取空闲超时 120 秒；流开始后不重试。

## 实现状态

| 能力 | 当前状态 |
| --- | --- |
| Rust 流式代理、worker、只读状态面板 | 已实现 |
| Nix 软件/skill 打包与旧静态容器模块 | 已实现；静态模块需逐个填写 Agent |
| 网页创建/删除、配置库、导入/导出 | 仅设计，尚未实现 |
| HOST 默认的动态容器驱动与 TUN | 仅设计；当前静态模块仍使用独立网络 |
| 仅安装控制面的 Nix bootstrap / 初始化导入 | 尚未实现 |

## 动态管理目标

更新后的 [网页动态管理设计](docs/dynamic-agent-management.md) 采用 HOST 默认网络，支持计划中的 Agent 配置创建/删除、导入/导出；配置项覆盖 Rust LLM API / Built-in、HOST/TUN、文件系统、环境变量与跨系统后端。Nix 用于软件与 rootfs 打包，实例配置不固化在 NixOS service。当前代码仍是静态、只读管理原型；动态管理、TUN 和其他系统驱动尚未实现。可移植配置示例在 `examples/`，不是现有 API 已支持的输入。

## LLM 流分发设计

参考 [本地 Agent 网关架构](LOCAL_AGENT_GATEWAY_ARCHITECTURE.md) 制定的 [LLM 流分发方案](docs/llm-stream-distribution.md) 区分任务调度与模型路由，说明独立网关、容器访问、原生协议流、取消/重试、Agent 归属、SQLite 用量统计与分阶段验收。该方案为目标设计，新接口与统计能力尚未实现。

## 管理面板

项目根目录的 `index.html`、`dashboard.css`、`dashboard.js` 是原生静态前端，无 npm、前端构建步骤或前端运行时依赖。它们在编译时嵌入 Rust 二进制。

默认监听 `0.0.0.0:8080`。启动网关后，本机浏览器访问 **http://127.0.0.1:8080/**，远程访问 `http://服务器IP:8080/`，并确保防火墙放行该端口。需要仅本机访问时可使用 `--host 127.0.0.1`。面板每 10 秒刷新，也可手动刷新或暂停；展示网关状态、累计接收请求数、在线 Agent、profile 版本、skill 与声明的软件清单。所有动态字段以文本渲染。

只读接口 `GET /api/status` 聚合 Agent 状态；worker 的 `GET /status` 提供经过筛选的元数据。网关最多同时探测 8 个 worker，每个探测限时 2 秒，响应上限 256 KiB；探测不访问 LLM。在线表示 worker 元数据可达，上游“已配置”不表示供应商已通过连通验证。请求计数随进程重启归零。

“配置已加载”反映已经部署的 manifest，而不是 Nix 构建任务进度；当前未接入构建队列。软件清单来自 manifest 声明，不验证工具执行结果。旧版 worker 不支持 `/status` 时会显示不可达，需要更新 runtime。面板与 API 同源，直接双击 HTML 只能查看页面布局，实时数据需通过 Rust 服务访问。远程使用时沿用网关的认证与 TLS 反向代理。

## 当前原型：手动运行

以下命令显式启动 worker 并填写路由，仅用于当前原型演示，不代表已有网页动态管理。

需要启用 Nix 的 `nix-command flakes`。在项目目录执行 `nix develop path:.`，然后分别启动：

```sh
AGENT_ID=agent-1 cargo run -- worker --port 8081
AGENT_ID=agent-2 cargo run -- worker --port 8082
AGENTCLUSTER_AGENTS='{"agent-1":"http://127.0.0.1:8081/v1","agent-2":"http://127.0.0.1:8082/v1"}' cargo run -- gateway
```

```sh
curl -N http://127.0.0.1:8080/v1/chat/completions \
  -H 'Content-Type: application/json' -H 'X-Agent-ID: agent-1' \
  -d '{"model":"mock","messages":[{"role":"user","content":"你好"}],"stream":true}'
```

真实供应商配置：给 worker 设置 `LLM_BASE_URL`（例如 `https://api.openai.com/v1`）和 `LLM_API_KEY`，请求中填写供应商支持的 model。网关不转发客户端认证头；worker 使用自己的供应商密钥，不跟随上游重定向。HTTP 客户端直连目标，不读取环境代理，避免容器流量被意外代理。

## 打包与运行配置好的 Agent

[agents/douyin/agent.nix](agents/douyin/agent.nix) 用一个 Nix 定义组合提示词、skill 文件、软件依赖和版本；它由 `lib.mkAgent` 构建。skill 内容进入包内 manifest，软件通过 Nix 闭包携带。

```sh
nix build path:.#douyin-agent
./result/bin/douyin-agent --port 8081
```

这个入口自动加载 `share/agentcluster/manifest.json`，将提示词和 skill 注入发送给 LLM 的 system 消息，所声明的软件加入 PATH。skills 为可信配置，不能混入用户提交的指令。实际生效需要配置真实 LLM；mock 只演示流式链路。

当前抖音包包含 curl/jq 和采集 skill，**没有实现抖音 API 客户端或自动工具执行循环**。软件存在于容器不代表 LLM 已能调用它们；后续需实现工具适配器、执行权限和任务持久化。完整分发设计见 [docs/distribution.md](docs/distribution.md)。

## 部署边界与目标安装方式

**当前没有支持网页创建 Agent 的部署方式。** 现有 `nixosModules.default` 是旧版静态容器部署模块，仍要求非空的 Agent 列表；它不是只安装控制服务的 bootstrap 模块。若现在启用它，仍需手动填写 Agent；完整说明已移至 [旧版静态部署](docs/legacy-nixos-deployment.md)。

目标部署分工为：

1. Nix 一次性安装 Rust 控制面、模型代理和运行后端，可选配置开机启动与管理入口。
2. 网页创建、修改、启动、停止、删除 Agent，并导入/导出配置。
3. Agent 配置持久化在同一个配置库，运行时驱动负责实例生命周期；增删实例无需重新构建宿主 NixOS。

可选的 Nix 初始化清单将通过同一导入流程一次性写入配置库；之后由网页管理，不会每次启动重新覆盖、恢复已删除 Agent，或维护另一份固定容器列表。该初始化入口也尚未实现，不能在当前模块填写假定的 bootstrap/seed 选项。

Nix 软件包构建与 skill 打包已可使用；它们与网页实例管理是不同能力。当前需要尝试原型时，使用上文的手动运行示例，或明确选择旧静态模块。

## 验证

```sh
cargo fmt --check
cargo test --locked
nix flake check path:.
```

Cargo.lock 与 flake.lock 一起固定 Rust 和 Nix 依赖。支持 `aarch64-linux` 和 `x86_64-linux` 构建目标，异构平台需分别构建。Nix 构建不等于实际容器部署测试；目标宿主机还需检查 DNS、NAT、服务启动和真实供应商链路。当前不包含健康感知路由、任务队列、会话粘性或自动扩缩容。

当前机器如仅运行开发版网关而未部署 NixOS 模块，可临时放行：

```sh
sudo nixos-firewall-tool open tcp 8080
```

临时规则会在防火墙重载或系统重启后失效。持久放行需要在宿主机 NixOS 配置中加入 `networking.firewall.allowedTCPPorts = [ 8080 ];` 并部署配置，或明确选择部署旧版静态 Agentcluster 模块。
