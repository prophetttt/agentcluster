# agentcluster-control (Java Spring Boot Control Plane)

Agentcluster 多机集群的中心控制面与调度服务。负责用户与租户主数据、OIDC 身份接入、角色包与个人蓝图管理、用户自带 LLM 凭证加密托管、项目与任务编排、管理员额度管控，以及向多台 NixOS Runtime Node Agent 派发执行。

> 本文档可直接复制到 Java 控制面仓库作为 `README.md` 使用。其中 Rust 节点接口与本仓库的 `docs/api/openapi.json` 严格对齐。

Scheduler 组接入外部事件、管理常驻监听和处理 Run 完成回调的目标契约见 [ADR 0014](adr/0014-event-triggers-and-resident-listeners.md)。

## 整体架构与职责边界

```mermaid
flowchart LR
    Web[前端 / 客户端] -->|OIDC PKCE| Casdoor[Casdoor IdP\nGoogle / Apple / 微信 / 支付宝]
    Web -->|Bearer JWT / Session| Java[agentcluster-control\nSpring Boot]
    Java --> PG[(PostgreSQL\n控制面主库)]
    Casdoor --> CasdoorDB[(Casdoor 独立库)]
    Java -->|HTTP /internal/v1/**\nBearer NODE_TOKEN| Node1[Rust NixOS Node Agent #1]
    Java -->|HTTP /internal/v1/**\nBearer NODE_TOKEN| Node2[Rust NixOS Node Agent #2]
    Node1 --> SQLite1[(节点本机 SQLite)]
    Node2 --> SQLite2[(节点本机 SQLite)]
    Java -->|HTTP /internal/v1/**\nBearer GATEWAY_ADMIN_TOKEN| GW[LLM Stream Gateway]
    GW --> GWDB[(Gateway 独立库)]
    Node1 -->|gateway 模式 Run JWT| GW
    GW -->|GET /internal/v1/jwks.json| Node1
```

四个组件严格分库、按 HTTP/OIDC 协议解耦：

| 组件 | 负责内容 | 拥有的存储 |
| --- | --- | --- |
| **Casdoor (OIDC IdP)** | Google、Apple、微信、支付宝登录，签发标准 OIDC ID Token，暴露 JWKS | Casdoor 独立库或独立 Schema |
| **agentcluster-control (本项目, Java)** | 用户/租户/权限、项目/任务、角色包仓库、个人 Agent 配置、加密后的用户 `runtime` API Key、节点注册与调度、管理员配额代理 | PostgreSQL（控制面主库） |
| **agentcluster (Rust Node Agent)** | 单台 NixOS 宿主机的容器池、共享 netns、端口预留、cgroup 限额、Workspace 目录挂载、Codex 回合执行 | 每台宿主机各自的本机 SQLite |
| **LLM Stream Gateway** | `gateway` 模式模型流式转发、校验节点签发的 Run JWT、上游供应商密钥托管、预算准入拦截、用量与费用统计 | Gateway 独立库 |

**硬约束**：Java 服务绝不直接访问任何 Rust 节点的 SQLite 文件，也不直接访问 LLM Gateway 的数据库。所有跨服务读写一律通过内部 HTTP API 完成。

## 推荐技术栈与工程模块

- **核心框架**：Java 21 + Spring Boot 3.x
- **安全认证**：Spring Security（`spring-boot-starter-oauth2-client` + `spring-boot-starter-oauth2-resource-server`）
- **数据库与迁移**：PostgreSQL 16 + Flyway
- **数据访问**：Spring Data JPA / jOOQ / MyBatis（任选其一）
- **HTTP 客户端**：`RestClient` 或 `WebClient`
- **契约生成**：OpenAPI Generator（导入 Rust 仓库导出的 `docs/api/openapi.json` 生成节点客户端 DTO，避免字段漂移）

建议按边界划分包或模块：

- `auth` / `account`：Casdoor OIDC 回调映射、`users` / `user_identities` / `tenants` / `tenant_members` / `user_roles` / `audit_log`
- `blueprint`：不可变角色包仓库（`blueprint_revisions`）与用户个人配置（`user_agents`）
- `workspace`：工作区归属、节点绑定与单调递增 `epoch` 管理
- `llmcredential`：`runtime` 模式用户自带 API Key 加密托管与脱敏展示
- `node-client`：封装对 Rust NixOS Node Agent `/internal/v1/**` 的调用与 RFC 9457 错误映射
- `gateway-client`：封装对 LLM Stream Gateway 管理接口的调用（来源、预算、用量汇总、上游余额）
- `execution`：项目、任务、Run 状态机、节点选址与异步轮询/取消
- `admin`：平台管理员后台接口（节点排空、来源管理、租户额度与用量报表）

