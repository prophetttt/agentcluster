# 0013 LLM 模式分层与安全边界

> 本文记录已移除的节点模型接入方案。当前边界见 [ADR 0017](0017-stateless-execution-environments.md)。

2026-12-24 确定。Agentcluster 在节点运行时支持三种 LLM 接入模式：`gateway`、`runtime`、`builtin`，定义在 `src/blueprint/mod.rs` 的 `LlmMode` 枚举与 `nix/agent-module.nix` 的 `llm.mode` 选项中。

## 设计思想

不同用户对模型来源、凭证归属和运维介入程度的要求不同。平台按自定义程度把接入方式拆成三层：

1. **`gateway`（平台托管，开箱即用）**：用户不想管理供应商、地址或密钥时使用。节点不保存上游供应商密钥，只通过本机 Ed25519 私钥为每次 Run 签发短期 JWT，投递到容器内 `/run/agentcluster/runs/<runId>.token`。容器内的 Codex 以 `model_provider="cluster"` 连接远端 LLM Gateway。平台统一完成鉴权、路由、审计和用量统计。
2. **`runtime`（用户自带 API + API Key）**：用户想接入自己的 OpenAI 兼容端点和密钥时使用。用户的 `apiUrl`、`apiKey`、`wireApi`（`responses` 或 `chat`）和可选 `defaultModel` 按租户保存在节点 SQLite 的 `llm_credentials` 表中，不进入 `agent.nix` 或 `/nix/store`。用户在创建个人蓝图或发起执行时通过 `credentialRef` 绑定已保存凭证；节点在实例化容器时把环境变量写入宿主机 `/run/agentcluster-links/<name>.env`（目录权限 `0700`）并只读挂载为容器内 `/opt/agentcluster.env`。容器内 Codex 以 `model_provider="runtime"` 直连用户指定的端点。
3. **`builtin`（角色包与引擎内置）**：用户想使用引擎自带的账号登录态或角色包内置链路时使用，例如在容器内用 Codex 登录自己的 ChatGPT/OpenAI 账号或 AGY 账号。节点跳过 `AGENTCLUSTER_GATEWAY_URL` 校验和 Run JWT 签发，启动 `codex app-server` 时不覆盖 `model_provider`，且 `POST /internal/v1/executions/{runId}/turn` 允许省略 `model`，沿用蓝图或引擎默认配置。

## 三种模式对照

| 维度 | `gateway` | `runtime` | `builtin` |
| --- | --- | --- | --- |
| 适用诉求 | 什么都不想管，交由平台托管 | 自行配置 OpenAI 兼容 API 与 Key | 使用引擎自带账号或蓝图内置模型链路 |
| 凭证存放位置 | 平台 LLM Gateway 数据库（节点无上游 Key） | 节点 SQLite `llm_credentials` 表（按租户隔离） | 容器 `/home/agent`（或引擎自身的登录态存储） |
| 注入方式与生命周期 | 短期 Run JWT 写入 `/run/agentcluster/runs/<runId>.token`（`0600`），回合结束后删除 | 长期 `apiKey` 通过 `/opt/agentcluster.env` 随容器生命周期挂载 | 节点不注入模型凭证 |
| 是否经过 LLM Gateway | 是 | 否（容器直连 `apiUrl`） | 否（容器按内置配置直连） |
| 平台用量与费用控制 | 可统计 token 并执行预算控制 | 平台无法观察真实用量与费用 | 平台无法观察真实用量与费用 |
| Codex `model_provider` 与 `model` | `cluster`，要求提供 `model` | `runtime`，支持回退凭证 `defaultModel` | 不覆盖 `model_provider`，允许省略 `model` |

## 渗透面与安全边界

`gateway` 把上游凭证和出站地址锁在平台网关侧。引入 `runtime` 与 `builtin` 后，容器获得了直连外部端点或持有用户长期凭证的能力，必须正视新增的攻击面。

### 1. SSRF 与内网横向探测（`runtime`）

请求由容器内的 Agent 进程发起，宿主机节点进程不会主动请求用户提交的 `apiUrl`。真正的风险在容器出口：即使用户的 Agent 没有启用 shell 工具，`runtime` 模式也会让 Codex HTTP 客户端主动向 `apiUrl` 发送 `POST` 请求并携带 `Authorization` 头。

如果宿主机防火墙没有拦截 `br-agent` 的出站流量，用户可以把 `apiUrl` 指向：

- 宿主机管理端口（例如 `agentcluster serve` 监听的 `:8080`，在 `--no-auth` 调试模式下可直接操控节点 API）；
- 云厂商元数据地址（`169.254.169.254`）；
- 同机其他私有服务或内网管理面。

