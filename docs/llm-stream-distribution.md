# LLM 流分发架构

状态：目标设计，尚未实施。**最新约束：轻量容器默认 HOST、网页动态管理、Rust 模型代理和可选 Built-in 调用，详见 [动态管理设计](dynamic-agent-management.md)。**依据根目录 [LOCAL_AGENT_GATEWAY_ARCHITECTURE.md](../LOCAL_AGENT_GATEWAY_ARCHITECTURE.md)，结合现有 Rust、NixOS 容器和静态面板制定。本文不改变当前运行服务、监听地址或数据库。

## 1. 核心决策

采用 Rust 控制面与 Rust 模型代理分工的两级调度：**agentcluster 动态管理与调度 Agent；gateway 模式通过 Rust 模型代理调用供应商，builtin 模式由原生 Agent 自行调用**。两者可作为独立进程交付。每次模型调用的返回流只回到发起调用的 Agent；任务事件由 Agentcluster 汇总到客户端。

LLM 的同一条生成流不能按 token 轮询分给不同容器。容器缺少完整上下文，工具调用参数还可能跨多个帧。需要并行任务时，由 cluster 创建子任务和各自的模型请求，再聚合有明确来源的结果。

| 组件 | 职责 | 持有的状态 |
| --- | --- | --- |
| Agentcluster 控制面，Rust | Agent 注册、容器生命周期、任务/运行调度、任务事件、取消与任务重试 | Agent 清单、run/task/instance 映射、任务状态 |
| 容器内 Agent runtime | 加载 skill、构建平台原生模型请求、解释模型事件、执行注册工具 | 会话上下文、工具状态、任务 checkpoint |
| 本地模型网关 | Agent 归属、模型路由、供应商凭证、调用并发、原生流转发、usage 与费用估算 | SQLite 历史，进程内并发/短期状态 |
| 静态 Panel | 展示环境构造、分流、请求与用量；查询上述服务 | 浏览器筛选条件；不持有供应商凭证 |

当前已实现独立模型网关；Agent runtime 与工具循环尚未实现。

参考文档里的 Sub2API Go 后端路径在本仓库不存在，不能声称已经检查或裁剪。根据用户更新的偏好，默认目标为 Rust 模型代理；Go 服务只作为可选 HTTP 兼容集成，不作为必需依赖。当前单一 Chat Completions 代理还不等于完整多平台实现。Builtin 模式的登录、TUN 与可观测性边界见动态管理设计。

## 2. 数据链路

```mermaid
flowchart LR
    C[客户端 / Panel] -->|任务与取消| AC[Agentcluster :8080]
    AC -->|按能力、会话、负载调度| A[Agent 容器 A]
    AC --> B[Agent 容器 B]
    A -->|原生平台请求 + 调用上下文| G[独立模型网关 :8787]
    B --> G
    B -->|Builtin 原生客户端，可选 TUN 出口| U
    G --> R[平台 / 模型路由 + 并发准入]
    R --> P[供应商适配器]
    P <--> U[Claude / OpenAI / Gemini]
    P -->|原始字节直接返回各自 HTTP 响应| A
    P -->|增量解析 usage| W[有界写入队列]
    W --> DB[(SQLite)]
    A -->|带 run_id 的任务事件| AC
    AC -->|任务事件 SSE| C
    LP[模型网关本地 Panel :8788] --> Q[统计查询 API]
    Q --> DB
```

有两个不同流协议：

- **模型流**：模型网关 ↔ Agent。保留供应商原生事件，不强制转为 OpenAI 格式。
- **任务事件流**：Agentcluster → 客户端。使用自有事件 envelope，包含 run、Agent、事件类型、序号。用于聚合文本、工具进度与运行状态，不宣称可直接供供应商 SDK 消费。

Agent 收集完整工具调用参数并校验后才执行工具。代理网关永远不执行工具，不把工具参数片段作为 shell 命令分发。

## 3. HOST 优先与动态配置

保留 **Agentcluster `0.0.0.0:8080`**。轻量 Linux 容器默认共享宿主网络 namespace，复用协议栈、路由与 DNS，不分配逐实例桥/NAT。独立 namespace/TUN 仅为显式选择 TUN 的实例创建；详细地址与后端能力规则见 [动态管理设计](dynamic-agent-management.md)。

| 入口 | HOST 默认示例 | 范围 |
| --- | --- | --- |
| Cluster 与当前只读面板 | `0.0.0.0:8080` | 保留现有访问方式；写操作启用前增加管理身份与 Origin/Host 校验 |
| Rust 模型代理数据面 | `127.0.0.1:8787` | HOST 容器可直接访问 |
| 代理本地统计管理面 | `127.0.0.1:8788` | 宿主机本地；不直接开放局域网 |
| 每实例 worker | 动态 loopback 端口或 Unix socket | 实例管理器分配，避免 HOST 端口冲突 |

HOST 下的容器 loopback 就是宿主网络 namespace 的 loopback。TUN namespace 内 loopback 则属于该实例，必须由 driver 配置受控的宿主访问链路与 gateway endpoint。TUN 不能在 HOST 模式下全局改宿主路由。KVM guest 不具备真正的 HOST namespace 共享能力，界面按后端能力禁用该选项。

