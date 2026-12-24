# LLM 流分发架构

当前独立 Rust 网关支持 OpenAI Chat Completions 与 Responses。更多平台协议、公平排队和故障切换属于后续设计。实现顺序见[执行路线图](agent-runtime-roadmap.md)。

## 1. 核心决策

协调 Agent 选择专业 Agent，Rust 控制面分配实例和 Run。模型网关校验凭证并转发模型请求。每条响应流只返回发起请求的实例。

本文仅适用于 `gateway` 模式。节点运行时另外支持绕过网关的 `runtime`（用户自带 API + API Key）与 `builtin`（引擎自带账号或蓝图内置链路）两种模式，设计思想与安全边界见 [ADR 0013](adr/0013-llm-modes-and-security-boundaries.md)。

LLM 的同一条生成流不能按 token 轮询分给不同容器。容器缺少完整上下文，工具调用参数还可能跨多个帧。需要并行任务时，由 cluster 创建子任务和各自的模型请求，再聚合有明确来源的结果。

| 组件 | 职责 | 持有的状态 |
| --- | --- | --- |
| Agentcluster 控制面，Rust | Agent 注册、容器生命周期、任务/运行调度、任务事件、取消与任务重试 | Agent 清单、run/task/instance 映射、任务状态 |
| 容器内 Agent runtime | 加载 skill、构建平台原生模型请求、解释模型事件、执行注册工具 | 会话上下文、工具状态、任务 checkpoint |
| 本地模型网关 | Agent 归属、模型路由、供应商凭证、调用并发、原生流转发、usage 与费用估算 | SQLite 历史，进程内并发/短期状态 |
| 静态 Panel | 展示环境构造、分流、请求与用量；查询上述服务 | 浏览器筛选条件；不持有供应商凭证 |

宿主 Rust 通过 Unix Socket 与容器内的 Codex App Server 通信。

## 2. 数据链路

控制面签发 Run 凭证 → 容器内 Runtime 读取凭证 → 模型网关认证并选择 Source → 供应商返回响应 → 网关向原调用方转发并记录用量。容器链路的实机验证见 [Codex 测试](../tests/nixos_codex_smoke.sh)。

## 3. 网络与权限

目标网络遵循 [ADR 0007](adr/0007-user-networks-and-scale-out.md)。同一用户的所有容器共享网络命名空间和 127.0.0.1，服务仍需鉴权。Gateway 在宿主运行，使用共享网桥上容器可达的宿主地址。每次请求按 Run Token 鉴权和计费，限制对宿主管理接口和其他用户网络的访问。

## 4. HTTP 契约与归属

### 4.1 请求身份

模型请求使用 Run 的 Bearer 凭证。[认证逻辑](../src/credentials.rs) 根据哈希查找用户、Agent、实例、Task、Run 和 Source。调度凭证必须已交付、有效、未撤销且实例正在运行。无效凭证返回 401。可选归属头与凭证冲突时返回 403。X-Client-Request-Id 仅用于请求关联。

供应商密钥留在网关侧。网关重建上游认证信息，不转发本地凭证和归属头。

### 4.2 平台协议与路由

当前只实现下表前两项，其余为候选协议。

| 平台协议 | 网关路径示例 | 行为 |
| --- | --- | --- |
| OpenAI Chat Completions | `/providers/openai/v1/chat/completions` | 兼容已有调用，支持普通和流式响应 |
| OpenAI Responses | `/providers/openai/v1/responses` | 独立适配，不转成 Chat Completions |
| Claude Messages | `/providers/anthropic/v1/messages` | 保留原生 content/tool/error 事件 |
| Gemini GenerateContent | `/providers/gemini/v1beta/models/{model}:streamGenerateContent?alt=sse` | 保留原生生成响应与 usageMetadata |

模型 ID 与可用能力由运行时配置声明，不在文档硬编码某个价格或“最新模型”。路由键是 `(protocol, requested_model, optional_route)`；得到显式候选 `provider_profile` 列表，每个候选指定实际模型、可信 endpoint、凭证引用、并发限制与优先级。

