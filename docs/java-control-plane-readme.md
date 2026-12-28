# agentcluster-control (Java Spring Boot Control Plane)

Agentcluster 多机集群的中心控制面与调度服务。负责用户与租户主数据、OIDC 身份接入、角色包与个人蓝图管理、用户自带 LLM 凭证加密托管、项目与任务编排、管理员额度管控，以及向多台 NixOS Runtime Node Agent 派发执行。

## 节点接入方式

新节点按 [ADR 0017](adr/0017-stateless-execution-environments.md) 和 [环境 OpenAPI](api/openapi.json) 开发。Java 只需生成一套节点客户端。

1. Java 从登录态和项目授权确定用户、租户、workspace 与 epoch，校验并选择已审核的 v2 环境版本。仅需聊天或 HTTP MCP 时可以跳过节点分配。
2. 为每个需要本地工具的 Run 调用 `POST /internal/v1/environments`。节点密钥仅由可信控制面持有。将一次返回的 stdioToken 通过私有通道交给 Harness 传输进程，禁止进入事件、Temporal 历史、日志或模型上下文。Harness 自管 Session、Skills 和 HTTP MCP。
3. 个人凭证由隔离服务托管。先签发绑定用户、租户、工作区代次、节点、Run、目标和动作的一次授权，再由 Java 调用 `POST /internal/v1/environments/{runId}/credential-actions`。仅传 grantId 与 action。未配置服务时关闭该能力，禁止降级到 Shell 注入。异常先按授权对账。
4. Harness 关闭进程后，Java 调用 `POST /internal/v1/environments/{runId}/complete` 发布，或 DELETE 同一环境取消。收到 run.ended.v1 后通过 `GET /internal/v1/environments/{runId}` 读取产物清单。后续 Run 只传清单中已授权的文件路径。
5. 主 Agent 和子 Agent 的 Session、上下文恢复与审批在 Harness / 控制面完成。容器或节点重启后新建 Run，旧 stdioToken 不可恢复。

Java Trigger Service 通过 Apache Camel 管理外部订阅。Scheduler 负责接收触发事件和 Run 完成回调。目标契约见 [ADR 0014](adr/0014-event-triggers-and-resident-listeners.md)。

Java 从业务会话上下文和 Harness 收集进度。Rust 查询只返回租约状态和产物。诊断需要脱敏快照时，将其交给 Harness。所有查询先校验租户、用户、工作区和 epoch。

## 整体架构与职责边界

```mermaid
flowchart LR
    Web[前端 / 客户端] -->|OIDC PKCE| Casdoor[Casdoor IdP\nGoogle / Apple / 微信 / 支付宝]
    Web -->|Bearer JWT / Session| Java[agentcluster-control\nSpring Boot]
    Sources[Webhook / Cron / Poll / Stream] --> Trigger[Java Trigger Service + Apache Camel]
    Trigger -->|trigger-events| Java
    Trigger --> TP[(PostgreSQL Trigger schema)]
    Java <-->|会话、请示与答复| Sessions[Agent Session / Message 模块]
    Sessions --> PG
    Java -->|Start / Signal| Temporal[Temporal]
    Node1 -->|run-events| Java
    Node2 -->|run-events| Java
    Java --> PG[(PostgreSQL\n控制面主库)]
    Casdoor --> CasdoorDB[(Casdoor 独立库)]
    Java -->|HTTP /internal/v1/**\nBearer NODE_TOKEN| Node1[Rust NixOS Node Agent #1]
    Java -->|HTTP /internal/v1/**\nBearer NODE_TOKEN| Node2[Rust NixOS Node Agent #2]
    Node1 --> SQLite1[(节点本机 SQLite)]
    Node2 --> SQLite2[(节点本机 SQLite)]
    Java -->|HTTP /internal/v1/**\nBearer GATEWAY_ADMIN_TOKEN| GW[LLM Stream Gateway]
    GW --> GWDB[(Gateway 独立库)]
    Java -->|任务与授权| Harness[External Harness]
    Harness -->|模型请求| GW
    Harness -->|租约 stdio| Node1
    Harness -->|租约 stdio| Node2
```

各组件独立管理下表中的数据。

