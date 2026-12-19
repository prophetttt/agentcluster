# 本地 Agent 网关架构

状态：目标设计，尚未实现。面向负责裁剪 Sub2API 或集成 Rust agentcluster 的开发 Agent。

## 目标与边界

单人、单机、单网关进程使用。Rust agentcluster 调度多个 Agent，Agent 经本地网关调用 Claude、OpenAI、Gemini 等服务；Panel 展示每个 Agent 使用的平台、模型、请求数、Token 和估算费用。

agentcluster 负责 Agent 生命周期、任务分配、工具调用与任务重试。网关负责上游凭证、协议适配、请求转发与用量记录。二者通过 HTTP 集成，独立进程运行；agentcluster 使用 Rust 不意味着必须重写现有 Go 网关。

Panel 免登录。Agent 标识用于归属统计，不作为安全认证。上游平台仍需要各自的有效凭证。

## 目标结构

```mermaid
flowchart TB
    Cluster["Rust agentcluster"] --> A["Agent 实例"]
    A -->|"平台协议 + Agent / Run 标识"| G
    subgraph Local["本地网关进程"]
        G["HTTP 入口与归属解析"] --> R["模型路由与并发控制"]
        R --> P["平台适配与流式转发"]
        P --> U["用量归一化与记录"]
        UI["内嵌 Panel"] --> Q["统计查询 API"]
        Q --> DB[(SQLite)]
        U --> DB
        R --> M["进程内状态"]
    end
    P <--> Upstream["Claude / OpenAI / Gemini 等"]
```

最终部署目标：一个网关可执行文件、内嵌前端、SQLite 数据文件和本地配置。不依赖 Redis 或 PostgreSQL。此目标需要改造，不能直接通过删除当前 Compose 服务实现。

## 已有实现与目标差异

| 部分 | 当前代码 | 目标 |
|---|---|---|
| 网关 | Go、Gin、Wire，包含多平台适配 | 优先复用；不预设 Rust 重写 |
| 前端 | Vue，生产构建支持嵌入 Go | 保留本地配置与用量视图 |
| 数据 | Ent / SQL、PostgreSQL | 用量及必要配置使用 SQLite |
| 运行状态 | Redis 和进程内状态 | 单进程内缓存、信号量、会话映射 |
| 用户与商业功能 | 用户、密钥、分组、订阅、支付等 | Agent 注册信息、上游配置、模型路由 |
| simple 模式 | 启动代码声明跳过计费和配额检查 | 作为过渡，不视为已完成裁剪 |

当前 simple 模式仍不等于免认证、无数据库或无 Redis。修改前须追踪实际调用点。

代码入口：

- [启动与模式选择](backend/cmd/server/main.go)
- [依赖装配与后台任务清理](backend/cmd/server/wire.go)
- [Panel 路由](backend/internal/server/router.go)
- [网关路由](backend/internal/server/routes/gateway.go)
- [网关请求编排](backend/internal/handler/gateway_handler.go)
- [持久化模型](backend/ent/schema/)
- [默认部署](deploy/docker-compose.yml)

## Rust agentcluster 集成约定

以下字段和端点是拟议契约，实施时需添加契约测试，不能假设现有服务支持。

每次模型调用携带：

| 字段 | 含义与生命周期 |
|---|---|
| `X-Agent-Id` | 稳定的逻辑 Agent ID，由 cluster 分配，用于跨重启聚合 |
| `X-Agent-Run-Id` | 一次 Agent 运行的 ID，可选 |
| `X-Task-Id` | cluster 任务 ID，可选 |
| `X-Client-Request-Id` | cluster 中一次调用的关联 ID，可选；不承诺请求去重 |

网关生成独立 `request_id`，以 `X-Request-Id` 返回，并为每次上游尝试生成 `attempt_id`。这些身份头在转发到上游前移除。日志关联 ID 与上游 API 凭证分开保存。

Rust 侧把上述字段集中在模型客户端的调用上下文中，所有平台客户端共享归属注入逻辑。保留各平台原生请求格式和流式语义；首期不强制将所有平台转换成同一种 API。

对于不能设置自定义头、只能设置 API Key 的第三方 Agent，提供本地标记值到 `agent_id` 的映射；该标记不传给上游，也不代表访问权限。缺失或未知标识归入 `unattributed`，Panel 明确显示，避免悄悄归给某个 Agent。

本地标识可被其他本机进程伪造，统计只提供可信本地环境中的归属，不提供身份真实性保证。

## 最小数据与统计口径

保留以下逻辑实体，具体 SQL 在实施时确定：

- `agents`：稳定 ID、显示名、创建时间。
- `provider_profiles`：上游平台、端点、凭证引用、可用模型配置。凭证不进入统计响应。
- `requests`：request ID、Agent / Run / Task、请求模型、开始和结束时间、最终状态。
- `usage_attempts`：唯一 attempt ID、request ID、上游配置、实际平台与模型、用量来源、Token 分类、估算费用、价格版本、状态与错误类别。

