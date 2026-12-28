# API v1 清单

> 历史规划清单。当前 Rust 节点仅实现 [环境 OpenAPI](api/openapi.json) 中列出的接口，接入流程见 [ADR 0017](adr/0017-stateless-execution-environments.md)。

本文是 [ADR 0012](adr/0012-api-contract.md) 的接口清单，用作实现 OpenAPI 的任务表。实现完成后，以生成的 `docs/api/openapi.json` 为准，本文只保留路径、状态和语义说明。

状态标记：**保留**（形状不变，只迁移前缀）、**修改**（已有，需要改形状或语义）、**新增**、**废弃**。

## 用户面 `/api/v1/me`

| 方法 | 路径 | 状态 | 说明 |
|---|---|---|---|
| GET | `/me` | 新增 | `{userId, handle, displayName, platformRoles, personalTenantId}` |
| DELETE | `/me` | 新增 | 注销。请求体为 `{confirmHandle}`，要求 5 分钟内重新认证过，否则返回 401 `reauthentication_required`。返回 202，工作区内容会被永久删除，见 [ADR 0010](adr/0010-identity-and-user-model.md#注销流程) |
| GET, POST | `/me/projects` | 修改 | 由 `/api/v1/projects` 迁来，不再读取 `X-Agentcluster-User` |
| GET, PATCH | `/me/projects/{projectId}` | 新增 | 改名 |
| GET | `/me/blueprints` | 新增 | 可安装的蓝图目录，只读，不含 `nixSource` |
| GET, POST | `/me/installations` | 修改 | 由 `/users/{user}/agents` 迁来，POST 支持 Idempotency-Key |
| GET, DELETE | `/me/installations/{installationId}` | 修改 | 新增 GET；DELETE 保持 409 `installation_has_unmounted_instances` 的语义 |
| POST | `/me/installations/{installationId}/upgrade` | 修改 | `{revisionId, configRevision}` |
| GET, PUT | `/me/installations/{installationId}/settings` | 修改 | `{blueprintRevision, configRevision, overrides}`，语义同 [ADR 0009](adr/0009-user-deployment-settings.md) |
| GET, POST | `/me/tasks` | 新增 | POST 返回 202 和 Location，见 [ADR 0011](adr/0011-task-model-and-async-dispatch.md)。GET 支持 `projectId`、`state`、`installationId` 过滤 |
| GET | `/me/tasks/{taskId}` | 新增 | 带 ETag |
| POST | `/me/tasks/{taskId}/cancel` | 新增 | 202 |
| POST | `/me/tasks/{taskId}/retry` | 新增 | 仅对 `failed` / `interrupted` 有效，任务回到 `queued` |
| POST | `/me/tasks/{taskId}/acceptance` | 新增 | `{decision: accepted / changes_requested, comment}`。选择 changes_requested 时，可以同时创建一个 rework 任务 |
| GET | `/me/tasks/{taskId}/runs` | 新增 | 该任务的 Run 历史 |
| GET | `/me/tasks/{taskId}/events` | 新增 | `?after=seq`，或 SSE |
| GET | `/me/runs/{runId}` | 新增 | 返回 phase、outcome、failureCode、各阶段时间 |
| GET | `/me/runs/{runId}/result` | 新增 | 读取 task_results，并兼容读取 codex_turns |
| GET | `/me/usage/summary` | 新增 | 只统计本人 |
| GET | `/me/resources` | 新增 | 只读：配额和当前已分配量 |
| GET | `/me/network` | 新增 | 只读：分配到的 IP 和已预留端口 |

## 管理面 `/api/v1/admin`

| 方法 | 路径 | 状态 | 说明 |
|---|---|---|---|
| GET, POST | `/admin/users` | 新增 | 见 [ADR 0010](adr/0010-identity-and-user-model.md)。GET 支持 `?handle=` |
| GET, PATCH, DELETE | `/admin/users/{userId}` | 新增 | PATCH 只能改 handle、displayName、expectedEmail。DELETE 请求体为 `{confirmHandle}`，返回 202，后台永久删除工作区；GET 返回 `purgeState`（`pending` / `running` / `done`） |
| POST | `/admin/users/{userId}/suspend`、`/restore` | 新增 | |
| GET, PUT | `/admin/users/{userId}/roles` | 新增 | 平台角色 |
| GET, PUT | `/admin/users/{userId}/resources` | 保留 | 原 `/users/{user}/resources` |
| GET | `/admin/users/{userId}/instances` | 新增 | 基于 user_instances 视图 |
| PUT | `/admin/users/{userId}/instances/{instanceId}/resources` | 保留 | |
| GET, PUT, DELETE | `/admin/users/{userId}/network` | 保留 | |
| 同 `/me/installations/**` | `/admin/users/{userId}/installations/**` | 修改 | 原 `/users/{user}/agents/**` |
| GET | `/admin/users/{userId}/tasks` | 新增 | |
| POST | `/admin/blueprints/preview` | 保留 | 原 `/agent-blueprints/preview` |
| GET, POST | `/admin/blueprints` | 修改 | 响应增加 `blueprintKey`，`agentId` 字段删除 |
| GET, PUT, DELETE | `/admin/blueprints/{blueprintKey}` | 修改 | 路径参数由数字 id 改为 key |
| GET | `/admin/blueprints/{blueprintKey}/revisions` | 新增 | |
| GET, POST | `/admin/llm-sources` | 保留 | |
| DELETE | `/admin/llm-sources/{sourceId}` | 修改 | 增加引用检查，返回 409 `source_in_use`，并在 `errors` 中列出引用它的安装 |
| GET, POST | `/admin/assets` | 保留 | |
| DELETE | `/admin/assets/{assetId}` | 保留 | 被引用时返回 409 `asset_in_use` |
| GET | `/admin/usage/summary` | 修改 | `agentId` 过滤参数改名为 `installationId` |
| GET | `/admin/runs` | 新增 | 支持 `userId`、`state`、`installationId` 过滤 |
| GET | `/admin/runs/{runId}` | 新增 | |
| POST | `/admin/runs/{runId}/cancel` | 新增 | 替代 `DELETE /agent-credentials/{id}` |
| POST | `/admin/runs` | 废弃 | 原 `POST /api/v1/runs`。过渡期改为“创建任务并等待派发”的调试入口 |
| GET, POST | `/admin/runs/{runId}/turn` | 废弃 | 原 `/runs/{id}/turn`。派发循环会自动下发回合，过渡期保留作调试用 |
| GET | `/admin/audit-log` | 新增 | |

## 执行面 `/agent/v1`（Run 凭证）

| 方法 | 路径 | 说明 |
|---|---|---|
| POST | `/agent/v1/runs/{runId}/result` | 结果写回，fencing 规则见 ADR 0011。旧 Run 提交返回 409 `stale_run` |
| POST | `/agent/v1/runs/{runId}/events` | 进度事件，服务端为每条事件分配 seq |
| POST | `/agent/v1/runs/{runId}/help-requests` | 请求其他角色协助，任务进入 `blocked`（`help_requested`） |

路径中的 runId 必须与凭证绑定的 Run 一致，否则返回 403。

## 现有路由对照

| 现有路由 | 去向 |
|---|---|
| `POST /api/v1/agent-blueprints/preview` | `/admin/blueprints/preview` |
| `GET, POST /api/v1/agent-blueprints` | `/admin/blueprints` |
| `GET, PUT, DELETE /api/v1/agent-blueprints/{id}` | `/admin/blueprints/{blueprintKey}` |
| `GET, PUT /api/v1/users/{user}/resources` | `/admin/users/{userId}/resources`；用户只读视图为 `/me/resources` |
| `PUT /api/v1/users/{user}/instances/{id}/resources` | `/admin/users/{userId}/instances/{instanceId}/resources` |
| `GET, PUT, DELETE /api/v1/users/{user}/network` | `/admin/users/{userId}/network`；`/me/network` 只读 |
| `GET, POST /api/v1/users/{user}/agents` | `/me/installations`、`/admin/users/{userId}/installations` |
| `DELETE /api/v1/users/{user}/agents/{id}` | 同上，加 `/{installationId}` |
| `POST /api/v1/users/{user}/agents/{id}/upgrade` | 同上，加 `/upgrade` |
| `GET, PUT /api/v1/users/{user}/agents/{id}/settings` | 同上，加 `/settings` |
| `POST /api/v1/runs` | `POST /me/tasks`（正式入口）；`/admin/runs`（废弃） |
| `GET, POST /api/v1/runs/{id}/turn` | `/me/runs/{runId}/result`；`/admin/runs/{runId}/turn`（废弃） |
| `GET, POST /api/v1/projects` | `/me/projects` |
| `GET, POST /api/v1/llm-sources`、`DELETE /{id}` | `/admin/llm-sources` |
| `GET /api/v1/usage/summary` | `/admin/usage/summary`、`/me/usage/summary` |
| `GET, POST /api/v1/assets`、`DELETE /{id}` | `/admin/assets` |
| `DELETE /api/v1/agent-credentials/{id}` | `/admin/runs/{runId}/cancel`、`/me/tasks/{taskId}/cancel` |

## 核心 DTO 草案

```jsonc
// Task
{
  "taskId": "tsk_01J...", "projectId": "...", "installationId": "...",
  "title": "后端 API", "goal": "...", "acceptanceCriteria": "...",
  "inputs": [{"revisionId": "..."}], "dependsOn": ["tsk_..."], "reworkOf": null,
  "state": "queued", "blockedReason": null,
  "verification": "pending", "acceptance": "pending",
  "currentRunId": null, "attempts": 0, "maxAttempts": 3, "maxDurationSeconds": 900,
  "createdBy": "usr_...", "requestedBy": "svc:coordinator",
  "createdAt": "2026-12-24T01:00:00Z", "updatedAt": "...", "finishedAt": null
}

// Run
{
  "runId": "...", "taskId": "tsk_...", "generation": 2,
  "installationId": "...", "instanceId": "...", "revisionId": 7,
  "phase": "executing",       // provisioning | issuing | ready | executing | stopping | ended
  "outcome": null,            // ended 时：succeeded | failed | cancelled | expired | interrupted | lost
  "failureCode": null, "assignedCidr": "10.247.0.16/32",
  "createdAt": "...", "provisionedAt": "...", "executingAt": "...", "endedAt": null,
  "deadline": "..."
}
```

`containerName` 和凭证 id 只在 `/admin` 下返回，用户面不暴露宿主细节。

## 错误码

| code | HTTP | 现有对应行为 |
|---|---|---|
| `validation_failed` | 422 | `Failure::Invalid`、各类 400/422。`errors[]` 给出 JSON Pointer |
| `unauthenticated` | 401 | 令牌缺失、无效或过期 |
| `forbidden` | 403 | 权限不足、Run 凭证越权、Origin 校验失败 |
| `not_found` | 404 | 资源不存在，**或不属于当前租户**（不区分这两种情况，防止枚举） |
| `precondition_failed` | 412 | If-Match 不匹配 |
| `stale_revision` | 409 | 兼容：settings 或 upgrade 的版本号过期 |
| `idempotency_key_reused` | 422 | 同一个键、不同内容 |
| `user_suspended` | 403 | 用户被停用或正在注销 |
| `reauthentication_required` | 401 | 注销等敏感操作要求最近重新认证 |
| `confirmation_mismatch` | 422 | `confirmHandle` 与用户的 handle 不一致 |
| `last_admin` | 409 | 不能删除最后一个平台 admin |
| `capacity_exhausted` | 409 / 进入排队 | 安装的实例上限。异步派发后转为 `blockedReason=capacity` |
| `tenant_quota_exceeded` | 409 / 进入排队 | 租户 CPU、内存、实例数额度不足 |
| `quota_below_allocation` | 409 | 降低额度后，低于已分配量或 MemoryCurrent |
| `allocation_retry_required` | 409 | 单实例调额处于 `changing=2` |
| `port_conflict` | 409 | 同一用户的协议和端口已被占用 |
| `network_unassigned` | 409 | 没有地址池，也没有手动分配地址 |
| `network_conflict` | 409 | 地址冲突，或有存活实例时修改网络 |
| `source_unavailable` | 409 | Source 被停用、不存在或协议不符 |
| `source_in_use` / `asset_in_use` / `blueprint_in_use` | 409 | 删除时仍有引用 |
| `installation_inactive` | 409 | 安装已移除，或版本不可用 |
| `installation_has_unmounted_instances` | 409 | 0017 之前的实例没有工作区挂载 |
| `task_busy` | 409 | 同一任务已有未结束的 Run |
| `task_state_conflict` | 409 | 当前状态不允许该操作，例如对 delivered 的任务执行 retry |
| `dependency_cycle` | 422 | 任务依赖形成环 |
| `stale_run` | 409 | 非当前代次的 Run 提交结果 |
| `unsupported_engine` | 422 | 蓝图引擎或 Source 协议不支持该操作 |
| `runtime_unavailable` | 503 | 构建、启动或交付失败。异步派发后转为 Run 的 `failureCode` |
| `internal_error` | 500 | 其余情况 |