## PostgreSQL 数据模型与 ID 规范

### 1. 标识规范（必须满足 Rust 节点校验）

Rust 节点对传入的字符串 ID 有严格正则校验（见 `src/ids.rs`）：

- **通用业务 ID**（`userId`、`tenantId`、`workspaceId`、`revisionId`、`blueprintId`、`credentialId`、`sourceId`、`taskId`、`agentId`）：仅允许 `[A-Za-z0-9._-]+`，长度 1 到 128，且不能是 `.` 或 `..`。推荐使用带前缀的 ULID，如 `usr_01J...`、`ten_01J...`、`ws_01J...`、`cred_01J...`。
- **执行 ID**（`runId`）：更严格，仅允许 `[A-Za-z0-9_-]+`（**不能包含 `.`**），长度 1 到 64，例如 `run_01J...`。

### 2. 核心表规划

| 领域 | 建议表名 | 关键说明 |
| --- | --- | --- |
| 身份与租户 | `users`、`user_identities`、`tenants`、`tenant_members`、`user_roles`、`service_principals`、`audit_log` | 遵循 ADR 0010：`user_identities` 用 `UNIQUE(issuer, subject)` 识别外部身份，**绝不按邮箱认人**；`tenants` 用部分唯一索引 `CREATE UNIQUE INDEX ... ON tenants(personal_owner_user_id) WHERE kind = 'personal'` 保证每人仅一个个人租户；主键用 `VARCHAR` 存稳定 ID；时间列用 `TIMESTAMPTZ` |
| 节点与工作区 | `runtime_nodes`、`workspaces` | `runtime_nodes` 存 `node_id`、`base_url`、加密后的 `node_token`、`draining` 状态与心跳；`workspaces` 存 `workspace_id`、`tenant_id`、`pinned_node_id`、单调递增 `epoch` |
| 蓝图与个人配置 | `blueprint_revisions`、`user_agents` | `blueprint_revisions` 存不可变 `agent.nix` 文件包（JSONB）、`build`、`default_settings`；`user_agents` 存用户自定义 `settings`（JSONB）、默认 `workspace_id`、`pool_key`、`ttl_seconds` |
| 用户 LLM 凭证 | `user_llm_credentials` | 仅存 `runtime` 模式凭证：`credential_id`、`tenant_id`、`name`、`api_url`、`api_key_ciphertext`（AES-256-GCM 或 KMS 加密）、`api_key_hint`、`wire_api`（`responses`/`chat`）、`default_model` |
| 任务与执行 | `projects`、`tasks`、`task_runs` | `task_runs` 关联 `run_id`、`node_id`、`instance_id`、`workspace_id`、`workspace_epoch`、`status`、`turn_goal`、`turn_model`、`output`、`error` |

---

## 对接一：Casdoor（OIDC 用户认证）

不引入 Casdoor 私有 Java SDK，只通过 Spring Security 标准 OIDC 对接，保留将来无缝切换 Logto / Keycloak 的能力。

### 1. Casdoor 侧配置

1. 在 Casdoor 创建独立 Application，开启 Authorization Code + PKCE。
2. 在 Providers 中配置 Google、Apple、微信（开放平台 Web / Native）、支付宝（开放平台 RSA2）并绑定到该 Application。
3. 记录 Issuer URL（例如 `https://auth.example.com`）、`client-id`、`client-secret`。

### 2. Spring Security 配置示例

```yaml
spring:
  security:
    oauth2:
      client:
        registration:
          casdoor:
            client-id: ${OIDC_CLIENT_ID}
            client-secret: ${OIDC_CLIENT_SECRET}
            scope: openid, profile, email
            authorization-grant-type: authorization_code
            redirect-uri: "{baseUrl}/login/oauth2/code/{registrationId}"
        provider:
          casdoor:
            issuer-uri: ${OIDC_ISSUER_URI}
      resourceserver:
        jwt:
          issuer-uri: ${APP_JWT_ISSUER_URI} # 验签内部访问令牌或 Casdoor JWT
```

### 3. 登录回调映射逻辑

