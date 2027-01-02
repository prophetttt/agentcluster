# 专业 Agent 执行适配契约

> 历史设计。文中的节点模型、会话、引擎及凭证注入方式已停用。当前边界见 [ADR 0017](adr/0017-stateless-execution-environments.md) 和 Java / PydanticAI 控制面。

工单 04 先定义 `ExecutionAdapter` 的提交任务、按游标读取事件、读取结果、停止和恢复接口。每次执行使用独立 `run_id`。能力声明明确报告会话恢复、MCP 调用和动态模型绑定是否受支持。

目前仓库中没有使用者定制的 Codex fork 可执行文件或协议。`MemoryExecutor` 是受控替身，可以模拟工具请求与返回、结果提交和停止，并始终声明不支持真实 MCP、会话恢复和模型热切换。模拟事件不证明外部工具真的执行过。

接入真实 fork 后，需使用实际进程和 MCP 服务验收任务提交、工具结果、事件顺序、取消进程、重启续接、模型切换及崩溃后结果读取。只有通过这些验收，才可将对应能力声明改为支持。通用 MemoryExecutor 不用于生产请求。当前 HTTP 接口通过[宿主适配器](../src/codex.rs)控制原生 Codex App Server，支持单轮指令和最终结果。
