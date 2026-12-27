# 0014 外部事件、常驻监听与 Run 完成回调

**状态**　跨组开发草案 v1。示例 ID 可作联调样例。现有节点实现支持冷启动或复用、单回合执行、取消、状态查询和产物清单。下文的 Trigger、Scheduler 收件接口、Listener 管理、事件投递和角色包扩展均为拟议契约。节点已实现的字段和 HTTP 状态以 [OpenAPI](../api/openapi.json) 为准。

## 1. 分工与数据归属

| 负责组 | 拥有的状态和决策 | 对其他组的承诺 |
| --- | --- | --- |
| Trigger Service | 信息源配置、订阅启停、验签、Cron、轮询游标、过滤、去重、防抖和事件发件箱 | 对每次有效触发生成稳定的 eventId，投递给 Scheduler。需要常驻进程时向 Scheduler 提交期望状态 |
| Scheduler 服务（Java 控制面） | 授权、绑定版本、工作区归属、节点选择、Listener 租约、预算、Run 映射和回调收件箱 | 校验并持久化请求，通过 Temporal Client 启动或通知 Workflow。派发 Activity 调用节点 HTTP API |
| Temporal Worker（Java 编排组） | ProjectWorkflow 的计划版本、依赖、等待、超时和业务尝试 | 应用已校验的计划，决定何时执行步骤。通过 Activity 调用调度、模型和外部服务，更新用户可查询的进度 |
| NixOS Runtime（Rust 节点） | 节点 SQLite、容器与 systemd 服务、资源配额、工作区挂载、监听进程、产物发布、本地发件箱 | 执行分配到本节点的工作，向 Trigger 可靠转送监听事件，向 Scheduler 投递 Run 终态 |
| Scheduler AI | 工作流规划、需要语义判断的审核和重新规划 | 由 Scheduler 服务按需调用，返回结构化计划。服务校验权限、预算和依赖后再派发 |

NixOS 节点只需本地 SQLite、容器管理和 HTTPS 客户端。Temporal SDK、命名空间、Task Queue 名称、Worker 和 Temporal 访问凭证统一归 Java 控制面组管理。首版可把 Java Worker 与 Scheduler 打包在一起。PostgreSQL 保存业务记录和查询视图，Workflow 保存计划执行进度。依赖推进只有 Workflow 一个入口。

```mermaid
flowchart LR
  Push[Webhook] --> T[Trigger Service]
  Timer[Cron / 定期检查] --> T
  L[常驻 Listener] -->|本地 socket| R[NixOS Runtime]
  R -->|信息源事件| T
  T -->|触发事件 / 订阅期望| S[Scheduler 服务]
  S -->|部署监听 / 创建 Run / 下发 Turn| R
  R -->|Run 终态| S
  S -->|Start / Signal| TS[Temporal Service]
  TS -->|通过 Task Queue 调度| W[Java Worker]
  W -->|派发 Activity| S
  W <-->|规划或审核 Activity| AI[Scheduler AI]
```

## 2. 没有实例时如何启动

以新邮件到达后生成回复草稿为例。控制面先验证用户对租户、项目、工作区和工作流的权限，保存不可变绑定版本，再向 Trigger 写入订阅。绑定至少包含 `tenantId, triggerId, revision, projectId, workspaceId, workflowId, workflowVersion, ownerUserId, enabled`。Scheduler 从本地绑定解析执行目标，外部事件中的内容仅作为输入数据。

| 来源 | 事件由谁产生 | 跨重试稳定的 sourceEventId |
| --- | --- | --- |
| webhook | Trigger 的公网接入端验证原始请求签名和时间窗 | 供应商 delivery ID，按来源账号限定 |
| cron | Trigger 按五段 Cron 与 IANA 时区计算时间 | 计划触发时刻的 UTC 字符串。首版恢复只补最近一次，夏令时重复时刻按 UTC 区分 |
| poll | Trigger 定期拉取支持游标的信息源 | 来源记录 ID 加版本。游标和接收记录同事务提交 |
| resident | 节点在独立常驻容器运行连接器 | 来源消息 ID 或可重放的分区与偏移。重连和迁移保留原 ID |

Webhook、Cron 和普通轮询在零实例时照常工作。事件到达后 Scheduler 生成工作流实例，解锁首批任务，再通过现有节点 API 按需创建容器。仅在需要持续连接、浏览器会话或内网访问时申请常驻实例。

## 3. 接口公共约定