不允许调用方提交任意上游 URL。当前 OpenAI Chat Source 与供应商凭证保存在受限 SQLite；转发前移除调用归属、本地标记及客户端认证信息，由平台适配器重建供应商认证和允许的协议头；不转发 hop-by-hop 头，不跟随未经配置的重定向。请求体仅在声明的模型别名映射、协议要求及明确的 usage 选项策略下修改。

### 4.3 两级调度

Cluster 首先按显式目标或能力选择 Agent；有会话/工具状态的 run 固定到实例，后续模型回合不重新轮询。无状态副本可按可用槽位和负载选择。单个在途生成绝不跨容器迁移；实例失败由 cluster 根据 checkpoint 决定重跑，产生新的 run/call 记录。

模型网关独立按协议与模型筛选上游，在允许的候选内调度。首版使用确定性的优先级与同级轮询，带 Agent 级、供应商级和全局并发上限；跨模型 fallback 必须显式声明，跨平台协议转换不在首版范围。

## 5. 一次请求与状态机

```mermaid
sequenceDiagram
    participant A as Agent runtime
    participant G as 模型网关
    participant S as 准入与调度
    participant D as SQLite writer
    participant P as 平台适配器
    participant U as 上游
    A->>G: 模型请求与 Run 凭证
    G->>S: 校验路由，申请有界准入
    S-->>G: 接纳/排队/拒绝
    G->>D: 持久化 request 开始记录
    D-->>G: commit 确认
    G->>S: 排队等待公平出队与并发槽位
    S-->>G: 选定候选并获得槽位
    G->>D: 持久化 attempt 开始记录
    D-->>G: commit 确认
    G->>P: 固定候选、凭证引用和 attempt_id
    P->>U: 平台请求
    U-->>P: 响应头与增量字节
    P-->>A: 保持平台字节流与响应头语义
    P->>P: 旁路增量解析 usage 和终止语义
    P->>D: attempt 终态 + usage
    G->>D: request 终态
    Note over A,D: 取消、错误与 EOF 都必须进入终态处理
```

请求状态：`admitted → queued → running → succeeded / failed / cancelled / interrupted`。准入拒绝另记轻量 `rejected` 记录或受控拒绝计数，存储故障时不能保证拒绝记录落库，要通过健康与日志暴露。

尝试状态：`created → connecting → streaming → completed / upstream_error / transport_error / cancelled / interrupted`。额外记录 `downstream_committed`、`protocol_complete`、`usage_completeness`；三者互不替代。

一旦下游响应头已经提交，就锁定本次返回通道，禁止切换上游。收到 EOF 也不自动标记成功：平台适配器必须确认该协议的结束语义。服务端工具事件、内容过滤、流内错误与正常停止需要区分。无法可靠识别的扩展事件保持原样透传，记录观察能力限制。

## 6. 流式转发、背压与取消

`上游字节 → 同一条有背压的数据通路 → Agent`；usage 解析器旁路观察相同字节，不能先收完整结果再返回，也不能创建一个无界后台 reader 把上游读完。HTTP chunk/网络包不是 SSE 事件边界，UTF-8 和 JSON 均可能跨 chunk。

首版实现一个带状态的响应体包装器，在每次 poll 到字节时：

1. 将字节交给有界的协议观察器，更新当前 attempt 的 usage 快照和终止状态。
2. 原字节返回给下游，保持顺序与 payload；不保证 TCP/HTTP 分块形状相同。
3. 不向同一模型流注入 Panel 心跳、自己的错误 JSON 或其他 Agent 输出。

建议初始限制作为配置默认值：请求体 4 MiB、协议观察缓冲 256 KiB/流、全局在途 32、单 Agent 4、供应商按配置设置。观察器超限时停止解析该流，usage 标记 unknown/partial 并记录可见错误；原始响应仍可继续转发。异常无限响应、恶意超大流与缓慢客户端另受总时长、空闲和写出超时约束。

超时分别配置：排队等待、连接、响应头、有效事件空闲、下游写出、整次调用期限。首版可使用排队 5 秒、连接 10 秒、响应头 60 秒、空闲 120 秒、写出 30 秒、总期限 15 分钟，按平台长思考需求调整。心跳可维持传输空闲，但不能无限续期总期限。

