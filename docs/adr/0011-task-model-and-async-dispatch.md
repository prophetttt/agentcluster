# 0011 任务模型与异步派发

2026-12-24 目标设计，待实施。延续 [ADR 0005](0005-isolate-work-instances-and-coordinate-handoffs.md)、[ADR 0008](0008-tenant-workspaces.md) 和 [ADR 0010](0010-identity-and-user-model.md)，接口见 [ADR 0012](0012-api-contract.md)。

## 层级：任务就是宏观意义上的一项工作

按[术语表](../../GLOSSARY.md)，**任务（委派任务）**是交给一个专业 Agent 的一项完整工作，包含目标、完成条件、输入交付物，以及结果。它属于宏观层面，不是一次模型请求，也不是一次容器执行。为了不和相邻概念混淆，层级固定如下：

```mermaid
flowchart TD
    P["项目：一个交付目标，例如“任务看板 v1”"] --> T1["任务：设计稿"]
    P --> T2["任务：后端 API"]
    P --> T3["任务：验证整合版本"]
    T2 -.依赖.-> T1
    T3 -.依赖.-> T2
    T2 --> R1["Run 1：首次执行（失败）"]
    T2 --> R2["Run 2：重试"]
    R2 --> U1["回合：向执行程序下发的一条指令"]
    R2 --> M["模型请求 × N"]
```

| 层级 | 谁创建 | 生命周期 | 一句话 |
|---|---|---|---|
| 项目 | 用户 | 长期 | 要交付什么 |
| 任务 | 协调 Agent 或用户 | 从创建到交付、失败或取消 | 交给哪个专业 Agent、做什么、做到什么程度算完 |
| Run | 调度器 | 单次执行，重试时新建 | 在哪个实例上、用哪个版本、执行了第几次 |
| 回合（Turn） | 调度器或适配器 | 一个 Run 内的一条指令 | 首版一个 Run 只有一个回合 |
| 模型请求 | 执行程序 | 秒级 | 网关记录用量的单位 |

由此得出两条规则：

- **“做一个任务看板”这种跨角色的整体目标是项目，不是任务。** 协调 Agent 把它拆成多个任务，每个任务只交给一个 Agent（安装）。
- **返工不重新打开已交付的任务，而是创建一个新任务，用 `rework_of` 指向原任务。** 这样每个交付版本都对应唯一的任务和验证结果。

现在的 `tasks` 表只有 `(user_id, task_id, agent_id, project_id)` 四列，表达的是“这个键属于谁”，没有装下任务本身的内容。本 ADR 补齐这一部分。

## 数据模型

**tasks**

| 字段 | 约束与说明 |
|---|---|
| id | TEXT PK，格式 `tsk_` + ULID，由服务端生成 |
| tenant_id | FK tenants。所有查询都必须带上它 |
| project_id | NOT NULL，组合 FK `(tenant_id, project_id)`。历史上 project_id 为空的行归入迁移时创建的“未归档”项目 |
| installation_id | FK user_agents(id)，即负责执行的 Agent 安装，必须属于同一租户 |
| created_by_user_id | FK users。发起人 |
| requested_by | 实际调用方的 principal，例如 `svc:coordinator`。用户自己提交时与 created_by 相同 |
| title | 短标题 |
| goal | 目标正文，上限 128 KiB |
| acceptance_criteria | 完成条件，文本或 JSON |
| inputs | JSON 数组，内容是交付物版本引用（ADR 0008 中的 revision id），不放正文 |
| rework_of | NULL，FK tasks(id) |
| state | 见下文的状态机 |
| blocked_reason | NULL / `dependency` / `help_requested` / `budget` / `user_input` / `capacity` |
| verification | `pending` / `passed` / `failed` / `not_applicable` |
| acceptance | `pending` / `accepted` / `changes_requested` |
| cancel_requested_at | NULL。取消是一个请求，不是瞬时完成的状态 |
| idempotency_key | NULL，UNIQUE(tenant_id, idempotency_key) |
| request_hash | 幂等键对应请求体的哈希，用来拒绝“同一个键、不同内容” |
| version | INTEGER，每次状态变更加 1，用于乐观并发控制（If-Match） |
| max_attempts、max_duration_seconds | 重试次数和单次执行时长的上限。单次时长决定 Run 凭证的 TTL |
| created_at、updated_at、finished_at | |
| legacy_task_ref | 旧 API 中客户端传入的 task_id，用于兼容；UNIQUE(tenant_id, legacy_task_ref) |