仅靠应用层静态校验 URL 无法防御 DNS Rebinding（域名解析时指向公网 IP，实际连接时切换为内网或回环地址）。真正的主防线是宿主机 `nftables` / `iptables` 出口规则，按 [ADR 0007](0007-user-networks-and-scale-out.md) 封锁 `br-agent` 到宿主管理端口、链路本地元数据段和私有内网段的流量，只放行必要的网关地址与公网出口。

### 2. 容器内长期密钥暴露与 Prompt Injection（`runtime`）

`gateway` 只向容器投递短命 Run JWT，回合结束后删除文件。`runtime` 模式注入的是用户的长期 `apiKey`，随容器生命周期驻留在 `/opt/agentcluster.env` 中。

当前实现里，`src/codex-service.nix` 已通过 `shell_environment_policy.exclude=["AGENTCLUSTER_LLM_API_KEY","OPENAI_API_KEY"]` 把密钥从 Codex 工具子 shell 环境中剔除。但为了兼容容器内非 Codex 登录 shell，`/opt/agentcluster.env` 当前仍对 `agent` 用户（UID 1000）可读。因此容器内的恶意脚本、依赖包或 Prompt Injection 仍可能直接读取该文件并外泄密钥。

这一风险的爆炸半径限定在该租户自己的 API Key 内，不会波及平台网关密钥或其他租户凭证。此外，`runtime` 模式的 `api_key` 明文存储在节点本机 SQLite `llm_credentials` 表中，节点宿主机或 SQLite 备份泄露会暴露本节点上的用户密钥。

### 3. 账号级会话暴露与不可信蓝图（`builtin`）

`builtin` 模式允许用户在容器内登录自己的个人账号（如 GPT 账号、AGY 账号）。这些 OAuth 会话或令牌保存在持久化的 `/home/agent` 中。一旦容器运行了不可信代码、恶意 Skill 或遭遇 Prompt Injection，被窃取的不是单次可撤回的 API Key，而是账号级登录态。

同时，`builtin` 模式的请求目标地址由蓝图作者或内置引擎决定。只有经过审计且受用户信任的蓝图，才适合在 `builtin` 模式下接入敏感工作区与个人账号。

### 4. 已落地的防护边界

- **禁止写入角色包与 Nix store**：`nix/agent-module.nix` 不声明 `apiUrl`、`apiKey`、`credentialRef`；`src/blueprint/mod.rs` 对 `Llm` 启用 `deny_unknown_fields` 并在 `Package::preview()` 拒绝 `credentialRef`，防止第三方蓝图硬编码或劫持用户凭证。
- **租户隔离与响应脱敏**：`llm_credentials` 按 `tenant_id` 隔离，禁止跨租户覆盖或绑定；所有 HTTP 响应只返回脱敏的 `apiKeyHint`（例如 `****1234`），不返回明文 `apiKey`。`ResolvedLlmCredential` 不实现 `Serialize`，并在 `Debug` 输出中将 `api_key` 替换为 `[REDACTED]`。
- **注入防护与文件权限**：`validate_llm_api_url`、`validate_llm_api_key`、`wire_api` 枚举校验和 `.env` 值转义阻止了常见的命令与 TOML 配置注入；宿主机 `/run/agentcluster-links` 目录权限固定为 `0700`。
- **凭证轮换失效机制**：`prepare_execution` 把凭证指纹（SHA-256）混入实例 `config_hash`。修改 `apiUrl`、`apiKey` 或 `wireApi` 后，旧的空闲容器不会再被复用，新执行会自动创建带新环境变量的容器。

### 5. 审计与费用边界

`runtime` 与 `builtin` 绕过了平台 LLM Gateway。平台无法记录这两个模式的真实 token 用量、上游延迟或强制费用硬上限，相关账单与限流由用户自己的 API 供应商或个人账号承担。

## 后续加固方向

- 在 NixOS 部署模块中固化 `br-agent` 出口防火墙基线，默认阻断容器访问宿主管理面、`169.254.169.254/32` 和未授权私网段。
- 为 `validate_llm_api_url` 增加可配置的策略开关：生产环境默认拒绝回环、链路本地及私有 IP 字面量，并强制 `https`。
- 将模型密钥与普通环境变量拆分，改由仅 root 可读的凭据文件或 systemd `LoadCredential` 注入，减少容器内工具直接读取 `/opt/agentcluster.env` 的机会。
- 为 `llm_credentials.api_key` 增加落盘信封加密（KMS 或节点主密钥分离），或在控制面拆分完成后改为按执行下发、不落节点本地 SQLite。
