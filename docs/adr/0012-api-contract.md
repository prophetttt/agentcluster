# 0012 API 契约：分层、格式与 OpenAPI 来源

2026-12-24 目标设计，待实施。身份见 [ADR 0010](0010-identity-and-user-model.md)，任务见 [ADR 0011](0011-task-model-and-async-dispatch.md)，完整接口清单见 [API v1 清单](../api-v1.md)。

## 背景

- **后端是唯一事实来源。** `frontend/` 下的现有页面不作为约束，按本 ADR 重写。
- 现有接口中，用户的传法不统一（见 ADR 0010）；错误大多只有状态码；时间格式混用 TEXT 和 unixepoch；同名字段 `agentId` 在蓝图接口和 Run 接口里含义不同；数字 ID 会被 SQLite 复用。
- 文档、smoke 脚本和代码已经出现过分叉（例如 0018 之后的 settings 路径、`POST /runs` 的请求体）。

## 决策

### 1. 按调用方分四层

| 前缀 | 调用方 | 认证 | 说明 |
|---|---|---|---|
| `/api/v1/me/**` | 登录用户；协调 Agent 代用户调用 | 内部访问令牌，`sub` 为用户 | **路径中不出现 userId**。首版操作对象是本人的个人租户。以后支持团队租户时，增加 `/api/v1/tenants/{tenantId}/**`，子资源结构不变 |
| `/api/v1/admin/**` | 平台 admin 或 developer | 内部访问令牌加平台角色，或引导令牌 | 跨租户操作，路径里显式写 `{userId}`，每次调用写审计日志 |
| `/agent/v1/**` | 容器里的 Run | Run 凭证 | 提交结果、事件和协助请求。只能操作该 Run 自己 |
| `/internal/**` | 服务之间 | 服务主体 | 例如 Workspace 回调、网关查询。不经边缘层对外暴露 |

模型网关的 `/providers/openai/v1/**` 不变，不纳入这份控制面契约，单独维护。

### 2. 资源命名与 ID

- 对外 ID 一律是**字符串**，客户端不能解析其中的结构。
- 蓝图对外使用稳定键 `blueprintKey`（即现有的 `agent_key`）。数字 `id` 在 v1 里保留为只读字段，标记为 deprecated。
- `user_agents` 对外统一称为 **installation（安装）**，字段名 `installationId`，路径段为 `installations`。不再使用含义不清的 `agentId` 和 `userAgentId`。网关用量里的 `agentId` 改名为 `installationId`。
- 字段使用 camelCase；枚举值使用 snake_case。

### 3. 时间

API 中的时间一律是 RFC 3339 UTC 字符串（`2026-12-24T01:00:00Z`），OpenAPI 标为 `format: date-time`。时长使用整数秒，字段名以 `Seconds` 结尾。数据库暂不统一，由序列化层转换。

### 4. 错误格式：RFC 9457 `application/problem+json`

```json
{
  "type": "https://agentcluster.dev/problems/capacity_exhausted",
  "title": "实例容量不足",
  "status": 409,
  "code": "capacity_exhausted",
  "detail": "安装 inst_... 已达到 20 个实例上限",
  "requestId": "req_01J...",
  "errors": [{"pointer": "/overrides/ports/web", "code": "port_conflict"}]
}
```

客户端只能依据 `code` 判断错误类型。`title` 和 `detail` 只给人看，内容可能变化。错误码目录在 [API v1 清单](../api-v1.md#错误码) 里维护，新增错误码要同时修改代码和目录。**`detail` 中不得出现凭证、宿主路径或供应商的原始错误。**

### 5. 并发、幂等与异步

- **并发控制**：已有 `configRevision` 和 `blueprintRevision` 的资源继续在请求体里传版本号。任务等新资源在响应里返回 `ETag`，客户端修改时带 `If-Match`。版本不匹配统一返回 412 `precondition_failed`。现有版本号过期时返回的 409，作为兼容行为保留一个版本。
- **幂等**：创建任务、安装、用户和重试 Run 的 POST 接受 `Idempotency-Key` 请求头（最长 128 字符，在租户内唯一），记录保留 24 小时。同一个键、内容相同，返回第一次的响应；内容不同，返回 422 `idempotency_key_reused`。
- **异步**：耗时可能超过 1 秒的操作返回 202，并带 `Location` 指向可轮询的资源。事件流使用 `GET .../events?after=<seq>`（长轮询）和 `Accept: text/event-stream`（SSE，支持 `Last-Event-ID`）。

### 6. 分页与过滤

列表接口统一使用 `?limit=`（默认 50，最大 200）和 `&cursor=`。响应结构为 `{ "items": [...], "nextCursor": "..." | null }`。游标对客户端不透明，按 `(created_at, id)` 倒序排列。不提供 offset 分页。

### 7. OpenAPI 文档从代码生成

- 使用 [utoipa](https://github.com/juhaku/utoipa) 在 handler 和 DTO 上标注，由 `cargo run -- openapi` 输出 `docs/api/openapi.json`，并提交到仓库。
- CI 中重新生成这份文件，与仓库版本做 diff，有差异就失败。README、ADR 和 smoke 脚本只链接到这份文件，**不再手抄请求示例的字段**，只举 curl 用法。
- 契约中的 breaking change（删字段、改语义、收紧校验）必须写进 `docs/api/CHANGELOG.md`。当前处于 1.0 之前，允许在 v1 内做 breaking 调整，但每次都必须登记。

## 被否决的方案

- **手写 openapi.yaml**：0018 已经证明，手写文档和代码会各改各的。
- **所有接口都放在 `/users/{userId}` 下，靠鉴权判断是不是本人**：容易漏掉检查，导致越权（IDOR）；而且协调 Agent 需要知道 userId 才能调用。改用 `/me`，从根本上消除这类越权。
- **GraphQL**：控制面以命令和状态机为主，REST 加事件流已经够用，没必要引入另一套鉴权和缓存模型。