| 组件 | 负责内容 | 拥有的存储 |
| --- | --- | --- |
| **Casdoor (OIDC IdP)** | Google、Apple、微信、支付宝登录，签发标准 OIDC ID Token，暴露 JWKS | Casdoor 独立库或独立 Schema |
| **agentcluster-control** | 身份、项目、环境版本、工作区绑定、调度、授权与审计 | PostgreSQL |
| **Rust Node Agent** | 单台 NixOS 宿主机的临时容器、共享 netns、cgroup、挂载、发布与终态事件 | 本机 SQLite |
| **Harness** | 模型调用、会话与检查点、Skills、HTTP MCP、stdio 客户端 | 独立的会话存储 |
| **LLM Gateway** | 上游授权、预算和用量统计 | Gateway 独立库 |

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
- `llmcredential`：外部凭证服务的授权引用和脱敏展示
- `node-client`：封装对 Rust NixOS Node Agent `/internal/v1/**` 的调用与 RFC 9457 错误映射
- `gateway-client`：封装对 LLM Stream Gateway 管理接口的调用（来源、预算、用量汇总、上游余额）
- `execution`：项目、任务、Run 状态机、节点选址与异步轮询/取消
- `admin`：平台管理员后台接口（节点排空、来源管理、租户额度与用量报表）

## Trigger Service 开发交接

外部监听在 Java 侧运行。独立部署 Trigger Service，使用 Spring Boot 与 Apache Camel，按需要引入对应的组件。Scheduler 与 Temporal Worker 可以同一进程部署。两者独立于 Trigger 的连接和轮询线程池。Rust 只在派发 Run 时创建临时容器。订阅启动、续租和恢复不调用节点，普通 agent.nix 也不再接受 listeners 字段。

### 接口与事务边界

| 发送方 → 接收方 | 接口 | 接收方职责 |
| --- | --- | --- |
| Java 控制面 → Trigger | PUT /internal/v1/triggers/{triggerId} | 校验配置、归属和版本，持久化期望状态后异步启动。更高 revision 配合 enabled=false 停用 |
| Java 控制面 → Trigger | GET /internal/v1/triggers/{triggerId} | 返回 pending、active、disabled 或 error，附最后收件时间和错误码 |
| 外部供应商 → Trigger | POST /hooks/v1/{triggerId} | 验证原始签名和时间窗，按来源协议在持久化后确认 |
| Trigger → Scheduler | POST /internal/v1/trigger-events | 校验绑定版本和权限，按 eventId 去重，事务写入 inbox 与待启动或通知的工作流指令 |
| Rust 节点 → Scheduler | POST /internal/v1/run-events | 认证节点并核对 nodeId 与业务 runId，保存终态通知。异步从注册节点读取环境状态和 artifacts，再向已有 Workflow 发送 agentRunEnded |

两个内部事件入口均在收件事务提交后首次返回 202，重复返回 200。节点 Run 回调只接受 200 或 202，不能返回 204。节点配置 AGENTCLUSTER_SCHEDULER_URL 为 Scheduler 基址，核验 X-Agentcluster-Node-Id 与节点认证身份。外部来源消息不得覆盖 nodeId、workspaceId 或工作流目标。Java 自行生成收件接口的 OpenAPI，Rust OpenAPI 只描述节点接收的请求。

### 建议模块与存储

| 模块 | 数据表与关键约束 | 主要工作 |
| --- | --- | --- |
| trigger-catalog | trigger_subscriptions，主键 (tenant_id, trigger_id)，保存 revision、enabled、source、credential_ref 和观察状态 | 维护白名单配置和租户配额。仅保存凭证引用 |
| trigger-connectors | trigger_partitions，按订阅版本和来源分区保存 owner、generation、lease_until、cursor、next_poll_at | HTTP 共享入口、到期轮询、有界长连接。过期 owner 不得写入 |
| trigger-ingest | source_inbox，唯一 (tenant_id, trigger_id, revision, source_event_id)。另有 debounce_windows 和 trigger_outbox | 同一事务保存输入、推进连续游标并排入投递或聚合窗口；来源确认在提交后执行 |
| scheduler-inbox | trigger_bindings、event_inbox、workflow_commands，事件按发送方身份和 event_id 去重，Run 按 (node_id, run_id) 核对 | 解析可信绑定，记录业务尝试与工作流映射，重试 Temporal 指令时复用稳定 ID |

每个租户分别限制订阅数、持久连接、轮询频率和事件速率。共享执行器、队列和连接池设全局硬上限。按协议、租户和凭证域隔离会话，禁止任意 Camel URI、脚本或租户提供的 JVM 插件。长连接中断由 Connector 恢复，跨服务投递由 outbox 重试，业务重试交给 Temporal。无法支持的来源明确返回配置错误。

### 联调顺序

1. 先按 ADR 0014 第 4 节用固定 Webhook 样例跑通 Trigger → Scheduler → Temporal → Run → run-events。重放同一消息只能创建一次业务工作流。
2. 增加 cron、poll 的游标和限流，再接入 stream。模拟副本失联与重复收件，验证旧代写入被拒绝且新代能继续消费。
3. 在零容器下建立订阅，确认 Rust 配额和实例计数不变。排空执行节点后持续接收事件，恢复容量后再派发。旧节点迁移按 ADR 0014 第 5.4 节执行，不建立节点 Listener 客户端。

