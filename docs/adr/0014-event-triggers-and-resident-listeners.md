# 0014 Apache Camel 外部订阅、工作流触发与 Run 完成回调

**决策**　Listener 指 Java Trigger Service 管理的逻辑订阅。Apache Camel 负责协议接入。Rust 节点只运行按需派发的任务，已移除常驻 Listener。Java、Camel 与 Temporal 部分是开发契约，节点已有接口以 [OpenAPI](../api/openapi.json) 为准。旧节点升级见第 5.4 节。

下载进度、用户查询和并发诊断 Run 的拟议接口见 [ADR 0015](0015-run-progress-and-inspection.md)。

## 1. 分工与数据归属

| 负责组 | 拥有的状态和决策 | 对其他组的承诺 |
| --- | --- | --- |
| Trigger Service（Java + Apache Camel） | 订阅配置、来源凭证引用、验签、连接、游标、过滤、去重、防抖和事件发件箱 | 每次有效触发生成稳定的 eventId，投递给 Scheduler |
| Scheduler 服务（Java 控制面） | 授权、绑定版本、工作区归属、节点选择、预算、Run 映射和回调收件箱 | 校验并持久化请求，通过 Temporal Client 启动或通知 Workflow。派发 Activity 调用节点 HTTP API |
| Temporal Worker（Python PydanticAI） | ProjectWorkflow 的计划版本、依赖、等待、超时和业务尝试 | 应用已校验的计划，决定何时执行步骤。通过 Activity 调用调度、模型和外部服务，更新用户可查询的进度 |
| NixOS Runtime（Rust 节点） | 节点 SQLite、容器与 systemd 服务、资源配额、工作区挂载、产物发布、本地发件箱 | 执行分配到本节点的工作，向 Scheduler 投递 Run 终态 |
| Scheduler AI | 工作流规划、需要语义判断的审核和重新规划 | 由 Scheduler 服务按需调用，返回结构化计划。服务校验权限、预算和依赖后再派发 |

NixOS 节点只需本地 SQLite、容器管理和 HTTPS 客户端。控制面统一管理 Temporal 命名空间、队列和访问凭证。Java Scheduler 使用 Temporal Client，独立部署的 Python PydanticAI Worker 执行 Workflow 和 Activity。PostgreSQL 保存业务记录和查询视图，Workflow 保存计划执行进度。依赖推进只有 Workflow 一个入口。

