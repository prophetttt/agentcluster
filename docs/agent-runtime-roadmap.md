# 多用户网络、实例调度与任务执行路线图

> 历史设计。文中的节点模型、会话、引擎及凭证注入方式已停用。当前边界见 [ADR 0017](adr/0017-stateless-execution-environments.md) 和 Java / PydanticAI 控制面。

目标见 [ADR 0007](adr/0007-user-networks-and-scale-out.md)。0011 已实现部分单机能力，未勾选条目仍有待实施或验收内容。表名、接口名和参数示例是实现建议。

## 当前调用链

| 阶段 | 现有入口与行为 | 边界 |
|---|---|---|
| 导入 | [pack](../src/blueprint/pack.rs) 收集文本，[preview](../src/blueprint/mod.rs) 静态解析、补默认值并校验 | 预览成功不保证 Nix 构建通过 |
| 保存 | [控制面](../src/control.rs) 的 POST `/api/v1/agent-blueprints` 保存包、设置、Source 和资产需求 | 保存时不启动容器，也不授权资产 |
| 申请 | POST `/api/v1/runs` 接收 userAgentId（安装 ID）、userId、taskId、ttlSeconds 和可选 projectId。[scheduler](../src/scheduler.rs) 检查来源、重复任务和容量 | 可选 projectId 校验个人空间。事务内预留单实例单 Run，忙时扩容，达到上限返回 409，尚未排队 |
| 构建 | [宿主驱动](../src/instance_runtime.rs) 生成 flake，调用 nix build，[mkAgent](../nix/mk-agent.nix) 组合引擎、软件、Skill 和清单 | 缓存键包含包文件、生成的 flake 和实际构建配置。首次构建期间 HTTP 请求等待 |
| 启动 | nixos-container 接入全局 AGENTCLUSTER_BRIDGE，设置 CPU、内存、PID 限制，检查 systemd 单元 | running 仅表示容器启动。提交 turn 后按需启动 Codex |
| 凭证 | 每个 Run 的明文写入容器 /run/agentcluster/runs/&lt;runId&gt;.token，SQLite 只保存哈希、归属和交付状态 | 交付后才能认证。撤销和过期触发文件清理，不代表进程已经退出 |
| 执行 | [ExecutionAdapter](../src/executor_adapter.rs) 定义提交、事件、结果和停止接口 | [宿主适配器](../src/codex.rs) 通过 Unix Socket 执行单轮任务，独立于 MemoryExecutor |
| 模型 | [Gateway](../src/model_gateway.rs) 校验凭证，转发 Chat Completions 或 Responses 并记录供应商报告的用量 | [NixOS 全链路测试](../tests/nixos_codex_smoke.sh) 待实机验收 |

旧基线 `6430bcd` 实测中，导入测试包返回 201，给 Run 请求加入 goal 返回 422。在 macOS 上合法请求进入启动阶段后返回 503，实例标记 failed，凭证数为零。[现有 smoke](../tests/nixos_instance_smoke.sh) 使用 [pkgs.hello](../tests/nix/runtime/agent.nix)，只检查容器、凭证文件及撤销请求，没有执行 hello。新版凭证交付仍需在 NixOS 验证。

## 目标流程

1. 可信服务根据会话确定用户、项目和可用蓝图。Scheduler AI 提交目标、Agent 和输入产物引用。Rust 校验权限及幂等键，持久化 Task 后返回 202 和 taskId。
2. 调度器从队列取任务，在 SQLite 事务内预留配额、实例和 Run。事务外执行网络与容器操作。记录每步结果，失败可重试或释放预留。
3. 复用同用户兼容的空闲实例，或预留监听端口并启动容器。核对用户网络命名空间后交付 Run 凭证。
4. 宿主 Rust 通过容器内 systemd 启动 Codex App Server，完成握手后下发指令。Codex 使用当前 Run 凭证访问容器可达的 Gateway。模型请求按用户、Agent、实例、Task、Run 归属。
5. 宿主适配器按序回传事件、结果和产物引用。Rust 校验当前 Run 身份与执行代次，持久化终态，通知 Scheduler AI。迟到的旧 Run 结果不得覆盖重试结果。
6. 停止残余进程，撤销凭证，清理文件、资产授权和会话，确认无在途工作后释放实例。清理失败时隔离或销毁实例。销毁实例前撤销预览并排空连接，确认后才允许复用地址。

## 分阶段实施与验收

### P0.0 契约、身份与任务模型（前端开工前）

后端为唯一事实来源，现有 `frontend/` 不作约束。设计见 [ADR 0010](adr/0010-identity-and-user-model.md)、[ADR 0011](adr/0011-task-model-and-async-dispatch.md)、[ADR 0012](adr/0012-api-contract.md) 与 [API v1 清单](api-v1.md)。