- 以下路径按接收服务区分。新接口用 HTTPS、JSON、camelCase 字段、字符串 ID、RFC 3339 UTC 时间，时长以秒计。节点现有执行接口的时间字段沿用 Unix 秒。错误用 [ADR 0012](0012-api-contract.md) 的 problem+json，按 code 处理。
- 新的内部接口使用 mTLS 识别服务或注册节点。控制面管理订阅，Trigger 只能提交触发事件和监听期望，Scheduler 管理节点监听，节点只能上报自己被授权的来源或 Run。现有节点管理 API 沿用节点 Bearer 凭证。投递地址由部署配置或可信节点注册表提供。
- 每个表中的路径参数均为必填。样例中的请求字段默认必填，例外在正文标明。新建或更新的版本号从 1 递增。相同版本和内容重复提交返回相同结果，旧版本返回 409 `stale_revision`，同版本不同内容返回 409 `revision_conflict`。停用后保留版本墓碑。
- 事件接口首次持久化返回 202，响应体为 `{"eventId":"evt_42","status":"accepted"}`，重复返回 200 和同一 ID、`status=duplicate`。同一幂等键对应不同业务内容时返回 422 `idempotency_key_reused`。仅在本地事务提交后确认。消息体首版上限 256 KiB，超限返回 413，大文件传授权引用。事件、日志和模型上下文均排除密钥与访问令牌。

## 4. Trigger Service 接口

### 4.1 控制面登记、修改和停用

| 调用 | 请求与响应 |
| --- | --- |
| 控制面 → Trigger　`PUT /internal/v1/triggers/{triggerId}` | 全量订阅，下例。200 返回 `triggerId, revision, enabled, status`，status 取 pending、active、disabled、error |
| 控制面 → Trigger　`GET /internal/v1/triggers/{triggerId}` | 200 返回上述状态以及可空的 lastAcceptedAt、lastErrorCode。停用使用更高 revision 的 PUT，enabled=false |
| 供应商 → Trigger　`POST /hooks/v1/{triggerId}` | 按 provider 验证原始请求，提取 sourceEventId。持久化后按供应商协议确认，未知来源 404，验签失败 401 |

```json
{
  "tenantId": "ten_acme",
  "revision": 1,
  "enabled": true,
  "source": {"kind": "webhook", "provider": "mail", "credentialRef": "cred_mail"},
  "eventTypes": ["mail.received.v1"],
  "debounceSeconds": 0
}
```

source 为按 kind 区分的对象。webhook 使用上例字段。cron 需要 expression、timeZone。poll 需要 provider、credentialRef、intervalSeconds。resident 需要 listenerId、revisionId、listenerKey、credentialRef。credentialRef 是该租户的来源凭证引用。eventTypes 为允许的类型集合。debounceSeconds 为 0 时逐条派发，大于 0 时按订阅版本和类型从首条事件开启固定窗口，保存窗口内所有来源引用，关闭时发出一次聚合事件，payload 携带 batchId、count。Scheduler 可调用 Trigger 的 `GET /internal/v1/batches/{batchId}?cursor=...` 读取按接收顺序排列的 `{items:[{sourceEventId,payload}],nextCursor}`，末页 nextCursor 为 null。批次按租户和绑定授权，分批时沿用消息体上限。

控制面与 Trigger 之间通过控制面 outbox 重试订阅同步。禁用时先在 Scheduler 禁止新派发，再同步 Trigger 停止接收和监听。已派发的 Run 走独立取消流程。修改订阅时，排队中的旧版本事件记为 superseded，避免执行新绑定。

### 4.2 Trigger → Scheduler

`POST /internal/v1/trigger-events`，目标为 Scheduler 服务。以下为即时触发样例。

```json
{
  "eventId": "evt_42",
  "triggerId": "trg_mail",
  "revision": 1,
  "tenantId": "ten_acme",
  "type": "mail.received.v1",
  "sourceEventId": "mailbox_7_msg_42",
  "occurredAt": "2026-12-27T08:00:00Z",
  "payload": {"messageId": "msg_42", "subject": "客户询价"}
}
```

Trigger 在一个事务内按 `(tenantId, triggerId, revision, sourceEventId)` 去重、保存输入、更新游标和安排投递或窗口。聚合时 sourceEventId 使用稳定批次 ID。Scheduler 按 eventId 去重，将收件记录与待调度工作同事务写入。每个 eventId 最多关联一个 workflowRunId。对已禁用或过期版本返回 200 和 `status=ignored`，记录原因；租户不匹配返回 403。实际派发前再次核验绑定版本和权限。