Agent 配置保存于数据库，由网页动态创建/删除及导入/导出；NixOS 只需可选的基础服务安装，不再逐实例修改 module 或执行 nixos-rebuild。当前代码仍是静态配置原型，上述动态能力待实施。

## 4. HTTP 契约与归属

### 4.1 请求身份

所有模型 SDK 通过共享的 `ModelCallContext` 注入归属头：

| 字段 | 来源与语义 |
| --- | --- |
| `X-Agent-Id` | cluster 分配的稳定逻辑 Agent ID，跨容器重建聚合 |
| `X-Agent-Instance-Id` | 扩展字段，可选，区分同能力副本/重建实例 |
| `X-Agent-Run-Id` | 一次 Agent 运行，包含多次模型调用 |
| `X-Task-Id` | 业务任务；父子任务另在 cluster 中维护 |
| `X-Client-Request-Id` | cluster 生成的单次模型调用关联 ID，不是幂等保证 |
| `X-Request-Id` | 网关生成并在响应头返回，客户端提供的同名头不覆盖它 |
| `attempt_id` | 网关为每次上游尝试生成，仅用于日志与查询记录 |

参考建议：ID 使用受限字符和长度，例如可见 ASCII、不超过 128 字节；拒绝格式错误的请求，缺失或未知 Agent 归属到 `unattributed`。请求可同时记录受限的 supplied ID 与最终归属 ID，但不自动注册未知 Agent。注册/同步由 cluster 通过本地管理面完成。

第三方客户端只能设置 API Key 时，可将本地标记映射到 Agent。显式 Agent ID 优先；标记与显式 ID 冲突时拒绝并记录原因。网关不会把本地标记当成供应商 key，也不会向供应商透传这些头。

模型网关上的 `X-Agent-ID` 只表示用量归属。新任务调度使用独立的 `agentSelector`/`instanceId` 参数。

### 4.2 平台协议与路由

拟议模型入口（尚未实现）：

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
    A->>G: 原生请求 + Agent/Run/Task 上下文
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
| gateway_agents | 注册的 Agent ID、名称和启停元数据；未知请求归属用 `unattributed` 文本，不自动注册 |
| api_configs | 已有的供应商端点和密钥，仅供受限本地管理命令读写 |
| provider_profiles | 协议、`api_config_id`、状态、并发限制、优先级、配置版本 |
| model_routes | `(protocol, requested_model)` 到候选 profile 和实际模型的映射 |
| llm_requests | request_id、Agent/Instance/Run/Task/client_request_id、请求协议与模型、状态和时间 |
| llm_attempts | attempt_id、request_id、attempt_no、候选 profile 与配置版本快照、实际模型、上游请求 ID、状态、TTFB 时间、token 分类、usage/费用完整性、价格版本 |
| schema_migrations | version、applied_at |

`llm_attempts` 对 `(request_id, attempt_no)` 有唯一约束；`llm_requests` 按 Agent/Task/Run 与时间建立索引，尝试按请求/provider/实际模型建立索引。分页使用 UTC 时间+ID 游标；请求数从 `llm_requests` 统计，用量从 `llm_attempts` 统计，不能直接 join 尝试后 count 请求行。token 与费用列为 nullable：`NULL` 是未知，`0` 是已知为零。费用单位为整数 micro-USD，原始 usage 只允许受控 JSON 计数字段，不存模型正文。

当前独立网关已对 OpenAI Chat Completions 写入请求/尝试终态，旁路读取已报告的 prompt/completion/cached/reasoning token。流中断或供应商未提供 usage 时保留未知值；重启将遗留在途记录标为 interrupted。按 Agent/Task 的基础汇总接口已实现；费用计算、其他平台协议、请求明细接口和高并发写入调度器仍待接入。