- [ ] 接入 utoipa，生成 `docs/api/openapi.json`，CI 比对。统一 problem+json 错误、RFC 3339 时间、游标分页。
- [ ] 账户迁移：users 扩展、user_identities、tenant_members、service_principals、audit_log、account_outbox。删除隐式建用户，废弃 `X-Agentcluster-User` 和缺省 `admin`。
- [ ] 内部访问令牌校验与 `/me`、`/admin`、`/agent/v1` 分层；引导令牌仅映射 bootstrap 主体。
- [ ] 任务迁移：tasks 扩展、task_dependencies、task_results、task_events，task_runs 增加 task_id、outcome、failure_code。
- [ ] 异步派发循环替代同步 POST /runs，容量不足转排队，自动下发首个回合，结果写回校验代次。
- [ ] 修正已知数据层问题：实例上限改按安装计数，宿主总容量单独配置；为 `llm_requests(instance_id) WHERE status IN ('admitted','queued','running')` 和 `task_runs(instance_id, ended_at)` 建索引；删除 Source 时检查安装覆盖与快照引用；对外改用 blueprintKey 等不复用的标识。
- [ ] 更新 `tests/nixos_instance_smoke.sh` 与 `tests/nixos_codex_smoke.sh`（仍使用 blueprintId 请求 Run 和 settings，已与 0018 不一致）。

**验收**　OpenAPI 文件由代码生成且 CI 无漂移。陌生用户 ID 请求返回 404 而不建租户。停用用户后 5 分钟内其令牌失效、未结束 Run 凭证被撤销。容量耗尽时提交任务返回 202 并排队，容量释放后自动派发。旧 Run 迟到结果返回 409 `stale_run`。注销用户后其容器、端口与 IP 被释放，宿主工作区目录被删除，重复执行清理任务结果不变，用量与审计记录仍可按 user_id 查询。

### P0.1 建立任务和实例约束

- [x] 0011 迁移建立个人租户、默认空间、项目归属、用户 Agent、不可变蓝图版本、任务标识与执行代次。升级和旧项目分配见 [README](../README.md)。
- [x] 在预留事务内固定实例和版本，唯一索引约束并发。启动按 run_id 查询，凭证过期不会释放执行中的 Run。本机按服务角色独占恢复权限。
- [ ] 在真实执行器开始前调用 mark_executing，确认进程退出后调用 stopped_after_exit。补齐进程对账和多节点所有权交接。现有 leased 状态仅表示交付授权。

- [ ] 新增 SQLite 迁移，并在 [迁移模块](../src/migrations.rs) 注册。以下是最小数据模型，沿用已有蓝图、凭证、资产和用量表。

| 表 | 关键字段和约束 |
|---|---|
| tenant_ingress | 预览域名后缀、可选专属入口 IP，按租户管理 |
| tenant_networks、instance_ports | 用户独占 IPv4，实例按用户、协议和端口预留监听地址 |
| preview_routes | 活跃域名唯一，绑定已授权实例、项目及已声明端口 |
| tasks | 见 [ADR 0011](adr/0011-task-model-and-async-dispatch.md)：tenant_id、project_id、installation_id、goal、完成条件、输入引用、状态、幂等键。按租户和幂等键去重 |
| task_runs | task_id、instance_id、执行代次、状态、心跳、开始和结束时间、失败原因。每次重试新建 Run |
| task_events | run_id、sequence、事件类型、内容。按 Run 和序号唯一，支持断线续读 |
| task_artifacts | task_id、run_id、产物引用、版本、访问范围 |
| agent_credentials | 复用 run_id，关联真实 Run。凭证续期不新增执行记录 |

- [ ] 区分 Task、Run、Instance 三套状态。用部分唯一索引防止同一实例或同一任务同时存在多个未结束 Run，覆盖预留、启动、执行和停止阶段。当前 active_runs 已改为读取 task_runs，仍需验证真实执行进程。
- [ ] 统一 scheduler::prepare 和 start 的实例选择。后者按已预留的实例 ID 提交，避免重新查询池时选中别的容器。将单实例并发固定为 1，同步更新前端、默认值和已有策略。升级前排空旧 Run，无法可靠归属的旧实例不进入新池。
- [ ] 支持 scale-out 和 queue。配置宿主总容量、每用户容量、每用户每种 Agent 容量和构建并发上限。排队任务不提前占用凭证。复用需匹配用户、项目、蓝图版本与资源权限。

**验收**　并发提交相同幂等键只生成一个 Task。不同任务在扩容模式且容量充足时启动两个实例，串行模式下第二个等待。配额耗尽时不超配。切换策略不抢占正在执行的任务。凭证过期不能自动释放仍有进程的实例。

### P0.2 用户网络与声明端口

- [ ] 在 NixOS 核对同用户容器 Leader 的网络命名空间相同，不同用户的命名空间不同。验证重启、回收和地址池耗尽。
- [ ] 开放流量前验证桥层过滤、地址防冒用、宿主转发与管理端口限制。覆盖 IPv4、ARP 和 IPv6，验证 Gateway 只认有效 Run 凭证。
- [ ] 为授权服务登记完整预览域名，验证 NGINX 配置并发布。拒绝未知 Host、无权用户、过期租约和任意上游。撤销路由、排空旧连接后才可复用 IP。