## Agent Session 开发交接

[ADR 0016](adr/0016-persistent-agent-sessions.md) 定义 Main Agent 与 Subagent 的双向通信。以下为 Java 侧待开发契约。首版放入 Spring Boot 工程内，不增加消息中间件或节点服务。登录 Session 与 Agent Session 分开存储。

### 业务模块与表

| 模块 | PostgreSQL 表与约束 | 实现要点 |
| --- | --- | --- |
| agent-session | agent_sessions，session_id 主键，parent_session_id 自引用。保存 tenant、owner、project、workspace、role_revision、head_version、writer_generation、lease_until、next_seq、expires_at | Main 由 Coordinator Activity 按事件唤醒。子会话绑定直接父级。每次派发和读取重新验证所有者与工作区代次 |
| agent-message | agent_messages，message_id 主键，唯一 (to_session_id, seq) 和 (发送者作用域, idempotency_key)。保存 from、to、type、request_id、in_reply_to、body_ref、created_at | 追加与分配 seq 同事务。按请求摘要判断重复或冲突。先授权再读取，不信任模型提供的发件人 |
| decision | agent_requests，request_id 主键，唯一 (node_id, run_id, call_key)。保存父子会话、问题引用、权限范围、状态、deadline、answer_ref | P0 每段最多一问，call_key 固定为 segment_end。P1 用工具调用 ID。只允许 pending 条件更新成功一次，重复同一答复返回原结果 |
| context | session_checkpoints，主键 (session_id, version)。保存 through_seq、source_run_id、summary、decision_refs、completed_actions、next_action、artifact_refs、可空 engine_ref | 版本不可变。写入比对当前 writer_generation 与 head_version。摘要与可追溯证据分开存储，敏感内容加密并按保留期清理 |
| execution | 扩展 task_runs，关联 session_id、segment、input_version、through_seq、writer_generation、result_kind、result_ref | 唯一 (workflow_id, task_id, attempt, segment) 与 (node_id, run_id)。既有记录 segment 默认 1，未绑定 Session 的任务保留原行为 |

使用既有 event_inbox 和 workflow_commands 投递。禁止在持有行锁期间调用模型、节点或 Temporal。执行写锁使用有期限的所有权和递增代次，待处理新消息可继续写入。会话写入者退出前若有未消费消息，持久化下一次唤醒。新消息写入时也检查是否需要唤醒，防止最后一条消息丢失。

### 消息接口与方向

以下接口由 Java 接收。模块合并部署时直接调用同名业务方法。写请求要求 Idempotency-Key，首次持久化返回 202 和 messageId 或 requestId，重复同内容返回 200，键冲突返回 422。已失效的请求返回 409。外部无权查询或记录不存在统一返回 404。

| 调用 | 入口 | 处理 |
| --- | --- | --- |
| Main → 子会话 | POST /internal/v1/agent-sessions/{sessionId}/messages | type=question 或 instruction，传 text 与可选 resultRef。按当前 Coordinator 执行身份验证父子关系。问题生成 requestId。回复以 reply 关联原消息 |
| 子会话 → Main | POST /internal/v1/agent-sessions/{sessionId}/messages | 外部 Harness 提交 decision_request，服务端校验身份、父子关系和业务关联，节点不处理模型消息 |
| Main → 子会话答复 | POST /internal/v1/agent-requests/{requestId}/answer | 传 choice 和 reason。身份从可信 Activity 绑定解析，范围超限时创建用户待办，禁止模型自行批准 |
| 用户 → 审批待办 | POST /api/v1/approvals/{approvalId}/decision | 校验身份、具体操作摘要、权限版本及有效期。批准或驳回均入审计，按业务 ID 调用 Workflow Update，重试沿用同一审批 ID |

### 一次请示的事务顺序

1. 创建 ses_main 和 ses_scraper，绑定父子关系。将 run_a 与子会话的当前段关联。Harness 读取任务和授权，按需向节点申请新容器。
2. Harness 持久化问题和检查点，向 Java 发送带幂等键的业务消息。Java 记录问题和待唤醒的父会话。若不再需要工具，先关闭进程并完成或取消租约。run.ended.v1 仅用于环境对账，不能推断业务任务已完成。
3. Workflow 通过 Activity 读取 resultKind。decision_request 进入 waiting_decision，释放子会话执行权并安排 Main 的 Coordinator Activity。若主会话正等待此子任务，允许处理问题。带权限的 Main 回答后，Java 同事务写唯一决策、子收件消息和 decisionResolved 待投递记录。超时或取消与答复按状态竞争。Workflow 先收到答复时按 requestId 缓存，待关联段处理完成再消费。
4. 继续下一段时，Harness 读取最后成功的检查点、未消费消息、答复和授权范围。需要工具时申请全新 run_b 和 stdioToken。仅传递已授权的共享产物路径，禁止复用上一容器的临时路径。
5. 业务 Workflow 关闭后再收到追问时优先读取已保存报告。需要新分析才创建 followup 工作流，记录原 resultRef 和消息关联。子会话的 reply 唤醒 Main，回复原始用户会话。若原任务已经取消，追问不得重新执行其业务动作。