Scheduler 从工作流版本读取 maxConcurrent、maxRunsPerHour、预算和失败策略。派发 Activity 在控制面原子预留额度，容量不足时返回阻塞原因，由 Workflow 定时重试。Workflow 检查依赖、必需产物和计划版本，决定下一步。review 和 replan 调用 Coordinator Activity，人工审批等待 Update。决策或待办按工作流实例和步骤版本去重。

## 5. 常驻 Listener 的控制与上报

### 5.1 期望状态与实际状态

首版一个 listenerId 服务一个 resident Trigger。listenerId 标识订阅，generation 标识一次节点分配，workspaceEpoch 标识 Workspace 归属代次，runId 标识单次任务尝试。租约到期和 Run 的 TTL 各自独立。每次启动 Listener 都通过 Scheduler 选择节点，按 Workspace 绑定定位。

| 调用方 → 接收方 | 接口 | 语义 |
| --- | --- | --- |
| Trigger → Scheduler | `PUT /internal/v1/listener-intents/{listenerId}` | 请求 `{tenantId,triggerId,revision,desiredState,revisionId,listenerKey,credentialRef}`。desiredState 为 running 或 stopped。202 返回 `{listenerId,revision,state}`，Location 指向同路径 GET |
| Trigger → Scheduler | `GET /internal/v1/listener-intents/{listenerId}` | 200 返回期望状态、最新已观察状态、generation 和可空 lastErrorCode。Trigger 据此从 pending 转为 active 或 error |
| Scheduler → Runtime | `PUT /internal/v1/listeners/{listenerId}` | 节点分配见下例。202 表示期望状态已落库，Location 指向同路径 GET |
| Scheduler → Runtime | `GET /internal/v1/listeners/{listenerId}` | 200 返回节点状态，示例见下。Scheduler 续租时同步观察状态 |
| Scheduler → Runtime | `PUT /internal/v1/listeners/{listenerId}/lease` | 请求 `{generation,workspaceEpoch,leaseExpiresAt}`。200 返回生效到期时间，只延长有效租约。重复续租幂等，已过期返回 409 `lease_expired` |
| Scheduler → Runtime | `DELETE /internal/v1/listeners/{listenerId}?generation=3` | 持久化停止意图，202 等待退出，已停返回 204。代次不匹配返回 409 `stale_generation` |

节点分配样例。Scheduler 先登记 Workspace、预缓存受信任的角色包，并向 Trigger 登记有效的节点分配，随后才启动服务。

```json
{
  "listenerId": "lst_mail",
  "generation": 3,
  "tenantId": "ten_acme",
  "triggerId": "trg_mail",
  "revision": 2,
  "workspaceId": "ws_sales",
  "workspaceEpoch": 7,
  "revisionId": "rev_mail",
  "listenerKey": "inbox",
  "credentialRef": "cred_mail",
  "leaseExpiresAt": "2026-12-27T08:01:30Z",
  "resumeCursor": "msg_41",
  "limits": {"cpuPercent": 25, "memoryBytes": 268435456, "tasksMax": 64}
}
```

节点状态样例。instanceId、lastHeartbeatAt 和 lastErrorCode 可为空。启动前没有游标时 resumeCursor 为 null。节点拒绝路径与正文 ID 不符、旧代次、过期分配和旧 Workspace epoch。更新程序、凭证或节点时使用新 generation，同代参数固定。

```json
{
  "listenerId": "lst_mail",
  "nodeId": "nixos-01",
  "generation": 3,
  "desiredState": "running",
  "state": "running",
  "instanceId": "ins_mail",
  "leaseExpiresAt": "2026-12-27T08:01:30Z",
  "lastHeartbeatAt": "2026-12-27T08:00:20Z",
  "lastErrorCode": null
}
```

首版建议租约 90 秒，每 30 秒续租。节点用单调时钟计算剩余时长，到期停止接收并终止服务。节点重启后先与 Scheduler 确认当前分配。状态从 pending 经 starting 到 running，异常退出进入 backoff，连续失败超过阈值进入 failed 并告警。停止或过期经 stopping 到 stopped 或 expired。仅在有效租约内允许 systemd 自动恢复。节点 drain 拒绝新部署，Scheduler 迁移或停止监听。维护前同时确认活跃 Run 和 Listener 归零，现有 activeExecutions 只统计 Run。

### 5.2 Listener → Runtime → Trigger

