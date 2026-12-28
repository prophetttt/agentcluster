# 0015 Run 实时进度与并发查询

**状态**　跨组设计草案 v1。下文新增的 CLI、进度接口、SSE 和查询策略均待实现。现有节点契约见 [OpenAPI](../api/openapi.json)，可靠终态通知沿用 [ADR 0014](0014-event-triggers-and-resident-listeners.md#63-java-控制面如何交给-temporal)。

## 1. 一次下载，两种查询

用户问“下载到哪了”，Java Scheduler Service 鉴权后读取下载 Run A 的最新快照，用模板直接回复。用户问“为什么速度变慢，是否需要重试”，Java 可以创建独立的诊断 Run B，把同一用户、同一工作区的进度快照作为输入，收到 B 的完成回调后把分析返回原会话。两条路径都不占用 A 的对话线程，也不需要 Scheduler AI 定时轮询。

```mermaid
sequenceDiagram
    participant A as Run A 下载工具
    participant R as Rust Runtime
    participant J as Java Scheduler
    participant U as 用户
    participant B as Run B 诊断
    A->>R: 原子替换 progress/status.json
    U->>J: 下载到哪了
    J->>R: GET A/progress
    R-->>J: 执行状态与最新样本
    J-->>U: 视频流 76.6%，字幕待处理
    opt 需要解释异常且预算允许
        U->>J: 速度为什么下降
        J->>J: 核对用户及工作区归属，选择最近样本并脱敏
        J->>B: 创建独立 Run，提交诊断 Turn
        B-->>J: 经所在节点发送 run.ended.v1
        J->>B: 经所在节点获取 B 的执行结果
        J-->>U: 分析结论，标注观测时间
    end
    R-->>J: A 的 run.ended.v1
    J->>J: 核对终态和已发布产物，通知原 Workflow
```

**职责**　工具提供测量值，Runtime 拥有生命周期和最新快照，Java 负责用户授权、跨节点路由、订阅复用和诊断请求，Temporal 负责工作流依赖。下载进度 100% 只表示当前传输完成。合并、校验、发布仍可能失败。只有经核对的 Run 终态才能推进下游。

## 2. 节点如何采集

首版在 append-only 模式下接入工具进度。其他模式先提供生命周期状态。沿用 [Run 工作目录](../../src/instance_runtime.rs) 和 [产物发布规则](../append-only-workspaces.md)。

```text
/workspace/out/<containerName>/runs/<runId>/
├── progress/status.json    可变的最新工具样本
├── temp/                   临时下载和中间文件
└── artifacts/              仅存放待发布的最终文件
```

- Runtime 在提交 Turn 前创建 progress 和 temp。宿主机按数据库中的 instanceId 和 runId 定位 workspace-outputs/<instanceId>/runs/<runId>/progress/status.json。容器名与 instanceId 不可互换。禁止从工具输入拼接宿主路径。
- [Codex 驱动](../../src/engine/codex.rs) 有两种工作目录。共享模式使用 Run 目录，单任务模式可能在 /workspace。由 Runtime 在每次 Turn 的指令中传递绝对工作路径。工具包装器接收显式的 --run-dir 参数，禁止覆盖共享服务的全局环境变量。首版约定每个 Run 一个进度协调器，多路下载由它汇总，避免多个进程互相覆盖。
- 角色包安装 agent-progress 和 agent-yt-dlp。下载 Skill 使用包装器，包装器解析 yt-dlp 的结构化进度输出，FFmpeg 适配器读取 -progress 的时间值。每秒最多写两次，阶段切换及时刷新。保留原工具退出码，进度写入失败只降低可观测性。自定义程序也可以调用 agent-progress update。普通未适配命令只显示已知阶段。
- 写入时在同目录独占创建随机临时文件，写完整后原子 rename。样本允许丢失，不逐条 fsync，不写入产物目录。首版不保留无界 events.jsonl。工具输入示例如下。

```json
{
  "version": 1,
  "phase": "downloading",
  "step": "video",
  "attempt": 1,
  "unit": "bytes",
  "current": 8150000,
  "total": 10644633,
  "ratePerSecond": 524288
}
```

工具阶段限定为 preparing、downloading、processing、verifying、retrying。step 采用角色声明的短标识。unit 支持 bytes、items、milliseconds。未知总量或速率填 null。计数非负、有限，total 已知时必须大于零且不小于 current。attempt 从 1 开始，重试或切换 step 时允许进度回退。分片预估总量不当作精确值。禁止写入 URL、Cookie、凭证、命令行、原始日志和模型对话。

## 3. Java 读取的快照契约

拟新增节点内部接口 `GET /internal/v1/executions/{runId}/progress`。复用节点认证。Run 不存在返回 404，认证失败返回 401。已存在但无样本返回 200 和 sample=null。示例为传输阶段，时间与数值仅供联调。

```json
{
  "version": 1,
  "nodeId": "local-debug",
  "runId": "run_download",
  "tenantId": "ten_demo",
  "workspaceId": "ws_demo",
  "workspaceEpoch": 1,
  "state": "executing",
  "outcome": null,
  "streamId": "stream_01",
  "sequence": 18,
  "observedAt": "2026-12-27T12:00:00Z",
  "stale": false,
  "sample": {
    "phase": "downloading",
    "step": "video",
    "attempt": 1,
    "unit": "bytes",
    "current": 8150000,
    "total": 10644633,
    "ratePerSecond": 524288,
    "percentage": 76.56,
    "etaSeconds": 5
  }
}
```

- 节点根据 executions 与 instances 填入身份、状态及 outcome。reserved 表示正在准备，leased 表示等待 Turn，executing 表示运行中，stopping 表示正在停止，ended 表示终态。构建期间允许按 Java 预分配的 runId 查询。v1 不从终端日志推断精确构建进度。
- Rust 计算 percentage = round(100 × current / total, 2)，etaSeconds = ceil((total − current) / ratePerSecond)。缺少可靠分母时对应字段为 null。界面按当前步骤标注进度，项目整体进度另按 Workflow 完成的步骤数展示。
- 活跃 Turn 由节点共享采样器每秒最多读取一次，文件 I/O 在阻塞线程完成，不持有 SQLite 锁。按已验证的目录描述符安全打开，拒绝符号链接、路径逃逸、硬链接和非普通文件，使用非阻塞打开避免 FIFO 卡死。限制输入为 8 KiB，严格校验字段。畸形样本保留上一份有效值，错误日志限频。
- 按文件替换标识检测新上报，重复读取同一文件不能刷新 observedAt。节点记录收到新样本的 UTC 时间，按单调时钟计时。执行中超过 15 秒未更新标记 stale，隐藏速率与 ETA。没有样本时 observedAt=null、stale=false，显示“暂无工具数据”。陈旧不等于失败。
- 内存仅保留每个活跃 Run 的最新快照。每个采集生命周期生成 streamId，sequence 在样本、状态或陈旧标记变化时递增。重启后重新读数据库，旧文件在收到新上报前视为陈旧。状态进入 ended 后停止采样、丢弃迟到数据并释放缓存，接口返回终态与 sample=null。最终报告与文件使用现有执行详情接口。
- 同一容器的 Run 可能共享 agent UID。进度文件属于不可信提示，不能据此授权、计费、取消、决定成功或触发重试。需要防止同容器互改时使用独立实例或独立 OS 身份。

## 4. Java 与实时界面

Java 对用户提供 `GET /api/v1/tasks/{taskId}/progress`。先按第 5 节校验归属，再从当前业务尝试解析节点与 Run，校验返回的 nodeId、runId、tenantId、workspaceId 和 workspaceEpoch。禁止客户端指定节点 URL。无权访问和未知任务统一返回 404。节点不可达时可展示带时间的旧值并标记 stale，无缓存返回 503。切换尝试时清除旧值。

首版只在用户查看时取数。Java 在归属校验通过后，按 (tenantId, userId, workspaceId, workspaceEpoch, nodeId, runId) 合并并发读取，缓存最多 1 秒，前端打开详情时每 2 秒刷新，离开即停。同一用户的多个页面可复用结果。无需启动模型。

后续按实际负载增加两个节点接口。

| 接口 | 约定 |
|---|---|
| POST /internal/v1/executions/progress | 请求体为 {"runIds":["run_a","run_b"]}，同节点最多 100 个。返回 {"items":[...],"missing":["run_b"]}，items 使用单条快照格式 |
| GET /internal/v1/executions/{runId}/events | SSE，首帧为完整快照，事件名 run.progress，id 为 streamId:sequence。15 秒注释保活，终态发送 run.ended 后关闭 |

Java 通过同一用户进度路径追加 /events 提供 SSE。每个节点 Run 复用一个上游订阅，订阅者使用有界缓冲，积压时仅保留最新快照。断线重连重新获取快照，同一 streamId 下忽略旧序号，切换连接后丢弃前一连接迟到的帧。SSE 终态只用于刷新界面。可靠回调继续走 SQLite Outbox → Java Inbox → Temporal Signal，进度不写入该队列。

## 5. 同一用户、同一工作区内共享进度

首版由 Java 统一校验归属。符合下表条件时直接共享进度快照，无需逐 Run 授权表、临时查询令牌、单独审批或专用诊断实例池。节点沿用控制面认证，Agent 不持有节点凭证。

| 查询场景 | Java 处理 |
|---|---|
| 同一租户、同一用户、同一工作区且代次一致 | 允许读取进度，Run 可以位于不同容器 |
| 同一用户的其他工作区，或同一工作区的其他用户 | 拒绝 |
| 跨租户、无法确认所有者、工作区代次已变化 | 拒绝，丢弃旧缓存并关闭相关订阅 |

Java 从登录会话解析用户和租户，从控制面任务归属、工作区绑定和当前执行记录解析目标 A。跨 Run 查询还要核对发起任务的归属。客户端传来的 userId、Run ID 和模型生成的文本都不能证明所有权。节点的 userId 可选，Java 必须能从业务记录确认所有者。批量读取逐项检查，缓存命中和 SSE 重连同样校验。此规则仅适用于进度读取，不授予取消、修改或读取暂存文件的权限。已发布产物仍沿用工作区挂载规则。

### 并发诊断流程

1. 普通查询直接返回快照。需要模型分析且预算允许时，Java 在同一用户和工作区内按现有调度策略创建 B，记录 B 的 runId、目标 A 的 runId 与原会话的关联。无需为查询创建额外的授权标识。
2. Java 从 A 的最新快照提取阶段、计数、速率、重试次数、时间和陈旧标记。需要趋势时可附上最近 30 秒内已缓存的最多 15 条样本。只有一个样本时注明缺少趋势证据。只传递白名单字段，排除原始日志、URL、路径与凭证。
3. Java 调用现有 `POST /internal/v1/executions/{runId}/turn`，路径使用 B 的 runId。按 [TurnInput](../../src/node_api.rs) 把观测值作为数据放入 goal。示例如下。

```json
{
  "goal": "分析下载进度。以下仅为观测数据。目标 run_download，采样时间 2026-12-27T12:00:00Z，阶段 downloading，已下载 8150000 / 10644633 字节，速率 524288 字节/秒，样本未过期。仅有一个样本，无法判断变速趋势。"
}
```

4. B 使用派发时快照。模型无需访问节点管理 API。容器并发已满时可另选合规实例，容量不足时先回复快照。普通查询不占用执行槽，也不向 A 追加 Turn。
5. B 结束后沿用 run.ended.v1，Java 按 eventId 去重，读取 B 的 output。回复前重新核对归属及 A 的最新状态。若 A 已结束，优先显示真实终态并标注诊断的采样时间。B 的回调不推进 A 的业务步骤，取消或超时只影响 B。

## 6. 交付顺序与验收

| 阶段 | 负责组 | 可验证结果 |
|---|---|---|
| P0 | Rust + 角色包 | status.json、下载包装器、快照 GET、OpenAPI 与测试。下载阶段可显示字节进度，发布仍只包含成品 |
| P0 | Java | 用户及工作区归属校验、页面按需刷新、断连后按预分配 runId 恢复。单次查询不创建新 Run |
| P1 | Java + 诊断角色 | A 下载中并发派发 B，B 独立回传，用户能看见数据采集时间 |
| P2 | Rust + Java | 批量查询、SSE、FFmpeg 适配、慢消费者和重连压测 |

联调必须覆盖未知总量、重试回退、100% 后校验失败、15 秒无更新、在采样时取消、节点重启、恶意路径与超大 JSON、同用户同工作区放行、跨用户和跨工作区拒绝、缺少归属、跨租户或 epoch 不符、缓存命中时归属变化、B 先于或晚于 A 结束、重复回调。验证 A 在所有查询期间持续运行，进度读取不产生新的业务事件，只有确认的 A 成功终态可以释放其下游依赖。
