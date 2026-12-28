# agentcluster-control (Java Spring Boot Control Plane)

Agentcluster 多机集群的中心控制面与调度服务。负责用户与租户主数据、OIDC 身份接入、角色包与个人蓝图管理、用户自带 LLM 凭证加密托管、项目与任务编排、管理员额度管控，以及向多台 NixOS Runtime Node Agent 派发执行。

> 本文档可直接复制到 Java 控制面仓库作为 `README.md` 使用。其中 Rust 节点接口与本仓库的 `docs/api/openapi.json` 严格对齐。

Java Trigger Service 通过 Apache Camel 管理外部订阅。Scheduler 负责接收触发事件和 Run 完成回调。目标契约见 [ADR 0014](adr/0014-event-triggers-and-resident-listeners.md)。

首版进度查询由 Java 校验租户、用户、工作区和当前 epoch。范围一致时可直接共享快照，无需逐 Run 授权。普通查询直接返回，诊断时将脱敏快照写入新 Run 的 Turn goal。拟议接口见 [ADR 0015](adr/0015-run-progress-and-inspection.md)。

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

## Trigger Service 开发交接

外部监听在 Java 侧运行。独立部署 Trigger Service，使用 Spring Boot 与 Apache Camel，按需要引入对应的组件。Scheduler 与 Temporal Worker 可以同一进程部署。两者独立于 Trigger 的连接和轮询线程池。Rust 只在派发 Run 时创建或复用容器。订阅启动、续租和恢复不调用节点，普通 agent.nix 也不再接受 listeners 字段。

### 接口与事务边界

| 发送方 → 接收方 | 接口 | 接收方职责 |
| --- | --- | --- |
| Java 控制面 → Trigger | PUT /internal/v1/triggers/{triggerId} | 校验配置、归属和版本，持久化期望状态后异步启动。更高 revision 配合 enabled=false 停用 |
| Java 控制面 → Trigger | GET /internal/v1/triggers/{triggerId} | 返回 pending、active、disabled 或 error，附最后收件时间和错误码 |
| 外部供应商 → Trigger | POST /hooks/v1/{triggerId} | 验证原始签名和时间窗，按来源协议在持久化后确认 |
| Trigger → Scheduler | POST /internal/v1/trigger-events | 校验绑定版本和权限，按 eventId 去重，事务写入 inbox 与待启动或通知的工作流指令 |
| Rust 节点 → Scheduler | POST /internal/v1/run-events | 认证节点并核对 nodeId 与业务 runId，保存终态通知。异步从注册节点读取 execution 详情、output 和 artifacts，再向已有 Workflow 发送 agentRunEnded |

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
3. 在零容器下建立订阅，确认 Rust 配额和端口计数不变。排空执行节点后持续接收事件，恢复容量后再派发。旧节点迁移按 ADR 0014 第 5.4 节执行，不建立节点 Listener 客户端。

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
| 子会话 → Main | P0 复用 POST /internal/v1/run-events | 节点只通知终态，Java 从执行详情的 output 解析 decision_request。节点无需传递 sessionId |
| Main → 子会话答复 | POST /internal/v1/agent-requests/{requestId}/answer | 传 choice 和 reason。身份从可信 Activity 绑定解析，范围超限时创建用户待办，禁止模型自行批准 |
| 用户 → 审批待办 | POST /api/v1/approvals/{approvalId}/decision | 校验身份、具体操作摘要、权限版本及有效期。批准或驳回均入审计，按业务 ID 调用 Workflow Update，重试沿用同一审批 ID |
| 节点 → Java，P1 可选 | POST /internal/v1/executions/{runId}/questions 与 GET /internal/v1/agent-requests/{requestId} | 节点认证后按 nodeId、runId 和 callId 提问或限时读取答复。仅允许原节点及原有效执行访问，由 Rust 宿主代理调用。P0 不开放 |

### 一次请示的事务顺序