Agent 取消或连接断开 → 网关 cancellation token → 停止读取/关闭上游、释放并发槽位、提交终态。停止本地读取不能保证供应商立即停止生成或不计费；已观察到的用量仍保留。无需为了获取 usage 长时间后台读完整个流。

响应体被 drop 时，必须通过已登记的在途请求和受控 finalizer 触发收尾；异步 `Drop` 不可靠，不能仅写一个 detached task 后声称记录一定持久化。服务关闭时先停止准入、限时等待在途与收尾，再取消剩余流并排空写入队列。

## 7. 并发、公平性与故障切换

使用进程内有界调度器统一申请全局、Agent 和 provider 槽位。不要持有全局槽位再无限等待 provider 槽位；调度器选择同时满足条件的请求。按 Agent 轮询待调度队列，同一 Agent 内 FIFO，避免繁忙采集 Agent 占满整个网关。

排队达到上限/等待超时：返回明确的 429 与适当 Retry-After；存储不可用或停机排空：返回 503。Agent SDK 和 cluster 只能有一个明确的重试预算所有者，避免 SDK × 网关 × 任务重试放大。

| 失败位置 | 默认行为 |
| --- | --- |
| 请求未发送且可确认的连接建立失败 | 可在总预算内尝试同协议下一候选，每次新 attempt |
| 已发送请求但未收到响应，处理结果未知 | 默认不自动重放；可能已经生成并计费 |
| 上游 429、5xx，尚未提交下游 | 首版默认返回；显式策略可按错误类别/Retry-After 允许一次候选切换，记录所有尝试 |
| 下游已提交响应头/任何流内容 | 不切换，不拼接第二次生成；保留原协议错误或终止连接 |
| 客户端取消、参数错误、授权错误 | 不自动重试；配置问题交给调用方/运维处理 |

“尚无首 token”不足以证明重试安全。供应商完整响应头之前的网络中断也可能产生用量。默认模型尝试预算为 1；启用切换时显式限定最大尝试数和总调用期限。已发送但结果未知的尝试用量为 unknown，不填零。

不同 Agent 的会话由 cluster 保存。网关不混合提示词，短期 provider 粘性可以按 `(agent_id, run_id, protocol)` 保存，重启后可重建；需要供应商会话引用的调用不得盲目切换到不兼容上游。

## 8. 用量、费用与 SQLite

请求数按 `request_id`，尝试用量按唯一 `attempt_id` 汇总。Agent/SDK 主动重试产生新的 request_id，即使 client_request_id 相同；调用关联不等于去重。更新 attempt 使用 upsert/版本校验，不能重复累加累计 usage 帧。

### 8.1 协议观察与归一化