1. Spring Security 校验 ID Token 签名（自动拉取 Casdoor Discovery 与 JWKS）、`iss`、`aud`、`exp`。
2. 从 `OidcUser` 读取 `iss` 和 `sub`（`email` 仅作可选展示字段；微信和支付宝默认不给邮箱，Apple 可能返回隐藏代理邮箱）。
3. 在一个数据库事务中按 `(iss, sub)` 查询 `user_identities`：
   - 已存在：查出 `user_id`，校验 `users.status == 'active'`，更新 `last_seen_at`。
   - 不存在：生成 `usr_<ULID>` 和个人租户 `ten_<ULID>`，写入 `users`、`user_identities`、`tenants`、`tenant_members(role='owner')`。
4. 签发平台内部会话或短期访问 JWT 给前端。注销账号等高危操作使用 OIDC `prompt=login` 或 `max_age` 强制重新认证并校验 `auth_time`。

### 4. 平台资质提醒

- **微信开放平台**：网页扫码登录及多端打通 `unionid` 需企业主体并年审认证。
- **支付宝开放平台**：正式登录能力通常需要企业主体与应用公私钥配置。
- **Apple Developer**：需 99 美元/年账号；若后续上架 iOS / macOS App Store 且接入微信或 Google 登录，审核要求同时提供 Sign in with Apple。

---

## 对接二：Rust NixOS Runtime Node Agent

每台 NixOS 宿主机运行一个 `agentcluster serve` 实例。完整契约以 Rust 仓库 `docs/api/openapi.json` 为准。

### 1. 通用协议约定

- **鉴权**：除 `GET /healthz` 与 `GET /internal/v1/jwks.json` 外，所有请求必须携带：
  ```http
  Authorization: Bearer <AGENTCLUSTER_NODE_TOKEN>
  Content-Type: application/json
  ```
- **JSON 严格校验**：所有请求字段为 `camelCase`，且 Rust 端启用了 `#[serde(deny_unknown_fields)]`。多传任何未定义字段都会直接失败。
- **错误响应格式**：统一返回 RFC 9457 `application/problem+json`：
  ```json
  {
    "type": "https://agentcluster.dev/problems/stale_epoch",
    "title": "工作区代次冲突",
    "status": 409,
    "code": "stale_epoch",
    "detail": "工作区 epoch 已过期或不匹配",
    "requestId": "req_01J..."
  }
  ```
- **按 `code` 处理错误**：

| HTTP | `code` | 含义与 Java 端处理策略 |
| --- | --- | --- |
| 401 | `unauthenticated` | 节点 Bearer Token 错误或缺失，告警并核对 `runtime_nodes` 凭据 |
| 404 | `not_found` | 节点上缺少该工作区 / 角色包 / 执行记录，可先同步后重试 |
| 409 | `stale_epoch` | 传入的 `workspaceEpoch` 落后于节点记录，禁止降级覆盖，需重新对账主库代次 |
| 409 | `conflict` | 端口冲突、实例忙（单实例单并发）、资源仍被引用或租户不匹配 |
| 422 | `validation_failed` | 参数、`agent.nix` 或 `settings` 校验失败，透出 `detail` 给调用方 |
| 503 | `node_draining` | 节点正在排空维护，立即改派到其他健康节点 |
| 503 | `runtime_unavailable` | Nix 构建、容器启动或凭证投递失败，记录失败并按策略重试或报错 |

### 2. 节点内部 API 全量清单