```mermaid
flowchart LR
  Push[Webhook] --> T[Java Trigger Service + Camel]
  Timer[Cron / 定期检查] --> T
  L[MQTT / Kafka 等订阅] --> T
  T <-->|游标 / 收发件箱| PG[(PostgreSQL)]
  T -->|trigger-events| S[Scheduler 服务]
  S -->|创建 Run / 下发 Turn| R[NixOS Runtime]
  R -->|Run 终态| S
  S -->|Start / Signal| TS[Temporal Service]
  TS -->|通过 Task Queue 调度| W[Python PydanticAI Worker]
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
| stream | Trigger 使用受控 Camel 路由维持连接 | 来源账号及消息 ID，或主题、分区与偏移量。重连时保留原 ID |

所有来源都可以在节点零实例时工作。事件到达后 Scheduler 依据绑定启动或通知工作流，首个就绪步骤才申请 Run。来源需要私网访问时，部署可达该网络的受控 Trigger 实例。暂不支持的平台或自定义常驻程序明确拒绝配置，禁止回退到节点容器。浏览器等有限时任务仍可由普通 Run 执行。

## 3. 接口公共约定

- 以下路径按接收服务区分。新接口用 HTTPS、JSON、camelCase 字段、字符串 ID、RFC 3339 UTC 时间，时长以秒计。节点现有执行接口的时间字段沿用 Unix 秒。错误用 [ADR 0012](0012-api-contract.md) 的 problem+json，按 code 处理。
- 新的内部接口使用 mTLS 识别服务或注册节点。控制面管理订阅，Trigger 只能提交触发事件，节点只能上报已分配 Run 的终态。现有节点管理 API 沿用节点 Bearer 凭证。投递地址由部署配置或可信节点注册表提供。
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

source 为按 kind 区分的对象。webhook 使用上例字段。cron 需要 expression、timeZone。poll 需要 provider、credentialRef、intervalSeconds。stream 需要 provider、connectionRef、credentialRef、topic。connectionRef 指向平台登记且该租户可用的连接配置。credentialRef 是该租户的来源凭证引用。eventTypes 为允许的类型集合。debounceSeconds 为 0 时逐条派发，大于 0 时按订阅版本和类型从首条事件开启固定窗口，保存窗口内所有来源引用，关闭时发出一次聚合事件，payload 携带 batchId、count。Scheduler 可调用 Trigger 的 `GET /internal/v1/batches/{batchId}?cursor=...` 读取按接收顺序排列的 `{items:[{sourceEventId,payload}],nextCursor}`，末页 nextCursor 为 null。批次按租户和绑定授权，分批时沿用消息体上限。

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

## 5. Java Trigger Service 的常驻订阅

### 5.1 配置与执行模型

订阅主键是租户与 triggerId，revision 标识业务配置版本。配置中没有节点、容器、工作区路径或角色包。以下为第 4.1 节的长连接样例。

```json
{
  "tenantId": "ten_acme",
  "revision": 1,
  "enabled": true,
  "source": {
    "kind": "stream",
    "provider": "mqtt",
    "connectionRef": "conn_factory",
    "credentialRef": "cred_factory",
    "topic": "factory/line1/alerts"
  },
  "eventTypes": ["machine.alert.v1"],
  "debounceSeconds": 0
}
```

| 模式 | Trigger 实现 | 空闲成本与限额 |
| --- | --- | --- |
| webhook | 共享入口先验签，再交给受控路由 | 请求体大小、每租户并发与速率 |
| cron / poll | 从 PostgreSQL 分批领取到期记录，按租户公平调度，错开首轮时间，通过有界执行器调用适配器 | 订阅数、最短间隔、每分钟请求数及并发 |
| stream | 按协议使用 Camel Consumer，按来源能力复用同一安全域的会话，断线退避重连 | 活跃连接、文件描述符、缓冲字节与事件速率 |

平台维护 provider 白名单及参数 schema。只允许已审核的 [Camel 组件](https://camel.apache.org/components/4.22.x/index.html) 与 [Route Template](https://camel.apache.org/manual/route-template.html)。校验账号、目标地址、主题及凭证所属租户。禁止用户传入任意 Camel URI、DSL、Bean、脚本或回调地址。凭证运行时按引用解析，日志与事件只保留脱敏字段。连接复用键必须包含租户、连接配置、凭证版本和协议权限范围。

### 5.2 多副本与可靠投递

1. 启用订阅后由 Trigger 副本领取所有权。轮询按到期任务领取，长连接按订阅或分区领取。数据库保存 owner、到期时间和递增代次。代次只标识执行所有者，切换副本不改变业务 revision 或事件去重键。可采用来源原生消费组，同时保留业务去重。
2. 收到消息后校验订阅仍启用、revision 和所有者代次仍有效。在同一 PostgreSQL 事务内写来源收件记录、更新对应分区的连续游标、创建防抖窗口或事件发件记录。提交后才确认来源消息。若组件不能控制确认时机，须先验证重放能力并声明可能漏收的窗口。缺少稳定来源 ID 时要求适配器给出业务键，否则拒绝要求可靠去重的订阅。
3. 旧副本失去所有权后停止消费并释放资源，写入必须带有效代次条件。新副本从已提交位置恢复。凭证轮换或停用时关闭旧会话。版本变更按第 4 节处理积压事件，避免切换时丢弃已接受的业务输入而无审计。
4. Trigger outbox 仅向 Scheduler 发送第 4.2 节事件。Camel 负责来源连接重试，发件箱负责跨服务重投，Temporal 负责任务重试。禁止多层同时重试一次业务操作。监控来源延迟、重连次数、游标停滞、队列深度及最旧待发时间。

### 5.3 资源与隔离

Java 独立核算订阅、连接、轮询和事件预算。全局设连接、内存、并发和队列上限，按租户限流并预留公平份额。参考 [Camel 线程模型](https://camel.apache.org/manual/threading-model.html) 显式配置共享线程池并实测组件自身的线程和连接成本。过载时对可暂停来源暂停拉取，对 Webhook 在接收前返回可重试错误，已确认事件留在持久化队列。避免为每个订阅单独启动 JVM 或线程池。Rust 仅核算实际 Run 使用的容器和资源。

### 5.4 旧节点切换

- 先停旧控制面的新分配与续租，备份 SQLite（含 WAL 中未检查点的数据）和必要凭证配置。用旧节点的 DELETE /internal/v1/listeners/{listenerId}?generation=... 停止常驻容器，确认无活动实例并核对最后已接收的来源位置。用旧服务排空可投递事件，记录待对账项。再停止旧节点并升级。
- 迁移 0007 遇到活动监听器或仍在 preparing/running 的旧监听实例会原子中止。回到旧版本排空后重试。迁移保留 archived_listeners 的订阅标识、凭证引用与游标及 archived_listener_events 的历史事件，不复制 source_credential。归档只供离线核对，须限制访问。Run 发件箱继续工作。回滚旧二进制前恢复升级前的数据库备份。
- 移除节点 AGENTCLUSTER_TRIGGER_URL、旧监听 IPC 挂载及 listeners.* 角色声明，重新发布需要保留的 Run 角色版本。旧节点的监听管理、续租和 listener-events 接口停止使用。操作系统网络端口预留与 Codex Unix Socket 保持不变。
- 在 Java 注册来源和凭证，按来源能力导入最后确认的游标和去重键，逐条核对归档中未确认事件后启用新订阅。新旧系统不同时消费同一来源。无法重放时安排维护窗口并记录缺口。迁移不自动创建 Camel 订阅。


## 6. Scheduler → Runtime 派发与完成回调

### 6.1 现阶段可直接联调

使用 [节点 OpenAPI](../api/openapi.json) 和 外部 agentcluster-control 的接入说明。下例假设节点已登记 ws_sales 的 epoch 7 和 rev_reply。Scheduler 先持久化 taskId、尝试序号、runId、nodeId、Workspace 和 epoch。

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

### 6.2 Runtime → Scheduler 完成接口

`POST /internal/v1/run-events`。配置 AGENTCLUSTER_SCHEDULER_URL 后节点直接投递 Scheduler，沿用第 3 节确认规则。回调使用以下最小正文。endedAt 由节点把 SQLite 秒时间戳转为 UTC。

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

**接口边界**　Runtime 的 HTTPS 请求在 Java 收件接口结束。Java 使用 [Temporal Client 消息接口](https://docs.temporal.io/develop/java/message-passing) 定位 Workflow，Temporal Service 记录事件并调度 [Workflow Task](https://docs.temporal.io/tasks)，Python PydanticAI Worker 轮询 Task Queue 执行。节点无需知道 Workflow ID 或队列名。

| 输入 | 接收方的动作 | Temporal 调用 |
| --- | --- | --- |
| Camel 收到邮件 | Trigger 按来源去重并投递 trigger-events | Java 为新工作流调用 Start，绑定已有工作流的消息调用 Signal |
| 专业 Agent 完成任务 | Runtime → Scheduler 的 run-events，控制面取执行详情并保存结果 | 向已有 ProjectWorkflow 发送 agentRunEnded，唤醒等待中的步骤 |
| 回调尚未上线或疑似丢失 | Java 查询节点终态，经相同的结果处理逻辑入库 | 复用 agentRunEnded，按同一个业务键去重 |

**启动与派发**

1. Scheduler 在接收触发事件的事务中为业务工作流实例分配稳定的 Temporal Workflow ID，连同 Start 指令写入 PostgreSQL outbox。重投复用该 ID，拒绝重复启动已结束的同一业务实例。已有工作流由可信绑定解析目标，外部消息不能自行指定路由。
2. ProjectWorkflow 按计划创建步骤尝试，调用短时 dispatch Activity。调用 Runtime 前，Java 持久化 `(workflowId, taskId, attempt) → (nodeId, runId, tenantId, workspaceId, workspaceEpoch)` 及反向唯一索引 `(nodeId, runId)`。启用 [ADR 0016](0016-persistent-agent-sessions.md) 的多段任务在映射键中增加 segment，普通任务默认第一段。Activity 技术重试沿用同一映射，业务返工才新建尝试。此处的 runId 始终指 Agentcluster 执行 ID。Temporal 自身的 Run ID 另称 temporalRunId。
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

3. Temporal 接受 Signal 后投递器标记已送达。若确认丢失可重投。Workflow 先按节点和业务 runId 去重，检查当前尝试及取消状态，再通过 Activity 读取必要的结果摘要。启用 Session 的任务还要检查 segment 和结果分类，成功的请示段只进入等待决策，最终交付通过验收后才解锁下游。主循环串行更新依赖和步骤状态，只有首次转为 ready 才安排派发。两个前置任务同时结束也只创建一次下游尝试。已关闭的工作流收到迟到结果时归档并对账，禁止自动重开。
4. Workflow 回放使用已记录的 Activity 结果。模型推理、数据库访问和 HTTP 均放在 Activity 中。Scheduler AI 仅处理规划、审核与变更，常规 Signal 和进度推进无需模型调用。

## 7. 投递与故障约定

所有跨服务事件采用至少一次投递。发送端持久化 eventId、目标服务、正文、尝试次数、下次投递时间和最后错误。接收端持久化去重键和请求摘要。服务重启后恢复待发与处理中记录。首版建议请求超时 5 秒，指数退避从 1 秒到 5 分钟并加抖动，429 尊重 Retry-After。超时、网络异常、429 和 5xx 重试。其他 4xx 按错误码修复或对账，超过 24 小时仍失败的事件进入待处理队列并告警。人工重投复用原 ID，去重记录至少覆盖重投期，保留业务唯一约束。

追踪链路使用 triggerId → eventId → workflowRunId → taskId → runId。常驻来源另记 provider、分区、订阅 revision 与 Trigger 所有者代次。各组监控最久未确认事件年龄、积压、重复率、失败原因、监听失联时长和待对账 Run 数。

## 8. 并行开发与验收

| 阶段 | Trigger 组 | Scheduler 组 | NixOS Runtime 组 |
| --- | --- | --- | --- |
| 第一轮 | Webhook、Cron 和投递，使用第 4.2 节样例模拟上报 | 绑定、inbox、Temporal Client、Python PydanticAI Worker、固定计划、节点派发与轮询转 Signal | 提供测试节点、Workspace 和角色包，验证清单可读 |
| 第二轮 | poll 游标、防抖、失败重投 | run-events 收件、依赖推进、低频对账 | SQLite outbox、投递与重启恢复 |
| 第三轮 | Camel 长连接、配额、断线恢复和多副本交接 | 版本核对、限流与回放对账 | 验证无事件时节点零实例、配额不变 |

每个接收方负责从实现生成本服务 OpenAPI，生产方使用本文样例做契约测试。首轮可先用假事件和固定的工作流版本打通以下验收。

1. 节点零实例时重复提交同一邮件事件两次，只创建一个工作流。任务成功后第二个 Agent 能读到对应产物。全程无需 Scheduler AI 决策。
2. 重放同一事件并改变业务内容，返回 422。伪造其他租户或节点返回 403。订阅禁用后收到积压事件，记录 ignored。
3. 断开 Scheduler 后完成 Run，重启节点并恢复网络，回调和轮询同时到达也只派发一次。旧尝试的迟到成功无法覆盖重试结果。
4. 保持长连接空闲，确认节点实例数、端口预留与模型调用均无增长。中止 Trigger 副本，验证接管后从已提交游标恢复，旧所有者不能写入，重复消息不重复派单。
5. 排空 NixOS 节点期间 Trigger 继续收件，待容量恢复后派发。对不支持重放的来源记录可能漏收的时间段。验证单租户连接超限时其他租户仍可投递。
6. 暂停 Temporal 后 Java 仍可持久接收回调。恢复后重投 Signal，再模拟 Worker 重启和回调早于派发响应，确认同一步骤只创建一次业务 Run。