- OpenAI Chat Completions 可通过 `stream_options.include_usage` 获取流末用量；中断可能收不到最终 usage。由 cluster 模型客户端显式请求该选项，第三方调用不支持时保留 unknown。[官方参考](https://developers.openai.com/api/reference/resources/chat/subresources/completions/streaming-events)
- Claude 的 `message_delta.usage` 是累计值，按字段更新快照而不是逐帧相加；结合 message_start 和终止事件判断完整性，处理流内 error。[官方参考](https://platform.claude.com/docs/en/build-with-claude/streaming)
- Gemini 使用 `usageMetadata`；其 promptTokenCount 包含缓存部分，保留缓存、候选输出、思考等原始分类，不能把缓存读取再次加到总输入。[官方参考](https://aistudio.google.com/api-reference/generate-content)
- Responses 使用独立观察器识别该 API 的终止与 usage 事件，不能沿用 Chat Completions 的 `[DONE]` 判定。

每个 usage 字段可为 null；增加 `source=reported|estimated|unknown` 与 `completeness=complete|partial|unknown`。原始 usage 只保存协议定义的受控计数字段，不能直接保存含正文的整个事件。正常结束但没有 usage 仍可是 `request=succeeded, usage=unknown`。

建议归一化为可计价的互斥输入类别 `input_uncached/cache_read/cache_write`，以及输出、思考等必要类别；同时保留供应商 reported input/output 原值和包含关系版本。某平台缺乏拆分依据时保留 null，不推断为零；多模态/工具计价暂不支持时标记未计价。

费用采用整数 micro-USD（或记录明确定点 scale 与币种），单次尝试绑定不可变 price_version，使用版本化价格规则计算。部分已知类别可给出“已知部分估算”，总费用保持不完整；不能把部分值作为精确总额。展示失败尝试的已知用量与 unknown 次数，费用不承诺等于供应商账单。

### 8.2 已落地的表与索引

迁移脚本见 [`migrations/`](../migrations/)，由控制服务和独立模型网关启动时运行，版本记录在 `schema_migrations`。表结构参考了 sub2api 的 `accounts`、`account_groups`、`usage_logs`：保留供应商配置、模型映射、token 分类、费用与耗时这些维度；本项目把请求和上游尝试拆开，便于按 Agent、Task、Run 统计且不重复计算重试请求。

| 表 | 关键字段 |
| --- | --- |
| gateway_agents | 注册的 Agent ID、名称和启停元数据 |
| api_configs | 受限管理的供应商端点和密钥 |
| agent_credentials | Run 凭证哈希、实例与用户归属、交付和撤销状态 |
| provider_profiles | 协议、`api_config_id`、状态、并发限制、优先级、配置版本 |
| model_routes | `(protocol, requested_model)` 到候选 profile 和实际模型的映射 |
| llm_requests | request_id、Agent/Instance/Run/Task/client_request_id、请求协议与模型、状态和时间 |
| llm_attempts | attempt_id、request_id、attempt_no、候选 profile 与配置版本快照、实际模型、上游请求 ID、状态、TTFB 时间、token 分类、usage/费用完整性、价格版本 |
| schema_migrations | version、applied_at |

`llm_attempts` 对 `(request_id, attempt_no)` 有唯一约束；`llm_requests` 按 Agent/Task/Run 与时间建立索引，尝试按请求/provider/实际模型建立索引。分页使用 UTC 时间+ID 游标；请求数从 `llm_requests` 统计，用量从 `llm_attempts` 统计，不能直接 join 尝试后 count 请求行。token 与费用列为 nullable：`NULL` 是未知，`0` 是已知为零。费用单位为整数 micro-USD，原始 usage 只允许受控 JSON 计数字段，不存模型正文。

当前独立网关已对 OpenAI Chat Completions 和 Responses 写入请求/尝试终态，旁路读取已报告的 prompt/completion/cached/reasoning token。流中断或供应商未提供 usage 时保留未知值；重启将遗留在途记录标为 interrupted。按 Agent/Task 的基础汇总接口已实现；费用计算、其他平台协议、请求明细接口和高并发写入调度器仍待接入。

SQLite 历史与 NixOS StateDirectory 持久化。WAL 允许读写并存，但仍只有一个写者，需处理 SQLITE_BUSY；采用一个写入 actor、busy timeout 和迁移版本管理。[SQLite 官方说明](https://www.sqlite.org/wal.html)

准入并预留容量后立即提交 request 开始记录，覆盖排队取消与超时；出队获得槽位后提交 attempt 开始记录，再向上游发送。准入同时预留终态写入容量，保证每条已接纳流拥有收尾槽位；checkpoint 更新可合并，不能把终态挤出队列。不得因每个 token 写库而阻塞流。队列已满或存储不可写时暂停接纳，健康暴露队列深度、写入错误、最后成功提交时间。

流已经对客户端输出后，磁盘故障无法撤销回复。此时响应 outcome 与 accounting outcome 分开；网关停止新准入、保留有界待提交数据并告警，不能承诺绝不丢失。重启将遗留在途请求标为 interrupted，usage 保留已提交的 partial/unknown，不能编造调用结果或剩余用量。

## 9. 运维入口

管理页面由 NGINX 提供。控制面通过 `/api/v1/llm-sources` 管理来源，通过 `GET /api/v1/usage/summary` 查询汇总。配置边界见[动态管理](dynamic-agent-management.md)，包格式见[Agent 包分发](distribution.md)。