SQLite 历史与 NixOS StateDirectory 持久化。WAL 允许读写并存，但仍只有一个写者，需处理 SQLITE_BUSY；采用一个写入 actor、busy timeout 和迁移版本管理。[SQLite 官方说明](https://www.sqlite.org/wal.html)

准入并预留容量后立即提交 request 开始记录，覆盖排队取消与超时；出队获得槽位后提交 attempt 开始记录，再向上游发送。准入同时预留终态写入容量，保证每条已接纳流拥有收尾槽位；checkpoint 更新可合并，不能把终态挤出队列。不得因每个 token 写库而阻塞流。队列已满或存储不可写时暂停接纳，健康暴露队列深度、写入错误、最后成功提交时间。

流已经对客户端输出后，磁盘故障无法撤销回复。此时响应 outcome 与 accounting outcome 分开；网关停止新准入、保留有界待提交数据并告警，不能承诺绝不丢失。重启将遗留在途请求标为 interrupted，usage 保留已提交的 partial/unknown，不能编造调用结果或剩余用量。

## 9. 软件打包与运行配置分离

Nix 继续打包 software、skill、默认提示词与 NixOS rootfs；网页保存运行期配置：LLM API/Built-in、HOST/TUN、文件系统、env/secretRef、软件环境和数据保留策略。模型 profile 与端口不写死在 Agent 包内，跨主机配置导出使用符号引用，凭证和运行数据不导出。

完整配置契约与实例管理流程见 [动态管理设计](dynamic-agent-management.md)，示例见 [HOST + Rust 代理](../examples/agent-host-gateway.json)、[TUN + Built-in](../examples/agent-tun-builtin.json)。示例为拟议格式，尚不能直接提交当前 HTTP 服务。

Rust 模型代理凭证保留在代理侧；builtin 原生客户端凭证按实例绑定，不自动转成共享 API key。宿主基础进程可选择 systemd 自启动；每个 Agent 的创建/停止/删除通过受限 driver 与 transient 运行资源完成，不固化在 NixOS service 声明。

软件构建、rootfs 准备和网络/挂载操作分层执行；长期作业返回 job_id。Nix store 不保存密钥、SQLite、workspace 或登录状态，配置回退不撤销文件系统和外部工具副作用。

## 10. Panel 与接口演进

模型网关管理面接口遵循参考文档；账务请求数来自数据库记录：

| 接口 | 数据来源及口径 |
| --- | --- |
| `GET /local/api/agents` | 注册 Agent 与 unattributed，含可见活动摘要 |
| `GET /local/api/usage/summary` | UTC 时间范围、Agent/provider/model 筛选与分组；请求数、失败数、known tokens、unknown 次数、部分费用/完整性 |
| `GET /local/api/usage/requests` | 游标分页，单个 request 附各 attempts 与实际模型 |
| `GET /local/api/health` | 进程、存储、队列、记录失败、拒绝和在途数 |

实例健康、Agent 包已加载、Source 已配置、供应商实际响应成功是四个不同指标。构建状态来自将来的构建任务系统，不根据草稿已保存推断 Nix 构建已成功。Run 事件接口另由 cluster 提供，模型 gateway 的统计事件不混进 LLM 字节流。

## 11. Rust 侧模块边界

后续 Agent runtime 可按阶段实现：

```text
config/         schema、配置版本、导入导出、绑定解析
drivers/        nspawn/HOST/TUN、Ubuntu、VM、远端 runner 与能力探测
jobs/           构建与生命周期作业、资源句柄、重启对账
cluster/        Agent 注册、任务/运行调度、事件与取消
runtime/        profile/skill、ModelCallContext、平台客户端、工具适配器
transport/      有背压 HTTP 流体、取消、观察器、超时
contract/       Agent/Run/Request ID、请求与 usage DTO、版本
panel/          当前静态资源及状态查询
```

默认模型网关为 Rust 独立 binary/crate，通过 HTTP 与 cluster 集成；可选外部服务也遵循契约。额外拆出 ingress、attribution、scheduler、providers、usage、storage 与 admin。契约 DTO 可跨仓库发布，但运行时不得依赖 cluster 内存才能正确记录未知 Agent 流量。

## 12. 实施顺序与验收

| 阶段 | 交付内容 | 必须通过 |
| --- | --- | --- |
| 0：动态配置与 HOST | SQLite 配置、网页 CRUD/导入导出、nspawn HOST driver、挂载/env 与动态端口 | 两实例独立创建/删除/恢复，无需 nixos-rebuild；TUN/VM 等未实现选项明确禁用 |
| A：打通归属链路 | 共享调用上下文、Agent 注册、独立网关入口、容器到宿主机链路 | 两个容器调用同模型，request_id/Agent/Run 可关联；归属头不传上游 |
| B：完成一个协议 | 先做已有 OpenAI Chat Completions，旁路 usage、SQLite、取消收尾 | 首块提前返回；随机拆分 SSE/UTF-8；正常/取消/流内错误/缺 usage；重复 usage 不累加；重启保留历史 |
| C：扩展原生协议 | 接入已验收 Go 适配器，或分别实现 Claude/Responses/Gemini | 至少两个平台；普通与流式结果一致；工具参数跨帧；累计 usage；结束语义与错误分类正确 |
| D：受控分流 | 并发、公平排队、显式 provider fallback、attempt 记录 | 慢 Agent 不堵其他 Agent；队列满拒绝；首个下游响应提交后不重放；每次尝试用量可见 |
| E：统计与交付 | 本地统计 Panel、Rust 代理与动态实例管理交付、数据持久化、故障恢复 | 空间满/只读库/队列满可见且拒绝新调用；崩溃标记中断；金额不完整可见；备份/迁移/回退测试 |

额外测试：代理响应缓冲关闭；超大 usage 帧不会导致无界内存；客户端断开释放上游和槽位；优雅关闭限时排空；相同 client_request_id 的 SDK 重试产生独立 request；基于一请求多尝试的数据验证统计请求数不翻倍；宿主机 loopback、本机容器和外部网卡分别验证监听边界。

当前这次交付仅为设计文档。上述新端点、调度器、SQLite、平台适配和 SDK 归属注入均须按阶段实施，不能把示意配置直接部署到现有模块。