**验收**　Alice 的两个容器分别监听 TCP 8080 和 8081。重复预留 TCP 8080 返回 409。Bob 可独立使用 TCP 8080。销毁 Alice 的第一个容器后，第二个仍可用。

### P0.2a 多租户 Workspace 与挂载

- [x] [用户部署与实例替换](adr/0009-user-deployment-settings.md) 已接入配置快照、按用户挂载本地工作目录、版本失效与回收通知。
- [ ] 在 NixOS 验证用户环境文件、工作区挂载和改端口后的容器替换。

- [ ] 按 [ADR 0008](adr/0008-tenant-workspaces.md) 建立个人租户、默认空间、项目归属、存储绑定、版本与 Run 授权。迁移旧项目，归属不明时禁止访问。验证并发初始化只生成一个默认空间。
- [ ] 实现 PrepareView、Publish、RevokeView 和 Reconcile。首次派发和复用均按 Run 挂载授权视图，清理失败阻止复用。配置租户容量与文件数限制。
- [ ] 验证 Alice 与 Bob 使用同名项目，互换项目 ID、版本、授权句柄均被拒绝。覆盖越界路径、链接、只读写入、超额写入及实例复用后残留文件。
- [ ] 两个 Run 从同版本提交，恰好一个成功，另一个可取回候选。网页编辑同时提交也不能覆盖。覆盖取消后迟到提交、重复发布、发布前后崩溃恢复和重启对账。

**验收**　NixOS 上两个租户并行运行，同租户可按权限读取明确版本，跨租户不可见。销毁全部容器后重新派发，已发布内容仍在，旧授权失效。

### P0.3 跑通真实任务

- [ ] 在 NixOS 验证按需 systemd 服务的挂载依赖、Unix Socket 握手、真实任务结果和进程组清理。
- [ ] 先执行蓝图指定的 hello，采集真实标准输出、退出码和事件。实现取消、超时、心跳丢失和重启恢复。重启后无法确认进程已停止时禁止重复派发。
- [ ] 接入测试模型上游，验证容器内凭证、Gateway 认证及用量归属，再接 Codex App Server。长任务需在有效期内续签或明确终止。避免将凭证写进 Nix Store、命令参数、事件或日志。
- [ ] 提供受限工具 list_agents、submit_task、get_task、get_task_events、get_task_result、cancel_task。所有查询和取消操作检查任务归属。管理员接口仅供可信服务使用。

**验收**　Scheduler AI 提交任务后能读取真实 hello 输出。再用两个并发 Run 请求测试上游，核对各自的模型用量、撤销后拒绝访问、缺失 usage 保持未知。取消任务后进程退出，重试可获得新 Run，旧结果不会覆盖新结果。

### P1 构建、资源与开发体验

- [ ] 分离构建输入、实例配置和 Run 参数。缓存键覆盖模板版本、目标系统、锁定依赖和实际进入系统产物的配置。仅修改调度配额或模型绑定时避免重建。并发构建相同产物时合并请求。
- [ ] 验证只读根目录、工作区持久化、挂载、密钥和数据库授权。暂不支持的设置应在部署前明确拒绝。用户内部 DNS 与 NGINX 预览按实例注册，回收时移除，防止地址复用导致旧链接访问新实例。
- [ ] 记录排队、构建、容器启动、Runtime 就绪、执行与回收各阶段耗时和失败原因。提供按用户和任务查询的诊断信息，避免只返回空的 503。

### P2 存储优化与独立部署

- [ ] 对比普通副本、写时复制与只读挂载的启动耗时、磁盘增量和内存峰值。按冲突率决定是否引入目录租约和三方合并。
- [ ] 先用替代驱动验证调度器无需宿主路径。再验证跨节点迁移、旧节点提交被拒绝、撤销超时阻止重派，以及独立服务重复接收发布请求时结果一致。

## NixOS 容量验证

以一万个已分配地址的用户、1000 个活跃用户、每人三个活动容器为例。需要一座网桥、1000 个网络命名空间、1000 对 veth、3000 个容器和一万个保留地址。实际内存需测量。

1. 在独立测试机记录内核、硬件、宿主网络配置和空载基线。先跑现有 smoke，再执行新增的真实任务验收。
2. 在同一座网桥上分批创建 100、500、1000 个用户网络命名空间和对应的 veth，再逐步加入空闲容器、真实 Codex 和编译任务。区分冷构建与缓存命中，记录每个阶段相对上一阶段的增量。
3. 记录可用内存、内核 Slab、容器 cgroup 内存、CPU、压力指标、邻居表、连接跟踪、丢包及创建和销毁耗时的 P50/P95/P99。可用 ip -s link、bridge link、/proc/meminfo、/proc/pressure 和 systemd-cgtop 采样。
4. 测试突发创建、批量回收、控制面重启和反复复用 IP。每轮核对残留设备、规则、进程、凭证和数据库预留。出现隔离失效、OOM 或宿主管理失联迹象时停止加压。
5. 根据目标延迟、内存余量和错误率确定宿主配额与空闲时间。同时记录共享网桥的广播量、转发表和地址池使用率。尚无实测单机容量结论。