**task_dependencies**：`(task_id, depends_on_task_id)`，两者必须属于同一项目。写入时检查是否形成环。

**task_runs（在现有表上扩展）**

- 新增 `task_id` FK tasks(id)。旧的 `(user_id, task_id)` 外键在迁移时回填后废弃。
- 新增 `outcome`：`succeeded` / `failed` / `cancelled` / `expired` / `interrupted` / `lost`。只在 `ended` 状态填写。
- 新增 `failure_code`（使用 ADR 0012 中的错误码）。
- 新增 `created_at`、`provisioned_at`、`executing_at`，用于路线图 P1 的分阶段耗时统计。
- 现有 `state` 枚举、`generation`、部分唯一索引 `instance_busy` 和 `task_busy` 全部保留。“同一实例、同一任务最多一个未结束 Run”这条约束不变。

**task_results**：每个 Run 至多一行，由 Agent 或宿主适配器写入。

| 字段 | 说明 |
|---|---|
| run_id | PK，FK task_runs |
| completion | `completed` / `partial` / `blocked` / `failed` |
| summary | 文本摘要 |
| outputs | 交付物版本引用 |
| self_reported_checks | Agent 自己报告的检查，**不等于验证通过** |
| open_issues | 待解决问题 |
| created_at | |

**task_events**：任务时间线，可以断线后接着读。

| 字段 | 说明 |
|---|---|
| task_id、seq | UNIQUE(task_id, seq)。seq 在任务内单调递增，和状态变更在同一个事务里分配 |
| run_id | NULL |
| type | 例如 `task.created`、`task.state_changed`、`run.created`、`run.phase_changed`、`turn.started`、`turn.completed`、`result.submitted`、`help.requested`、`artifact.published` |
| payload | JSON，**不得包含凭证** |
| created_at | |

`codex_turns` 首版保留，语义改为“Run 的第一个回合”，以后扩展为 `run_turns(run_id, turn_no)`。

## 任务状态机

```mermaid
stateDiagram-v2
    [*] --> queued: 创建
    queued --> blocked: 依赖未完成或容量不足
    blocked --> queued: 条件满足
    queued --> dispatching: 调度器预留实例和 Run
    dispatching --> running: Run 进入 executing
    dispatching --> queued: 构建、启动或交付失败，且未达到重试上限
    running --> delivered: 提交了结果
    running --> blocked: Agent 报告阻塞或请求协助
    running --> failed: 执行失败且达到上限
    running --> interrupted: 重启后无法确认结果
    failed --> queued: 显式重试
    interrupted --> queued: 显式重试
    queued --> cancelled: 取消
    blocked --> cancelled: 取消
    dispatching --> cancelled: 取消，Run 结束后生效
    running --> cancelled: 取消，确认进程退出后生效
    delivered --> [*]
    cancelled --> [*]
```

- `delivered` 只表示 Agent 已交付。验证结果（`verification`）和用户是否接受（`acceptance`）分别记录，互不覆盖，与[项目设计](../project-design.md)一致。
- 结果交付后要修改时，创建一个 `rework_of` 指向原任务的新任务，不回退原任务的状态。
- 每次状态转换都用条件更新：`UPDATE ... WHERE id=? AND state=? AND version=?`，并在同一事务里写入 task_events。

## 异步派发

现在的 `POST /api/v1/runs` 会在同一个 HTTP 请求里完成 Nix 构建、启动容器和交付凭证，耗时可能达到分钟级。改为下面的流程：