| 分类 | 方法与路径 | Java 端用途 |
| --- | --- | --- |
| 节点与密钥 | `GET /healthz` | 探活 |
| 节点与密钥 | `GET /internal/v1/jwks.json` | 暴露节点 Ed25519 公钥（主要供 LLM Gateway 验签 Run JWT） |
| 节点与密钥 | `GET /internal/v1/node` | 读取 `nodeId`、`draining` 与活跃执行/实例统计 |
| 节点与密钥 | `PUT /internal/v1/node/drain` | 维护前设置 `{"draining": true}`，等 `stats.activeExecutions == 0` |
| 工作区 | `GET /internal/v1/workspaces?tenantId=...` | 对账本机工作区列表 |
| 工作区 | `PUT/GET/DELETE /internal/v1/workspaces/{workspaceId}` | 登记/推进 `epoch`、查询或删除（删除会清空节点本地目录） |
| 网络与配额 | `PUT/GET/DELETE /internal/v1/tenants/{tenantId}/network` | 指定、查询或释放租户 `/32` IPv4（不指定时节点从 `AGENTCLUSTER_IP_POOL` 分配） |
| 网络与配额 | `GET/PUT /internal/v1/tenants/{tenantId}/resources` | 查询或设置租户在本机的 `maxInstances`、`maxCpuPercent`、`maxMemoryBytes` |
| 网络与配额 | `PUT /internal/v1/tenants/{tenantId}/instances/{instanceId}/resources` | 在线调整运行中容器的 `cpuPercent`、`memoryBytes`、`tasksMax` |
| 角色包 | `POST /internal/v1/revisions/preview` | 静态解析并校验 `Package`，返回 `build` 与默认 `settings` |
| 角色包 | `GET/PUT/DELETE /internal/v1/revisions`、`/{revisionId}` | 缓存不可变角色包到目标节点 |
| 凭证缓存 | `GET/PUT/DELETE /internal/v1/llm-credentials`、`/{credentialId}` | 仅 `runtime` 模式使用：同步租户的 `apiUrl` + `apiKey` 到目标节点（响应仅含 `apiKeyHint`） |
| 个人蓝图 | `GET/PUT/DELETE /internal/v1/personal-blueprints`、`/{blueprintId}` | 仅单机调试台使用，**Java 控制面无需调用**（配置主库在 Java PostgreSQL） |
| 容器与执行 | `POST /internal/v1/instances/retire` | 主动销毁租户/池下空闲容器并释放端口 |
| 容器与执行 | `GET/POST /internal/v1/executions` | 查询执行列表 / 申请执行租约（创建或复用容器） |
| 容器与执行 | `GET/DELETE /internal/v1/executions/{runId}` | 轮询执行与回合状态 / 取消执行并停止 Codex |
| 容器与执行 | `POST /internal/v1/executions/{runId}/turn` | 触发容器内 `codex-agent@<runId>.service` 执行单回合指令（异步返回 `202`） |

### 3. 端到端编排流程（Java -> Rust 节点）

#### Step 1：导入角色包时校验并缓存

选一台健康节点调用 `POST /internal/v1/revisions/preview`：

```json
{
  "files": {
    "agent.nix": "{ pkgs, ... }: { schemaVersion = 1; metadata = { name = \"codex\"; version = \"1.0.0\"; }; engine = { type = \"codex\"; package = pkgs.codex; executable = \"codex\"; }; }"
  }
}
```

校验通过后把原始 `package` 与返回的 `build`、`settings` 存入 PostgreSQL 的 `blueprint_revisions`。派发到目标节点前调用 `PUT /internal/v1/revisions/{revisionId}`（请求体 `{"package": ...}`），或在 `POST /internal/v1/executions` 中直接附带 `package` 字段自动缓存。

#### Step 2：登记工作区并对齐 `epoch`

```http
PUT /internal/v1/workspaces/ws_01JXYZ
```
```json
{
  "tenantId": "ten_01JABC",
  "epoch": 1,
  "diskQuotaBytes": 1073741824
}
```

#### Step 3：按三种 LLM 模式准备 `settings.llm`

| 模式 | Java 侧前置动作 | 传给节点的 `settings.llm` | 节点行为 |
| --- | --- | --- | --- |
| `gateway` | 无（上游密钥在 LLM Gateway） | `{"mode":"gateway","sourceRef":"openai-main","model":"gpt-5.2"}` | 节点签发短期 Ed25519 Run JWT 投递到容器，HTTP 响应不返回 JWT |
| `runtime` | 从 PostgreSQL 解密用户 `api_key`，先调目标节点 `PUT /internal/v1/llm-credentials/{credentialId}` | `{"mode":"runtime","credentialRef":"cred_01J...","model":"gpt-5.2"}` | 节点不签发 Run JWT；实例化容器时通过 `/opt/agentcluster.env` 注入 `AGENTCLUSTER_LLM_*` 与 `OPENAI_*`；凭证变更后自动淘汰旧容器重建 |
| `builtin` | 无 | `{"mode":"builtin","model":null}` | 节点不要求网关地址、不签发 Run JWT、不覆盖 Codex `model_provider`；回合允许省略 `model` |

`runtime` 模式同步凭证示例：

```http
PUT /internal/v1/llm-credentials/cred_01JCRED
```
```json
{
  "tenantId": "ten_01JABC",
  "name": "My OpenAI Direct",
  "apiUrl": "https://api.openai.com/v1",
  "apiKey": "sk-...",
  "wireApi": "responses",
  "defaultModel": "gpt-5.2"
}
```