1. 创建 ses_main 和 ses_scraper。派发前落库 (workflow_1, download, 1, 1) → run_a，绑定 ses_scraper。角色版本显式选择 agent.segment.v1。以普通 goal 传入目标和输出约定。P0 可省略节点 sessionId，启用原生恢复时按下节传入。
2. 收到 run_a 的 run.ended.v1，Inbox 事务提交后返回 202。异步拉取详情并核对状态、当前尝试、归属和 epoch。验证结构化输出与产物引用。单事务写入结果、检查点、问题 req_41、父收件消息和 agentRunEnded 的待投递记录。轮询补偿必须共用此处理器。
3. Workflow 通过 Activity 读取 resultKind。decision_request 进入 waiting_decision，释放子会话执行权并安排 Main 的 Coordinator Activity。若主会话正等待此子任务，允许处理问题。带权限的 Main 回答后，Java 同事务写唯一决策、子收件消息和 decisionResolved 待投递记录。超时或取消与答复按状态竞争。Workflow 先收到答复时按 requestId 缓存，待关联段处理完成再消费。
4. 继续 (workflow_1, download, 1, 2) → run_b。使用原 sessionId、新 Run JWT 与新挂载路径。只有当前段的 final 通过验收才推进下游。技术重试按原映射查询，禁止对同一 Run 重复提交 Turn。
5. 业务 Workflow 关闭后再收到追问时优先读取已保存报告。需要新分析才创建 followup 工作流，记录原 resultRef 和消息关联。子会话的 reply 唤醒 Main，回复原始用户会话。若原任务已经取消，追问不得重新执行其业务动作。

### 容器销毁后的最小恢复请求

从最后一个有效检查点读入任务摘要和已提交的动作，合并未消费消息、有效答复及当前授权范围内的清单。以下是新 Run 已 leased 后发给节点的请求，示例中的观测和决定由 Java 从可信记录组装。

```http
POST /internal/v1/executions/run_b/turn
```

```json
{
  "goal": "继续采集视频。已完成格式检查，尚未下载。请求 req_41 已确认选用 1080p。按本轮 Runtime 提供的路径交付。只执行尚未完成的下载及校验。按 agent.segment.v1 返回 JSON，kind 为 final 时包含 report 和 checkpoint，仍需决策时返回 decision_request。"
}
```

节点目前限制 goal 为 128 KiB，Java 同时控制模型上下文预算。明确区分历史观测与有效指令。根据授权引用按需取数，避免拼入凭证、整段工具日志、媒体字节或过期暂存路径。文件只存在旧节点时先对账迁移。没有检查点或外部操作结果不明时报告缺口，禁止猜测或自动重复执行。

验收时销毁 run_a 的容器再答复，确保 run_b 从原会话继续。再模拟回调重复、主会话忙、两子任务同时请示、审批延迟、节点切换和旧写入者回传。完整用例见 ADR 0016 第 6 节。

### Codex 原生恢复

Rust 节点已提供可选会话字段。Java 负责授权、节点路由、业务检查点和外部副作用对账。每次执行仍然有独立的 runId、租约、凭证和产物目录。节点自行处理 Codex threadId，Java 只提交新的问题或指令。

首次调用 `POST /internal/v1/executions` 的示例，假设工作区和角色已注册。

```json
{
  "runId":"run_a", "tenantId":"ten_a", "userId":"usr_a",
  "workspaceId":"ws_a", "workspaceEpoch":1, "revisionId":"rev_a",
  "sessionId":"ses_scraper", "expectedSessionVersion":0, "ttlSeconds":300
}
```

1. 租约应返回 `sessionId=ses_scraper`、`sessionVersion=0`。调用 `POST /internal/v1/executions/run_a/turn`，例如 `{"goal":"记住本次测试标记 F93Q，只回答已记录。"}`。通过 run.ended.v1 或查询执行详情确认终态。
2. `sessionVersion` 在租约和 GET 详情中都表示**输入版本**。仅 `outcome=succeeded` 时，下次预期版本为输入版本加一。失败、取消、过期、中断保留旧版本。按 runId 去重回调，禁止按回调次数累加。首次失败后版本仍为 0。
3. 新建 `run_b`，沿用上例其他字段并传 `"expectedSessionVersion":1`。即使旧实例已回收，也向原节点提交。第二次 `/turn` 只发 `{"goal":"上次的测试标记是什么？"}`。验收时确认实例 ID 改变，输入版本为 1，回答为 F93Q。旧产物通过授权后的 artifacts 路径读取。
4. `sessionId` 在节点上唯一。省略 expectedSessionVersion 时，未知 ID 会建立空会话，已知 ID 使用最近成功版本。生产追问应始终发送预期版本，防止路由到空节点。版本不匹配或已有活跃 Run 返回 409。租户、用户、工作区、代次、revisionId、agentId、blueprintKey、sourceId 与配置哈希需一致。归属不匹配返回 403。要求 Codex、userId 和 maxConcurrentTasks=1。
5. 密钥缺失或校验失败可能在 /turn 提交阶段返回 503，此时取消尚未执行的租约。已接受的 Turn 在恢复失败时进入失败终态。先对账再决定是否用业务摘要创建独立会话，禁止自动重放可能已生效的操作。旧临时线程无法补录。详见 [ADR 0016](adr/0016-persistent-agent-sessions.md#51-临时容器如何恢复-codex-thread)。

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
