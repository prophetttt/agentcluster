# 0016 持久化 Agent Session、双向通信与容器回收后恢复

**历史记录**　下文保留原实机验收结果。节点侧会话保存与恢复已由 [ADR 0017](0017-stateless-execution-environments.md) 取代。当前 Session 归外部 Harness 管理，双向通信见 [Java 控制面交接](../java-control-plane-readme.md#agent-session-开发交接)。

## 1. 身份与生命周期

用户委托 Main Agent 下载、翻译并配音。负责采集的 Subagent 发现两个清晰度可选，需要向 Main Agent 请示。视频交付、容器回收后，Main Agent 还可能追问为什么只有 en-orig 字幕。两次交互都应找到同一位采集角色的历史记录，且不能默认重新下载。

| 标识 | 归属与寿命 |
| --- | --- |
| sessionId | Java 持久化的业务会话。Main 是项目中的协调会话，Subagent 是有明确 parentSessionId 的子会话。一个角色可有多个会话。与登录 Session 分离 |
| taskId / attempt / segment | 工作流步骤、业务重试次数、同次尝试内的接续段。请示后继续时只增加 segment，业务重试才增加 attempt |
| runId | 一段执行的唯一 ID。每段最多一个 Turn，使用新租约。技术重投复用同一 runId。Main 由云端 Coordinator Activity 调用模型时无需节点 Run |
| instanceId | 可回收的执行环境，可复用或更换，不是消息地址 |
| threadId / turnId | 引擎内部标识，只在对应引擎和可访问的存储范围内有效。不能替代 sessionId |
| workflowId | Temporal 负责推进业务流程。工作流关闭后，Session 在保留期内仍可查询 |

Java PostgreSQL 保存会话、消息、决策、授权边界、摘要和检查点引用。节点保存执行事实和产物。Temporal 历史只传标识和小型控制结果。Main Agent 按待处理消息唤醒，空闲期间不轮询模型。Camel 只处理外部来源。内部请示不经过外部订阅，也不需要 Rust 监听容器。

### 并发边界

- 创建子会话时固化父子关系、租户、用户、项目、工作区、角色 revision 与允许的操作范围。首版仅允许直接父子间通信。Java 按可信派发表解析发送者，忽略模型自报的身份和接收地址。每次读取、派发、回传都重新校验归属和当前 workspaceEpoch。
- 一个 Session 同时只有一个上下文写入者。Java 在短事务内分配递增 seq、占用执行权并增加 writerGeneration。跨网络等待不持有数据库锁。提交检查点须匹配 generation、当前 segment 和预期版本。旧写入者的结果只归档。租约丢失先对账原 Run，禁止盲目并发重派。
- 消息可随时追加。每次执行固定输入上界 throughSeq，执行期间的新消息留在收件箱。检查点只推进实际处理的连续前缀。不同子会话可以并行。父会话等待子任务时释放执行权，允许优先处理来自该子任务的决策请求，禁止父子双方互等。

## 2. P0 双向通信

### 2.1 子会话向上请示

```mermaid
sequenceDiagram
    participant C as Subagent 会话
    participant R as Rust Runtime
    participant J as Java Scheduler
    participant W as ProjectWorkflow
    participant M as Main Agent
    C->>R: Run A 以 decision_request 结束本段
    R->>J: run.ended.v1
    J->>R: GET execution A
    J->>J: 校验输出，提交检查点、问题与 Signal 发件记录
    J->>W: agentRunEnded(resultRef)
    W->>W: 步骤等待决策，其他就绪分支继续
    W->>M: Coordinator Activity 读取问题和父会话
    M->>J: 回答或请求用户审批
    J->>J: 持久化唯一答复及子会话收件记录
    J->>W: decisionResolved(requestId, answerRef)
    W->>J: 接续原步骤，segment 加一
    J->>R: 创建 Run B，提交恢复上下文与答复
    R->>C: 新 Turn 从检查点继续
```

P0 在安全边界暂停。Scheduler 在 goal 中约定返回以下结构，Agent 遇到阻塞时先整理已完成工作，结束当前 Turn，释放执行资源。等待期间没有存活工具进程或续租要求。此方式无法在长命令执行到一半时透明冻结进程。

```json
{
  "schema": "agent.segment.v1",
  "kind": "decision_request",
  "question": "用户未指定画质，选择哪个版本？",
  "options": ["1080p", "4K"],
  "recommendation": "1080p",
  "checkpoint": {
    "summary": "已核对两种格式，尚未开始下载。",
    "nextAction": "根据答复选择格式并下载",
    "completedActions": ["inspect_formats"],
    "artifactNames": []
  }
}
```

- 新协议只对派发时明确选择 agent.segment.v1 的任务生效。输出必须是单个 JSON 对象，限制大小、深度、选项数并按 kind 校验。拒绝从普通 Markdown、网页正文或日志中识别指令。无效结构进入协议错误处理，禁止当作成功或自动授权。旧任务仍按原完成报告处理。
- 仅当节点 outcome=succeeded 且结果校验通过时分类。decision_request 表示此段已结束，业务步骤进入 waiting_decision。final 要求 report、checkpoint 和通过验收的必需产物。checkpoint 中 summary 为事实摘要，nextAction 在完成时可为 null，completedActions 为动作标识列表，artifactNames 只接受已验证的产物原名。Java 将原名解析为节点返回的实际路径，模型的动作声明不能替代外部操作凭据。其余节点终态按 [ADR 0014](0014-event-triggers-and-resident-listeners.md) 处理。Workflow 必须先读取分类再解锁依赖。不要同时把同一回调解释为完成和请示。
- Java 以 (nodeId, runId, kind) 去重并分配 requestId，保存问题、候选项、目标父会话、原步骤、过期时间和决策权限。Main 的建议不能扩大预算、提升权限或代替用户审批。缺少授权时等待用户，走受认证的审批入口。父会话忙时排队，Workflow 设置持久化超时与请示次数上限，超时默认升级人工或停止步骤。
- 当前节点在成功 Turn 后发布 artifacts 目录内所有合规文件。因此请示前只放可共享成品。私有中间状态仅保存脱敏结构化信息或受控存储引用。未持久化的下载分片、内存、临时路径和运行进程随容器回收丢失。不可安全挂起时先到达可恢复边界，或明确返回无法接续。
- Workflow 不在 Signal 处理器内直接调用模型或发起外部 I/O。Coordinator Activity 以 requestId 查已有决策，技术重试复用已提交结果。答复、取消、超时竞争时只有 pending 状态可原子转出。早到消息按 requestId 暂存。迟到答复留作审计，不能唤醒已取消的步骤。

### 2.2 主会话向下询问或补充指令

| Main 工具意图 | Java 行为 |
| --- | --- |
| ask_agent | 指定已绑定的子会话、问题和可选 resultRef。先查已保存的证据。需要重新分析才安排只读追问，结果以 reply 消息回到父会话 |
| send_message | 将补充要求写入子会话收件箱，P0 在下一段读取。若当前段已完成且无下一段，创建明确的 followup 任务或告知尚未执行 |
| answer_parent_request | 用 requestId 对原问题答复。校验当前用户或 Main 身份、允许选项、截止时间和版本。答复只投给发起请示的子会话 |
| request_approval | 生成用户审批待办，由认证用户批准、驳回或超时。绑定具体操作、资源和预算，操作变更需重新审批 |

仅查询执行进度时走 [ADR 0015](0015-run-progress-and-inspection.md)。当前段在执行中时，普通追问读取最近已提交的证据或排队，禁止对 executing 的 Run 再 POST /turn。父会话收到问题时若需澄清，先把澄清消息和可继续的步骤交回子会话，避免在等待同一问题的会话上再发阻塞请求。

原 Workflow 已关闭时，Java 为新问题创建独立 followup 工作流，关联原 sessionId、原 resultRef 和新的 taskId。它有独立预算、取消和回调归属，不重开原工作流，也不重新触发原任务的下游。只读追问默认只提供授权证据，使用无写工具的模型调用。需要新下载、编辑或发送消息时，按新操作重新授权和派发。仅靠提示词无法强制只读。

## 3. 消息与可靠交付

以下为 Java 内部消息示例。问题与回复各有独立 messageId。requestId 关联问答，inReplyTo 指向原问题，seq 由接收会话分配。身份、引用和顺序字段均由 Java 生成。

```json
{
  "messageId": "msg_902",
  "requestId": "req_41",
  "inReplyTo": "msg_901",
  "fromSessionId": "ses_main",
  "toSessionId": "ses_scraper",
  "seq": 18,
  "type": "decision_resolved",
  "body": {"choice": "1080p", "reason": "满足移动端交付要求"}
}
```

发送方在一个事务内提交消息、待处理记录和 outbox。接收方按 messageId 去重，重复请求返回已存结果。同一幂等键对应不同内容返回 422，过期或版本冲突返回 409。已提交只代表收件成功。只有已应用到本段检查点才能标记 consumed。请求关联只允许一个有效终局答复。Java 重启后扫描未完成待办和未投递 outbox，Temporal 不可达时保留重投。主会话可以主动给子会话发消息，也可由一条已持久化的请求唤醒，不依赖用户在线。

## 4. 容器回收后的恢复

### 4.1 需要保存的内容

| 存储 | 保存内容 | 读取时机 |
| --- | --- | --- |
| PostgreSQL | 原始任务、消息、审批事实、摘要版本、处理到的 seq、已完成动作、未解决问题、下一步、最终报告 | 追问或接续时先读 |
| 受控对象存储 | 大型工具结果、允许保留的原始证据、可选引擎检查点。按租户隔离并校验摘要 | 需要细节时按引用取回 |
| Workspace | 已发布文件及其 Run 清单。用 nodeId、runId、原文件名、实际发布路径和可用的完整性元数据定位 | 需要读取文件时确认挂载与权限 |
| Temporal | 步骤、等待条件、计时器、业务尝试和 resultRef | 调度时使用，不存整段会话或媒体 |

检查点须关联 sessionId、version、throughSeq、来源 runId、角色 revision、workspaceId、epoch、执行引擎及版本。禁止保存 API Key、Run JWT、带签名下载地址、完整环境、私有推理过程或整个 CODEX_HOME。工具内容视为不可信数据，引用必须从授权清单解析。摘要记录可验证事实和依据，不能把模型猜测升级为审批事实。

### 4.2 恢复顺序

1. 对同一用户和项目校验会话归属、保留期、角色版本与当前工作区授权。优先用 Java 已保存的报告直接回答。例如原报告明确写明 en 返回 HTTP 429、en-orig 有 31 条字幕，直接引用这两项证据即可。
2. 需要继续执行时取得写入权，选择最后一个已提交且校验通过的检查点。加载原目标、有效约束和决定、摘要、检查点之后的必要消息、本次问题与证据引用。Main 也采用相同恢复规则。禁止用新一轮问题覆盖原目标。
3. 普通恢复从新线程开始。Java 创建新 runId，绑定同一 sessionId，优先选择有原 Workspace 的节点。重新签发凭证，按当前挂载解析 artifacts[].path。跨机先完成 Workspace 迁移、代次对账及文件可读性验证，未完成则等待或降级到仅用报告回答。
4. 按预算组装 Turn goal。节点当前上限为 128 KiB UTF-8，另需满足模型上下文限制。优先保留权限约束、未完成请求、已确认副作用和本次问题。压缩旧对话并按需检索原文。不可省略关键信息时停止并请求补充。旧 Run 的暂存路径不可复用。
5. 对已完成的外部操作使用稳定业务键和结果凭据。崩溃后若无法确认操作是否已执行，先查供应商或请人工核对，禁止自动重复付款、发信或上传。新段提交结果后更新摘要与消费位置，再释放写入权。
6. 节点中断且本段未提交时，从上个检查点恢复并明确未保存范围。文件已删除、角色版本缺失、引擎不兼容或证据不足时返回具体原因。不得声称已恢复丢失的记录。归档会话在保留期内可按权限重新打开，删除后撤销恢复引用并清理关联快照。Workspace 文件按其独立保留策略处理。

## 5. Codex 集成边界

当前 [Codex 驱动](../../src/engine/codex.rs) 调用 thread/start 时设置 ephemeral=true，读取到带 method 和 id 的服务端请求会报 interactive Codex request unsupported。[systemd 配置](../../src/codex-service.nix) 把 CODEX_HOME 指向临时 RUNTIME_DIRECTORY。[Turn 入口](../../src/node_api/turns.rs) 只接受 leased 状态并在结束时保存 output、error 和产物清单。当前接口无法恢复已经销毁的临时线程。

| 阶段 | 交付能力 | 需要修改什么 |
| --- | --- | --- |
| P0 业务接续 | 主动请示、跨段回复、结束后追问、容器重建 | Java 保存上下文并组装 goal，角色遵循结构化输出约定。现有节点协议和 Codex 源码均可保持不变 |
| P1 在线请示 | 当前 Turn 的 ask_parent 工具短时等待回复 | Rust app-server 客户端及 Java 消息接口。首选经验证的工具适配器，保留 P0 降级 |
| P2 原生线程 | 在受支持且隔离的环境复用持久线程 | Rust 通过临时目录导入导出历史。失败时显式报错，由控制面决定是否使用第 4 节方案 |

**P1**　[Codex App Server 协议](https://developers.openai.com/codex/app-server/) 的 dynamicTools 需要实验能力。握手启用 experimentalApi 后只注册平台允许的工具，Rust 按连接、threadId、turnId、调用 ID 关联 item/tool/call，分流 JSON-RPC 请求与响应。未知工具拒绝。由节点解析当前 runId 并将请求可靠交给 Java，工具进程不持有节点管理凭证。Java 仅将答复交给当前等待方。在线应答成功时原 Turn 继续，禁止同时启动接续段。只有原段结束且检查点确认需要接续后，Workflow 才能创建新 Run。节点等待对应答复，同时继续处理取消、超时和心跳。返回结果用原 RPC 请求 ID。等待上限小于剩余 Run 租约，预留收尾时间。超时后在安全边界以相同 requestId 转 P0，Java 核验问题绑定并复用已有答复。若尚未形成检查点就断线，按中断对账。Main 主动补充消息可评估 turn/steer，必须匹配 expectedTurnId。已结束则排入下一段，不保证打断正在执行的工具。

**P2**　创建非临时线程并记录 threadId 与存储位置。新实例仅在同一受控存储可用、权限重新绑定、引擎与 provider 兼容时调用 thread/resume，再 turn/start。threadId 单独不能恢复历史。先在独占实例验证，避免共享服务的 agent UID 读到其他会话。socket、登录凭证、配置覆盖与历史存储分离。若版本无法安全拆分或导出历史，禁用原生迁移。切勿复制整个运行目录。持久线程不恢复中断中的进程、文件描述符或工具调用。

本次核对的本机 codex-cli 0.179.0 默认 schema 含 thread/resume 和 turn/steer，dynamicTools 仅在实验 schema 中出现。部署前对实际角色包中的 codex 分别运行 `codex app-server generate-json-schema --out <dir>` 和带 `--experimental` 的同一命令，验证模型提供方和工具调用兼容性。无需维护 Codex 分支。

### 5.1 临时容器如何恢复 Codex Thread

**决策**　继续让 systemd 管理临时运行目录。在关停前把可恢复历史保存到容器外，在下一次 thread/resume 前恢复这一条历史。原生续聊需要 threadId 和对应的已存储历史。P0 的摘要恢复始终可独立使用。当前已结束的 ephemeral 线程若从未保存历史，只能依赖已有报告、消息及产物。

| 位置 | 建议内容 | 生命周期 |
| --- | --- | --- |
| Java PostgreSQL | sessionId、检查点版本、经过授权的 engineRef、角色 revision、provider 和消费位置 | 按会话保留策略 |
| 节点 SQLite | codex_sessions 保存归属、版本与加密单线程快照 | 独立于实例，工作区删除或 epoch 改变时清除 |
| 节点私钥文件 | `$AGENTCLUSTER_INSTANCE_ROOT/.codex-session-key`，首次生成 32 字节随机密钥，权限 0600 | 独立备份并限制访问。丢失后旧快照不可解密 |
| 容器内 CODEX_HOME | `/run/ac-<runId>/`，仅恢复本线程的 sessions 文件 | 随服务停止清理 |
| 工作区 | 已发布产物及仍可访问的输入 | 独立验证路径和权限 |

**节点执行顺序**

1. [创建执行](../java-control-plane-readme.md#codex-原生恢复) 时，在 SQLite 写事务内绑定 sessionId、用户、工作区代次、角色与配置。唯一索引阻止同会话并发写入。版本 0 表示无成功检查点。Java 管理跨节点互斥，原生历史不跨机同步。
2. 独占实例启动新的 app-server，照常注入本次凭证。首次使用 `thread/start` 且 `ephemeral=false`。后续由节点解密历史，通过 `systemd-run --machine=… --uid=agent --pipe` 在 guest 中写入当前 CODEX_HOME。先 initialize，再导入，随后 `thread/resume`，核对 thread.id、最后的 turn.id 和完成状态后才允许 `turn/start`。每个 Run 只执行一轮。
3. Rust 在 `turn/completed` 后、停服务前读取该线程的 rollout，限制为 16 MiB。检查路径、旧历史前缀、线程及本轮完成标记。仅保留选定元数据、回合边界、用户和助手消息，省略工具调用、工具输出、推理记录和环境配置。文本本身可能含敏感信息，禁止在提示词或回答中传递凭证。仅使用可信角色。节点已有的 executions 输入与输出仍按原方式保存，快照加密不覆盖整库。
4. 使用 AES-256-GCM 和随机 nonce 加密，认证数据绑定 sessionId 与下一版本。清理服务、发布产物后，按输入版本条件更新检查点，与 Run 成功终态同事务提交。仅保留最新成功版本。取消或失败不会推进。无法恢复时禁止自动切换空线程。先对账已发生的外部操作，再决定是否按 P0 另建会话。
5. 此方案恢复可见对话。压缩上下文、长工具链和引擎升级须单独验证。没有恢复中断进程、未发布临时文件或原工具调用的能力。业务检查点与已发布产物继续由控制面维护。

### 5.2 可复现的版本验证

`cargo test --locked --lib real_app_server_with_mock_responses -- --ignored` 使用真实 Codex 和本机模拟 Responses 服务，连续三次重新创建 HOME 与进程，检查第二、三次请求是否携带历史问答。`cargo test --locked --lib session_checkpoint_survives_instance_and_db_restart` 验证实例换代、SQLite 重开、快照完整性与清理。两项均不启动实际 nspawn 容器。真实容器的两轮验收记录见第 5.3 节。

以下为早期单独验证历史文件依赖的实验。

本机 macOS、codex-cli 0.179.0、stdio app-server、本地模拟 Responses 服务。用隔离的 HOME 和 CODEX_HOME 创建非临时线程，提交一轮带唯一标记的文本，收到 turn/completed 后关闭进程。每组启动全新进程，保持相同 provider 和工作目录，使用原 threadId 调 thread/resume，再调 thread/read 并启用 includeTurns 核对用户输入和模型输出。

| 新进程可用的数据 | 实测结果 |
| --- | --- |
| 空 CODEX_HOME，仅传 threadId | 失败，no rollout found for thread id |
| 全新 CODEX_HOME，仅复制该测试会话的 sessions/ 目录 | 恢复相同 ID，读回两条标记 |
| 原 CODEX_HOME | 恢复相同 ID，读回两条标记 |

这里的 sessions/ 仅含一条合成测试会话。该早期实验仅证明该版本能重新读取这段文本历史，未覆盖第二次模型推理、工具调用、压缩历史、跨版本或 NixOS 容器。目录布局属于实现细节。[官方协议](https://developers.openai.com/codex/app-server/) 提供 thread/resume，不承诺任意版本直接复制目录即可迁移。上线前每个角色包版本都要验证真实容器 A 退出、B 恢复、第二次 Turn 使用历史回答和再次保存。不得用用户真实账户目录做兼容性测试。

### 5.3 NixOS 实机验收

**通过。** 同一 NixOS 宿主机先销毁容器 A，再创建容器 B。B 使用相同 `sessionId` 和预期版本 1，准确复述了只在 A 的请求中提供的随机码。依据为 [当时的宿主机脚本](https://github.com/prophetttt/agentcluster/blob/c3853f92d8900087055958c3fd3bcc9e3ac855a4/tests/nixos_session_resume.sh) 的实际执行输出。脚本直接调用 Rust 节点 API，使用 `agents/codex` 角色包、`maxConcurrentTasks=1` 和 `runtime` 模式，通过 Responses API 直连 DeepSeek `deepseek-flash`。

会话 `ses_7a49ee05d704cd6f8e60b8fa`，工作区 `ws_resume_7a49ee05d704cd6f8e60b8fa`，`workspaceEpoch=1`。两个 Run 的 `outcome` 和 `turnStatus` 均为 `succeeded`，`error` 均为 `null`。

| 证据 | Run A | Run B |
| --- | --- | --- |
| runId | `run_7a49ee05d704cd6f8e60b8fa_0` | `run_7a49ee05d704cd6f8e60b8fa_1` |
| instanceId | `inst_01MAY7619NBPWJFF0AAYZKZ8A9` | `inst_01MAY76C0ZPK99ZXW8AX0XTNM6` |
| 容器 | `ac-a308b616` | `ac-271cd09c` |
| 输入 sessionVersion | 0 | 1 |
| 输出 | `SAVED` | 与宿主机生成的 24 位十六进制随机码完全一致 |

1. A 收到随机码，指令要求仅记在对话中、禁用工具与文件写入、仅回复 `SAVED`。这些是测试指令，未独立审计工具使用。
2. 脚本按实例调用 `POST /internal/v1/instances/retire`，核对 `retiredCount=1`，并通过 `nixos-container list` 确认旧容器消失后才申请 B。
3. B 的新问题不含随机码。脚本在宿主机比对答案，清理测试资源后输出 `PASS`。版本 0 和 1 是两次租约读入的版本。未创建第三个 Run 验证版本 2。

**复测范围。** 按 [当时的宿主机操作说明](https://github.com/prophetttt/agentcluster/blob/c3853f92d8900087055958c3fd3bcc9e3ac855a4/README.md#在宿主机验证销毁后恢复-codex-会话) 使用新的测试租户和密钥。每次更换 Codex 构建或模型提供方时复测。本次日志中的 `codex 1.0.0` 是角色包版本，未记录容器内 Codex CLI 版本。此次未覆盖跨节点迁移、故障中断、长上下文压缩、工具状态恢复、Gateway 或 Java/Temporal 消息链路。

## 6. 联调验收

- 同一 Main 收到两个子会话的请示，模拟反序答复、重复投递和服务重启。每个问题只有一次有效决策，两个子任务分别接续，其他分支照常执行。
- 请示段返回 succeeded 时没有下游派发。原实例销毁后才答复，新 Run 接续原 sessionId 和 attempt，segment 增一，读取原文件，不重复下载。验证 early Signal、审批超时、用户取消和迟到答复。
- 原 Workflow 已关闭且节点离线，已有报告足够时直接回答。证据不足时明确缺口。需读文件时在授权 Workspace 可用后才派发。追问完成不触发原下游。
- 模拟两个写入者、失效租约、跨租户 sessionId、旧 epoch、内容冲突和伪造 artifact 引用，验证拒绝越权和旧检查点覆盖。检查日志、Signal 和快照中没有凭证。
- P1 验证在线回复、并发调用、停止 Turn 和超时交接只产生一个问题。P2 的同节点两轮文本恢复已通过第 5.3 节验收。后续测试检查点损坏时显式失败、控制面对账后另建会话、会话删除和多轮连续恢复。