1. Scheduler 调用 Trigger 的 `PUT /internal/v1/triggers/{triggerId}/listener-assignment`，传 `{revision,listenerId,generation,nodeId,enabled}`。Trigger 以单调 generation 更新授权，200 返回 `{generation,resumeCursor}`。首次启用可返回 null。停用时撤销该代，旧代重新启用返回 409。更换节点前先尝试停止旧实例并排空待发事件。
2. 连接器通过实例专用 Unix socket `/run/agentcluster/listener.sock` 请求 `POST /v1/events`，正文为下例的 type、sourceEventId、occurredAt、cursor、payload。Runtime 根据套接字绑定补齐身份与代次，校验允许的事件类型，在节点 SQLite 持久化后返回 202 和 eventId。连接器按来源顺序发送，cursor 是可为空的来源恢复位置。
3. Runtime 用注册节点身份向 Trigger 发送 `POST /internal/v1/listener-events`。Trigger 验证当前授权、租户、节点及代次，按来源消息 ID 去重并持久化，按第 4.2 节投递。即时模式沿用首次接收的 eventId。旧节点上报返回 409 `stale_generation`，节点停止发送并保留记录供对账。

```json
{
  "eventId": "evt_43",
  "tenantId": "ten_acme",
  "triggerId": "trg_mail",
  "revision": 2,
  "listenerId": "lst_mail",
  "nodeId": "nixos-01",
  "generation": 3,
  "type": "mail.received.v1",
  "sourceEventId": "mailbox_7_msg_43",
  "occurredAt": "2026-12-27T08:00:21Z",
  "cursor": "msg_43",
  "payload": {"messageId": "msg_43"}
}
```

每个 Listener 的 outbox 按接收顺序单路投递，等待前一条确认后再发送下一条。Trigger 在接收事务中保存最后连续确认的 cursor，重复事件不回退游标。新节点从该位置继续，跨 generation 的来源去重键保持一致。202 只代表节点本地持久化。对不可重放且需要上游 ACK 的来源，连接器通过同一 socket 的 `GET /v1/events/{eventId}` 查询 `{status:pending|accepted|rejected}`，等 Trigger 确认后再 ACK。来源既无重放也无 ACK 时，掉线期间可能丢事件，需在订阅能力中标明。

### 5.3 Runtime 实现范围

角色包拟扩展以下声明。此片段描述目标 schema，当前打包器尚未支持。构建期由受信任包提供可执行程序，运行期由控制面提供订阅和授权。

```nix
listeners.inbox = {
  package = pkgs.mailListener;
  executable = "mail-listener";
  events = [ "mail.received.v1" ];
  restartSec = 10;
};
```

- Rust 组同步扩展角色包解析、Nix 构建、预览及 OpenAPI。校验 listenerKey、可执行文件和允许事件集合。首版每个活跃订阅使用专用容器，计入租户配额，排除普通 Run 池复用和空闲回收。
- 节点持久化分配、租约、状态和 outbox。用 systemd 模板管理进程组，限制 CPU、内存、进程数和重启频率。停止、租约失效或删除时撤销上报通道与凭证，确认进程退出后再释放资源。
- credentialRef 指向信息源凭证。控制面按节点、订阅和代次授权短期领取，节点通过运行时只读凭证文件交给连接器。凭证服务的签发实现由控制面组负责，联调先用测试连接器和假凭证。监听进程只具备来源访问与本地上报权限，模型调用由另行派发的 Run 获得。默认只发元数据，附件交接走授权引用。

## 6. Scheduler → Runtime 派发与完成回调

### 6.1 现阶段可直接联调

使用 [节点 OpenAPI](../api/openapi.json) 和 [Java 控制面接入说明](../java-control-plane-readme.md)。下例假设节点已登记 ws_sales 的 epoch 7 和 rev_reply。Scheduler 先持久化 taskId、尝试序号、runId、nodeId、Workspace 和 epoch。

```http
POST /internal/v1/executions
Authorization: Bearer <node-token>
Content-Type: application/json

{"runId":"run_reply_1","tenantId":"ten_acme","workspaceId":"ws_sales","workspaceEpoch":7,"revisionId":"rev_reply","ttlSeconds":600,"userId":"usr_alice","taskId":"tsk_reply"}
```

收到 201 和 leased 状态后，调用 `POST /internal/v1/executions/run_reply_1/turn`，正文示例为 `{"goal":"根据已授权的邮件 msg_43 生成回复草稿"}`，202 表示已启动。控制面负责解析来源引用并提供授权输入，示例中的消息 ID 本身不提供读取能力。