### 容器销毁后的恢复验收

先在 Harness 保存合成随机码，记录其会话版本并关闭 Run A。确认容器回收后，使用同一个 Harness 会话申请新 Run B。只在 Harness 中恢复上下文，验证 B 能回忆随机码，且无法访问 A 的私有目录。Rust 请求不携带会话标识、模型或版本。恢复失败时保留待处理状态，禁止静默创建空会话。

[ADR 0016 第 5.3 节](adr/0016-persistent-agent-sessions.md#53-nixos-实机验收) 保留旧实现的实机结果。外部 Harness 需要独立验收。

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
| 环境与个人配置 | `blueprint_revisions`、`user_agents` | 保存不可变的 v2 环境包和 Harness 配置引用，向节点仅发送环境声明 |
| 授权 | `credential_grants` | 保存绑定和过期状态，凭证值只在受信服务内使用 |
| 任务与执行 | `projects`、`tasks`、`task_runs` | 将业务会话、结果引用与节点 runId、instanceId、workspaceId、epoch 关联 |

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

节点只运行 `agentcluster serve` 或其别名 `control`。唯一契约见 [OpenAPI](api/openapi.json)。

### 通用协议

除公开的 `GET /healthz` 和使用租约令牌的 stdio 外，Java 请求使用节点级认证。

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
| 404 | `not_found` | 节点上缺少该工作区 / 工具 / 租约，可先同步后重试 |
| 409 | `stale_epoch` | 传入的 `workspaceEpoch` 落后于节点记录，禁止降级覆盖，需重新对账主库代次 |
| 409 | `conflict` | 租约冲突、进程仍活跃、资源仍被引用或租户不匹配 |
| 422 | `validation_failed` | 参数或 `agent.nix` 校验失败，透出 `detail` 给调用方 |
| 503 | `node_draining` | 节点正在排空维护，停止派发并检查工作区绑定 |
| 503 | `runtime_unavailable` | Nix 构建、容器启动或凭证操作失败，记录失败并按策略重试或报错 |

### 创建环境

先登记工作区并对齐 epoch。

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

再调用 `POST /internal/v1/environments`。示例中 package 对应 `agentcluster pack` 的 JSON 结果。

```json
{
  "tenantId": "ten_01JABC",
  "userId": "usr_01JXYZ",
  "workspaceId": "ws_01JXYZ",
  "workspaceEpoch": 1,
  "runId": "run_example",
  "revisionId": "env_tools_v1",
  "ttlSeconds": 600,
  "package": {
    "files": {
      "agent.nix": "{ pkgs, ... }: { schemaVersion = 2; metadata = { name = \"tools\"; version = \"1\"; }; software = [ pkgs.jq ]; }"
    }
  }
}
```

201 响应中的 stdioToken 仅返回一次。响应丢失时先查同一 runId，必要时取消，再使用新 runId。完成或取消后旧令牌失效。模型输出和节点产物分开对账，按业务尝试去重。详细时序见 [ADR 0017](adr/0017-stateless-execution-environments.md)。

### 停机维护与排空


1. 调用目标节点 `PUT /internal/v1/node/drain` 传 `{"draining": true}`，并在主库将该节点标记为维护中。
2. 轮询 `GET /internal/v1/node` 等待 `stats.activeExecutions == 0`。
3. 宿主机维护完成后，调用 `PUT /internal/v1/node/drain` 传 `{"draining": false}` 恢复接单。

---

## 对接三：LLM Stream Gateway

### 1. 数据面

Harness 直接向 Gateway 发起模型请求，使用由外部控制面和 Gateway 约定的授权机制。Rust 节点不参与验签、签发或上游密钥分发。stdioToken 只能用于指定 Run 的工具通信。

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
2. 节点令牌与授权引用只交给受信服务，严禁进入聊天、模型提示、Temporal 历史和审计正文。
3. Java 调用前验证用户对租户、工作区、环境版本和授权目标的访问权。
4. 隔离管理端口、元数据地址和私有服务，使用加密传输。工作区共享目录只读。