一次客户端请求可以产生多个上游尝试。Panel 请求数按 request ID 计数；用量按 attempt ID 汇总。已产生用量的失败尝试也计入总量。同一 attempt 重复落库采用唯一约束及更新，避免重复累加。

Token 分类至少涵盖输入、输出、缓存读取和缓存写入；平台原始 usage 保存在受控结构中，以支持重新核对。归一化时定义每个平台缓存 Token 是否已包含在输入 Token 内，避免重复计算。

没有收到 usage 时值为 unknown/null，不能填零。客户端断开、上游超时、流缺少结束帧时标记 partial 或 unknown。估算数据和上游报告数据分开标记。费用是基于模型价格表的估算值，不宣称等于上游账单；金额使用定点表示并记录币种、价格版本。

默认不保存提示词、回复正文或凭证。时间使用 UTC，Panel 按用户时区展示。

拟议查询接口：

- `GET /local/api/agents`：Agent 清单，包括未归属流量。
- `GET /local/api/usage/summary`：时间范围及 Agent、平台、模型筛选，支持按这些维度分组。
- `GET /local/api/usage/requests`：分页请求明细及尝试记录。
- `GET /local/api/health`：服务状态、存储状态、待写入量和记录失败计数。

聚合响应同时返回请求数、失败数、已知 Token、unknown 用量数和估算费用，避免将不完整统计展示为精确总量。

## 状态、持久化与本地访问

SQLite 保存历史；进程内状态保存并发槽位、短期缓存和会话映射。进程重启后临时状态可重建，历史记录必须保留。使用迁移版本管理 SQLite schema，评估 WAL、busy timeout 和串行写入队列；不假设现有 Ent / PostgreSQL 查询可原样运行。

请求开始时写入最小记录，结束或中断时更新。启动时将遗留的进行中请求标为 interrupted。写入队列有容量上限，优雅退出时排空；写入失败必须反映在健康状态与日志中。容量或存储故障时明确拒绝新请求，不静默丢弃统计。进程崩溃仍可能丢失尚未持久化的末尾 usage，Panel 应保留不完整状态。

默认绑定 `127.0.0.1`，免登录模式不暴露到局域网。浏览器访问使用同源策略，配置修改接口校验 Origin；不开放通配 CORS。上游凭证通过受限本地配置或系统凭证存储管理。

若未来需要远程 Agent、跨主机共享、多个网关副本，需要重新设计身份认证及共享状态；这不属于当前本地模式。

## 裁剪顺序与完成条件

1. 建立可用基线。确认当前 simple 模式对目标平台的转发和 usage 行为，先保留 PostgreSQL、Redis。完成条件：至少两个 Agent、两个平台可调用，记录现有验证结果。
2. 加入 Agent 归属与统计。实现头注入、第三方客户端标记映射、用量口径和 Panel。完成条件：按 Agent、平台、模型的统计与明细一致，未知用量可见。
3. 移除商业功能依赖。先断开支付、订阅、余额扣费、注册登录及相关后台任务的调用，再删除无调用代码。保留费用估算。完成条件：本地启动与网关请求不依赖用户商业实体，Panel 免登录。
4. 替换持久化。明确迁移还是从新库开始；保留旧数据库，不自动删除历史。完成条件：SQLite 独立启动，重启保留用量，重复记录不重复计数，查询统计正确。
5. 替换 Redis。逐一盘点认证缓存、计费缓存、并发、限流、会话、调度和后台任务的 Redis 使用点，删除无用功能，其余改为进程内实现。完成条件：不启动 Redis 也能完成调用、故障切换、取消及重启验证。
6. 收敛交付。清理 Wire 装配、配置项、部署文件及 Panel 失效入口。完成条件：一个网关进程加本地文件即可运行，接入 Rust agentcluster 后能追溯 Agent → 请求 → 上游尝试 → 用量。

每阶段独立验证后再继续。本文仅记录目标，不授权在未验证替代行为时直接删除现有数据库或历史数据。

## 必须覆盖的验收场景

- 两个 Agent 调用相同模型仍能独立统计；同一 Agent 调用不同平台能分别统计。
- 普通响应、流式完成、客户端取消、上游失败和 usage 缺失均有明确记录。
- 故障切换产生多次尝试，但客户端请求数只增加一次；已收到响应内容后不盲目重放。
- SDK 或 cluster 主动重试算新的实际请求，关联字段可用于追踪，不自动抹去真实上游用量。
- 网关重启后历史可查询；崩溃遗留请求标记为中断。
- 存储不可写或队列已满时故障可见；凭证与提示词不出现在统计接口中。
- 最终安装无需 PostgreSQL、Redis 或 Panel 登录即可完成上述验证。