```mermaid
sequenceDiagram
    participant Cl as 用户或协调 Agent
    participant API as 控制服务 API
    participant D as 派发循环
    participant H as 宿主驱动
    Cl->>API: POST /me/tasks（带 Idempotency-Key）
    API->>API: 校验权限和幂等键，写入 tasks(queued) 和事件
    API-->>Cl: 202 {taskId, state: queued}，Location 指向任务
    D->>D: 取依赖已满足、容量足够的 queued 任务
    D->>D: 一个事务：现有 prepare 逻辑，创建 Run(reserved)，任务进入 dispatching
    D->>H: 事务外构建、启动容器（沿用现有 launch）
    H-->>D: 就绪
    D->>D: 签发并交付凭证，Run 进入 leased
    D->>H: 自动下发首个回合（目标、完成条件、输入引用）
    D->>D: Run 进入 executing，任务进入 running
    H-->>D: 回合结束，写 task_results，Run 结束，任务进入 delivered 或 failed
    Cl->>API: GET /me/tasks/{id}/events?after=seq 或 SSE
```

要点：

1. **容量不足时不再返回 409。** 任务保持 `queued`，并记录 `blocked_reason=capacity`。排队中的任务**不占凭证，也不占实例**，符合路线图 P0.1 的要求。只有输入本身有误时才同步返回错误，例如安装不存在、Source 不可用、项目不属于该用户。
2. **派发由一个循环负责。** 它由现有的 15 秒定时器和 `cleanup.notify` 唤醒，任务创建、Run 结束、配额变更时也会唤醒它。同一任务的派发靠 `task_busy` 唯一索引防止重复。
3. **对外暴露的 Run 阶段**由内部状态推出：`reserved` 加实例 `preparing` 时显示为 `provisioning`，之后依次是 `issuing`、`ready`（即 leased）、`executing`、`stopping`、`ended`（附带 outcome）。
4. **重启恢复**沿用现有的 `recover_preparing`、`recover_undelivered` 和 `turns::recover`。被收敛掉的 Run 记为 `interrupted` 或 `failed`。对应任务如果还没达到 `max_attempts`、且确认没有进程残留，就回到 `queued`；否则进入 `interrupted`，等协调 Agent 处理。**不自动重放无法确认结果的执行。**
5. **结果写回需要 fencing。** Agent 通过 `/agent/v1/runs/{runId}/result` 用 Run 凭证提交结果。服务端在同一个事务里校验：凭证有效；Run 处于 `executing`；这个 Run 是该任务 generation 最大的一次。迟到的旧 Run 结果返回 409 `stale_run`。
6. **取消**：写入 `cancel_requested_at`。未开始执行的 Run 直接结束；执行中的 Run 走现有的 `stopping` 流程，确认进程退出后任务才进入 `cancelled`。
7. **保留旧的 `POST /api/v1/runs`**，作为 `/admin` 下的调试入口。内部改为“创建任务并等待派发”，过渡一个版本后删除。

## 迁移

1. 新建 tasks_v2 等表。把现有 tasks 行搬过去：`legacy_task_ref = task_id`；tenant_id 由 user_id 查得；project_id 为空的行，归入迁移时为该租户新建的“未归档”项目；state 按最新一个 Run 的状态推出。
2. 给 task_runs 增加 task_id 并回填。`run_owner` 和 `immutable_run_scope` 两个触发器改为基于 task_id 校验。
3. 和其他迁移一样，升级前先排空未结束的 Run（参考 0011 的做法：存在活动 Run 时拒绝迁移）。

## 被否决的方案

- **把任务当成“跨角色的大目标”，一个任务挂多个 Agent**：同一份结果和验证就没法对应到唯一的负责人。现有的 `tasks.agent_id NOT NULL` 也已经表达了“一任务一 Agent”。
- **继续由客户端提供 task_id 作为主键**：不同客户端的命名会冲突，用户之间也会互相猜到对方的 ID。改为服务端生成 ID，客户端的去重需求交给幂等键。
- **保持同步的 POST /runs，只调大超时**：浏览器、NGINX 和协调 Agent 的工具调用都会被拖住，而且客户端断开后，服务端已经在跑的构建无从追踪。