更新已有凭证的其他字段时可省略 `apiKey`（节点会保留旧密钥）；新建凭证必须提供 `apiKey`。

#### Step 4：申请执行租约（创建或复用容器）

```http
POST /internal/v1/executions
```
```json
{
  "runId": "run_01JRUN01",
  "tenantId": "ten_01JABC",
  "workspaceId": "ws_01JXYZ",
  "workspaceEpoch": 1,
  "revisionId": "rev_codex_v1",
  "settings": { "...完整 Settings JSON..." },
  "poolKey": "agent_dev",
  "ttlSeconds": 600,
  "userId": "usr_01JUSR",
  "taskId": "tsk_01JTSK",
  "agentId": "agt_01JAGT",
  "blueprintKey": "bp_01JBP",
  "sourceId": "openai-main"
}
```

成功返回 `201 Created`（`ExecutionLeaseView`）：

```json
{
  "runId": "run_01JRUN01",
  "instanceId": "inst_01J...",
  "containerName": "ac-1a2b3c4d",
  "tenantId": "ten_01JABC",
  "workspaceId": "ws_01JXYZ",
  "workspaceEpoch": 1,
  "revisionId": "rev_codex_v1",
  "assignedCidr": "10.247.0.17/32",
  "state": "leased",
  "expiresAt": 1766598000
}
```

省略 `settings` 时节点使用该 `revisionId` 的默认配置。`runtime` 模式下因 `agent.nix` 禁止绑定 `credentialRef`，必须传入带 `credentialRef` 的自定义 `settings`。

#### Step 5：提交回合指令并轮询结果

1. 触发单回合执行（仅支持 `engine.type == "codex"`）：
   ```http
   POST /internal/v1/executions/run_01JRUN01/turn
   ```
   ```json
   {
     "goal": "分析当前仓库的构建脚本并输出摘要",
     "model": "gpt-5.2"
   }
   ```
   - 立即返回 `202 Accepted`。
   - `model` 可选：省略时按 `turn.model -> settings.llm.model -> credential.defaultModel`（仅 `runtime`）回退；`builtin` 模式允许三者皆为空。
2. 轮询 `GET /internal/v1/executions/run_01JRUN01`，关注 `state`（`reserved` / `leased` / `executing` / `stopping` / `ended`）、`turnStatus`（`running` / `succeeded` / `failed` / `cancelled` / `expired` / `interrupted`）、`outcome`、`output`、`error`、`tokenDelivered`、`tokenRemoved`。
3. 取消执行调用 `DELETE /internal/v1/executions/{runId}`（运行中返回 `202`，未开始返回 `204`）。

#### Step 6：停机维护与排空

1. 调用目标节点 `PUT /internal/v1/node/drain` 传 `{"draining": true}`，并在主库将该节点标记为维护中。
2. 轮询 `GET /internal/v1/node` 等待 `stats.activeExecutions == 0`。
3. 宿主机维护完成后，调用 `PUT /internal/v1/node/drain` 传 `{"draining": false}` 恢复接单。

---

## 对接三：LLM Stream Gateway

### 1. 数据面：Run JWT 验签

每个 Rust 节点在 `GET /internal/v1/jwks.json` 暴露 Ed25519 公钥（`kty=OKP`、`crv=Ed25519`、`alg=EdDSA`、`kid=<node_id>`）。Gateway 需配置各节点的 JWKS 地址以离线验签容器请求中的 Run JWT。

JWT Claims 包含：`iss="agentcluster-node:<node_id>"`、`aud="llm-gateway"`、`sub=<run_id>`、`jti`、`iat`、`exp`、`node_id`、`tenant_id`、`workspace_id`、`workspace_epoch`、`instance_id`、`run_id`，以及可选的 `user_id`、`task_id`、`agent_id`、`blueprint_key`、`source_id`。

### 2. 管理面：Java 管理员获取额度与用量

管理员查看和管理 Gateway 信息时，**Java 同样不直连 Gateway 数据库**，而是通过 Gateway 的内部管理 API 代理访问：