- 网络超时先按原 runId 查询，核对归属和阶段，已执行的回合避免再次下发。节点对重复 runId 可能返回 409。容量冲突时排队，过期 epoch 先对账，节点排空时暂停派发。结果不明时保留尝试并对账，确认允许重试后才创建新 runId。
- Scheduler 服务以退避加抖动的方式查询 `GET /internal/v1/executions/{runId}`。当 state 为 ended 时处理 outcome。仅对当前尝试、有效工作区代次且 succeeded 的结果传递 [artifacts 清单](../append-only-workspaces.md#scheduler-获取交付物)。同节点同 Workspace 的下游直接读取 path。跨机迁移需确认数据已同步。必需文件缺失时阻塞下游。
- 取消用 `DELETE /internal/v1/executions/{runId}`。202 代表正在停止，继续等终态。任务、尝试和回合的区别见 [ADR 0011](0011-task-model-and-async-dispatch.md)。

### 6.2 拟议的 Runtime → Scheduler 完成接口

`POST /internal/v1/run-events`。节点直接投递 Scheduler，沿用第 3 节确认规则。回调使用以下最小正文。endedAt 由节点把 SQLite 秒时间戳转为 UTC。

```json
{
  "eventId": "evt_end_43",
  "type": "run.ended.v1",
  "nodeId": "nixos-01",
  "runId": "run_reply_1",
  "tenantId": "ten_acme",
  "workspaceId": "ws_sales",
  "workspaceEpoch": 7,
  "outcome": "succeeded",
  "endedAt": "2026-12-27T08:01:00Z"
}
```

- Runtime 首次把 Run 更新为 ended 时，由 SQLite 触发器在同一事务写 outbox，唯一键为 `(nodeId, runId, type)`。覆盖 succeeded、failed、expired、cancelled、lost、interrupted。文件目录发布与 SQLite 提交之间发生崩溃时，按 runId 对账并记录中断，只有经确认的成功终态可以推进下游。
- Scheduler 按注册节点身份与已保存的尝试核对归属。回调可能先于派发响应到达。轮询与回调共用 `(nodeId, runId)` 终态处理记录，旧尝试只归档。下游调度由第 6.3 节的 Workflow 统一推进。
- 回调启用后保留低频逾期对账。节点为未确认事件保留终态和相关清单，清理前先完成投递或显式处置。调度逻辑只接受白名单事件类型，Run 终态不会自动触发新的入口工作流。

### 6.3 Java 控制面如何交给 Temporal

**接口边界**　Runtime 的 HTTPS 请求在 Java 收件接口结束。Java 使用 [Temporal Client 消息接口](https://docs.temporal.io/develop/java/message-passing) 定位 Workflow，Temporal Service 记录事件并调度 [Workflow Task](https://docs.temporal.io/tasks)，Java Worker 轮询 Task Queue 执行。节点无需知道 Workflow ID 或队列名。

| 输入 | 接收方的动作 | Temporal 调用 |
| --- | --- | --- |
| Listener 收到邮件 | Runtime → Trigger 的 listener-events，经授权和来源去重后转为 trigger-events | Java 为新工作流调用 Start，绑定已有工作流的消息调用 Signal |
| 专业 Agent 完成任务 | Runtime → Scheduler 的 run-events，控制面取执行详情并保存结果 | 向已有 ProjectWorkflow 发送 agentRunEnded，唤醒等待中的步骤 |
| 回调尚未上线或疑似丢失 | Java 查询节点终态，经相同的结果处理逻辑入库 | 复用 agentRunEnded，按同一个业务键去重 |

**启动与派发**

1. Scheduler 在接收触发事件的事务中为业务工作流实例分配稳定的 Temporal Workflow ID，连同 Start 指令写入 PostgreSQL outbox。重投复用该 ID，拒绝重复启动已结束的同一业务实例。已有工作流由可信绑定解析目标，外部消息不能自行指定路由。
2. ProjectWorkflow 按计划创建步骤尝试，调用短时 dispatch Activity。调用 Runtime 前，Java 持久化 `(workflowId, taskId, attempt) → (nodeId, runId, tenantId, workspaceId, workspaceEpoch)` 及反向唯一索引 `(nodeId, runId)`。Activity 技术重试沿用同一映射，业务返工才新建尝试。此处的 runId 始终指 Agentcluster 执行 ID。Temporal 自身的 Run ID 另称 temporalRunId。
3. 派发成功后 Activity 返回业务 runId，Workflow 通过持久化条件等待对应结果并设置超时定时器。Signal 处理器按业务 runId 暂存早到结果。定时器到期先通过 Activity 查询节点，确认执行状态后再决定取消或重试。

**完成与确认**

1. Java 收件事务提交 inbox 与待处理记录后向节点返回 202。此时 Java 接管重试责任。处理器按注册节点地址读取 Run 详情，核对终态、租户、Workspace 和 epoch，把结果与 artifacts 存入业务库，并在同一事务追加唯一 Signal 投递记录。
2. Java 后台投递器向映射中的 workflowId 发送 `agentRunEnded`。示例中的 resultRef 指向控制面结果记录，文件内容、对话全文和凭证留在各自存储中。

```json
{
  "eventId": "evt_end_43",
  "nodeId": "nixos-01",
  "runId": "run_reply_1",
  "taskId": "tsk_reply",
  "attempt": 1,
  "outcome": "succeeded",
  "resultRef": "result_43"
}
```

3. Temporal 接受 Signal 后投递器标记已送达。若确认丢失可重投。Workflow 先按节点和业务 runId 去重，检查当前尝试及取消状态，再通过 Activity 读取必要的结果摘要。主循环串行更新依赖和步骤状态，只有首次转为 ready 才安排派发。两个前置任务同时结束也只创建一次下游尝试。已关闭的工作流收到迟到结果时归档并对账，禁止自动重开。
4. Workflow 回放使用已记录的 Activity 结果。模型推理、数据库访问和 HTTP 均放在 Activity 中。Scheduler AI 仅处理规划、审核与变更，常规 Signal 和进度推进无需模型调用。

## 7. 投递与故障约定

所有跨服务事件采用至少一次投递。发送端持久化 eventId、目标服务、正文、尝试次数、下次投递时间和最后错误。接收端持久化去重键和请求摘要。服务重启后恢复待发与处理中记录。首版建议请求超时 5 秒，指数退避从 1 秒到 5 分钟并加抖动，429 尊重 Retry-After。超时、网络异常、429 和 5xx 重试。其他 4xx 按错误码修复或对账，超过 24 小时仍失败的事件进入待处理队列并告警。人工重投复用原 ID，去重记录至少覆盖重投期，保留业务唯一约束。

追踪链路使用 triggerId → eventId → workflowRunId → taskId → runId。常驻来源另记 listenerId、generation 和 nodeId。各组监控最久未确认事件年龄、积压、重复率、失败原因、监听失联时长和待对账 Run 数。

## 8. 并行开发与验收

| 阶段 | Trigger 组 | Scheduler 组 | NixOS Runtime 组 |
| --- | --- | --- | --- |
| 第一轮 | Webhook、Cron 和投递，使用第 4.2 节样例模拟上报 | 绑定、inbox、Temporal Client、Java Worker、固定计划、节点派发与轮询转 Signal | 提供测试节点、Workspace 和角色包，验证清单可读 |
| 第二轮 | poll 游标、防抖、失败重投 | run-events 收件、依赖推进、低频对账 | SQLite outbox、投递与重启恢复 |
| 第三轮 | listener-assignment、listener-events、游标恢复 | 监听期望、选点、续租、迁移与凭证授权 | 角色包扩展、容器服务、socket、限额与排空 |

每个接收方负责从实现生成本服务 OpenAPI，生产方使用本文样例做契约测试。首轮可先用假事件和固定的工作流版本打通以下验收。

1. 节点零实例时重复提交同一邮件事件两次，只创建一个工作流。任务成功后第二个 Agent 能读到对应产物。全程无需 Scheduler AI 决策。
2. 重放同一事件并改变业务内容，返回 422。伪造其他租户或节点返回 403。订阅禁用后收到积压事件，记录 ignored。
3. 断开 Scheduler 后完成 Run，重启节点并恢复网络，回调和轮询同时到达也只派发一次。旧尝试的迟到成功无法覆盖重试结果。
4. 启动常驻连接器，持续空闲期间没有普通 Run 或模型请求。杀掉进程能在租约内恢复；停止续租后进程退出。重新分配后旧代被拒，重放来源消息不会重复派单。
5. 排空节点时确认 Listener 已迁移或停止，普通 Run 均已结束。对无法重放的信息源记录可能的漏收时间段。
6. 暂停 Temporal 后 Java 仍可持久接收回调。恢复后重投 Signal，再模拟 Worker 重启和回调早于派发响应，确认同一步骤只创建一次业务 Run。