1. **浏览器管理员 -> Java 控制面**：校验 Casdoor 登录态与 `user_roles` 中的平台 `admin` 角色，并在 `audit_log` 留痕。
2. **Java 控制面 -> LLM Gateway**：使用独立服务间凭证（`Authorization: Bearer $GATEWAY_ADMIN_TOKEN` 或内网 mTLS，可附带 `X-Actor-User-Id` 用于追踪）。`GATEWAY_ADMIN_TOKEN` 和上游供应商 Key 绝不暴露给前端。

需区分两种“额度”：

1. **平台分配给租户的额度（预算上限与已消耗）**：Java 管理业务侧套餐/充值/配额，把租户预算上限同步给 Gateway（由 Gateway 在流准入阶段拦截超额请求），并从 Gateway 查询实时消耗。当存在流中断未返回 usage 的请求时，响应必须携带 `completeness` 与 `unknownUsageCount`，不能把不完整估算伪装成精确余额。
2. **上游供应商账号余额（如 DeepSeek、OpenRouter 等）**：由于上游密钥只存在 Gateway 中，只能由 Gateway 代查并短期缓存，再聚合给 Java 管理员；不支持查余额的供应商（如 OpenAI 官方 API）以 Gateway 的 `llm_attempts` 累计统计为准。

### 3. 建议 Gateway 暴露的内部管理接口

| 方法与路径 | 用途 |
| --- | --- |
| `GET /internal/v1/sources`、`PUT/DELETE /internal/v1/sources/{sourceId}` | 管理上游模型来源与路由（仅返回脱敏 key 提示，不回传明文 Key） |
| `GET /internal/v1/usage/summary` | 按 `tenantId`、`userId`、`agentId`、`taskId`、`sourceId`、时间范围汇总请求数、token 分类、费用（`microUsd`）与完整性 |
| `GET/PUT /internal/v1/tenants/{tenantId}/budget` | 查询或设置租户在 Gateway 侧的费用/token 额度上限、已用额度和剩余额度 |
| `GET /internal/v1/providers/balances` | （可选）返回支持余额查询的上游渠道余额快照与刷新时间 |
| `GET /internal/v1/health` | 查询 Gateway 运行状态、在途并发槽位与写入队列深度 |

`GET /internal/v1/tenants/{tenantId}/budget` 响应示例：

```json
{
  "tenantId": "ten_01JABC",
  "limitMicroUsd": 50000000,
  "usedMicroUsd": 12450000,
  "remainingMicroUsd": 37550000,
  "completeness": "partial",
  "unknownUsageCount": 2,
  "updatedAt": "2026-12-25T00:30:00Z"
}
```

`GET /internal/v1/usage/summary?tenantId=ten_01JABC` 响应示例：

```json
{
  "requests": 142,
  "inputUncachedTokens": 320500,
  "cacheReadTokens": 812000,
  "outputTokens": 94300,
  "reasoningTokens": 18200,
  "costMicroUsd": 12450000,
  "completeness": "partial",
  "unknownUsageCount": 2
}
```

---

## 安全红线与生产检查清单

1. **分库隔离**：Java 不直连 Rust 节点 SQLite，也不直连 LLM Gateway 数据库。
2. **密钥保护**：PostgreSQL 中的 `user_llm_credentials.api_key_ciphertext` 与 `runtime_nodes.node_token` 必须应用层加密（AES-256-GCM 或 KMS）；日志与 HTTP 响应只允许出现脱敏提示（如 `apiKeyHint`）。
3. **租户归属校验**：Java 在调用节点或网关前，必须校验当前登录用户对 `tenantId`、`workspaceId`、`credentialRef`、`sourceId` 的授权。
4. **`runtime` 模式的 SSRF 边界**：宿主机 `br-agent` 出口防火墙必须拦截宿主管理端口、`169.254.169.254` 及私有内网段；Java 在保存 `apiUrl` 时也应按环境策略限制非 HTTPS 或内网 IP 字面量。详见 ADR 0013。
5. **内网加密传输**：Java 到 Rust 节点与 LLM Gateway 的链路必须使用 TLS 或内网加密隧道（如 WireGuard），生产环境节点禁止开启 `--no-auth`。
6. **后续演进（消除节点侧明文 Key 落盘）**：当前 `runtime` 模式通过 `PUT /internal/v1/llm-credentials/{id}` 将密钥同步到节点 SQLite 缓存。后续可在 Rust 节点的 `POST /internal/v1/executions` 新增不落盘的临时 `runtimeLlm` 参数，由 Java 每次派单直接透传，避免用户 API Key 落在多个工作节点的本地库中。
