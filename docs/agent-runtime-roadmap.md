# 多用户网络、实例调度与任务执行路线图

目标见 [ADR 0007](adr/0007-user-networks-and-scale-out.md)。代码基线为 `6430bcd`。以下勾选项均为待实施或待验收工作。表名、接口名和参数示例是实现建议。

## 当前调用链

| 阶段 | 现有入口与行为 | 边界 |
|---|---|---|
| 导入 | [pack](../src/blueprint/pack.rs) 收集文本，[preview](../src/blueprint/mod.rs) 静态解析、补默认值并校验 | 预览成功不保证 Nix 构建通过 |
| 保存 | [控制面](../src/control.rs) 的 POST `/api/v1/agent-blueprints` 保存包、设置、Source 和资产需求 | 保存时不启动容器，也不授权资产 |
| 申请 | POST `/api/v1/runs` 接收 blueprintId、userId、taskId、ttlSeconds。[scheduler](../src/scheduler.rs) 检查来源、重复任务和容量 | 默认 per-user、每实例 3 个活动 Run。相同池已有实例时不会按方案 B 扩容 |
| 构建 | [宿主驱动](../src/instance_runtime.rs) 生成 flake，调用 nix build，[mkAgent](../nix/mk-agent.nix) 组合引擎、软件、Skill 和清单 | 缓存键包含整份 settings。首次构建期间 HTTP 请求等待 |
| 启动 | nixos-container 接入全局 AGENTCLUSTER_BRIDGE，设置 CPU、内存、PID 限制，检查 systemd 单元 | running 仅表示容器启动。当前没有启动任务循环 |
| 凭证 | 每个 Run 的明文写入容器 /run/agentcluster/runs/&lt;runId&gt;.token，SQLite 只保存哈希、归属和交付状态 | 交付后才能认证。撤销和过期触发文件清理，不代表进程已经退出 |
| 执行 | [ExecutionAdapter](../src/executor_adapter.rs) 定义提交、事件、结果和停止接口 | 只有 MemoryExecutor，控制面尚未调用真实执行器 |
| 模型 | [Gateway](../src/model_gateway.rs) 校验凭证，转发 Chat Completions 并记录供应商报告的用量 | 尚未打通容器内 Codex 到 Gateway 的完整请求 |

基线实测中，导入测试包返回 201，给 Run 请求加入 goal 返回 422。在 macOS 上合法请求进入启动阶段后返回 503，实例标记 failed，凭证数为零。[现有 smoke](../tests/nixos_instance_smoke.sh) 使用 [pkgs.hello](../tests/nix/runtime/agent.nix)，只检查容器、凭证文件及撤销请求，没有执行 hello。新版凭证交付仍需在 NixOS 验证。

## 目标流程

1. 可信服务根据会话确定用户、项目和可用蓝图。Scheduler AI 提交目标、Agent 和输入产物引用。Rust 校验权限及幂等键，持久化 Task 后返回 202 和 taskId。
2. 调度器从队列取任务，在 SQLite 事务内预留用户网络、配额、实例和 Run。事务外执行网络与容器操作。记录每步结果，失败可重试或释放预留。
3. 首次使用时创建用户网桥。复用兼容的空闲实例，或启动新容器。等待容器内 Rust Runtime 报告就绪，再交付 Run 凭证和任务输入。
4. Runtime 在独立工作副本启动一个执行进程。Codex 使用当前 Run 凭证访问容器可达的 Gateway。模型请求按用户、Agent、实例、Task、Run 归属。
5. Runtime 按序回传事件、结果和产物引用。Rust 校验当前 Run 身份与执行代次，持久化终态，通知 Scheduler AI。迟到的旧 Run 结果不得覆盖重试结果。
6. 停止残余进程，撤销凭证，清理文件、资产授权和会话，确认无在途工作后释放实例。清理失败时隔离或销毁实例。最后一个实例销毁后才开始网络回收倒计时。

## 分阶段实施与验收

### P0.1 建立任务和实例约束

- [ ] 新增 SQLite 迁移，并在 [GatewayStore](../src/gateway_store.rs) 注册。以下是最小数据模型，沿用已有蓝图、凭证、资产和用量表。

| 表 | 关键字段和约束 |
|---|---|
| user_networks | user_id、bridge_name、subnet、gateway_ip、state、idle_since。每用户至多一个未释放网络，网桥名唯一，地址池分配保证子网不重叠 |
| agent_instances | 增加 user_id、network_id、ip_address、构建版本、就绪状态。校验网络所有者，未释放地址在同一网络内唯一 |
| tasks | user_id、project_id、blueprint_id、goal、输入引用、状态、幂等键。按用户和幂等键去重 |
| task_runs | task_id、instance_id、执行代次、状态、心跳、开始和结束时间、失败原因。每次重试新建 Run |
| task_events | run_id、sequence、事件类型、内容。按 Run 和序号唯一，支持断线续读 |
| task_artifacts | task_id、run_id、产物引用、版本、访问范围 |
| agent_credentials | 复用 run_id，关联真实 Run。凭证续期不新增执行记录 |

- [ ] 区分 Task、Run、Instance 三套状态。用部分唯一索引防止同一实例或同一任务同时存在多个未结束 Run，覆盖预留、启动、执行和停止阶段。替换依赖 active_runs 凭证视图的容量及回收判断。
- [ ] 统一 scheduler::prepare 和 start 的实例选择。后者按已预留的实例 ID 提交，避免重新查询池时选中别的容器。将单实例并发固定为 1，同步更新前端、默认值和已有策略。升级前排空旧 Run，无法可靠归属的旧实例不进入新池。
- [ ] 支持 scale-out 和 queue。配置宿主总容量、每用户容量、每用户每种 Agent 容量和构建并发上限。排队任务不提前占用凭证。复用需匹配用户、项目、蓝图版本与资源权限。

**验收**　并发提交相同幂等键只生成一个 Task。不同任务在方案 B 且容量充足时启动两个实例，方案 A 下第二个等待。配额耗尽时不超配。切换策略不抢占正在执行的任务。凭证过期不能自动释放仍有进程的实例。

### P0.2 按用户管理 Bridge

- [ ] 新增宿主网络管理模块，负责分配、接入、解绑、回收及重启对账。替换驱动读取全局网桥名的逻辑。使用内部短 ID 命名网桥，避免直接使用用户名。
- [ ] 从与宿主 LAN、VPN 和其他容器不重叠的地址池分配子网。明确采用静态地址或受控 DHCP，保证数据库与实际接口地址一致。并发首次申请只能创建一个网络。
- [ ] 在开放流量前装好防火墙规则。允许同用户内网通信和指定 Gateway 服务，禁止跨用户转发及访问宿主管理端口。按策略启用 NAT，IPv6 同步隔离或显式禁用。
- [ ] 回收前再次确认不存在实例、预留、挂接端口和待处理操作。撤销代理、DNS 和防火墙配置后释放地址。服务重启时核对数据库和宿主实际设备，只清理由本项目管理的资源。

**验收**　按 ADR 示例启动四个容器。四个服务各自监听 5173，同用户能访问预期内容，不同用户经宿主转发也无法互访。销毁单个实例不影响同用户其他实例。最后一个实例离开后可回收，回收期间的新请求不会误删网络。

### P0.3 跑通真实任务

- [ ] 在生成的 NixOS 模块中以 agent 用户启动 Rust Runtime，接入 [执行器契约](executor-adapter-contract.md)。区分容器 running、Runtime ready 和 Run executing。只有 Runtime 握手并确认能力后才能派发任务。
- [ ] 先执行蓝图指定的 hello，采集真实标准输出、退出码和事件。实现取消、超时、心跳丢失和重启恢复。重启后无法确认进程已停止时禁止重复派发。
- [ ] 接入测试模型上游，验证容器内凭证、Gateway 认证及用量归属，再接 Codex App Server。长任务需在有效期内续签或明确终止。避免将凭证写进 Nix Store、命令参数、事件或日志。
- [ ] 提供受限工具 list_agents、submit_task、get_task、get_task_events、get_task_result、cancel_task。所有查询和取消操作检查任务归属。管理员接口仅供可信服务使用。

**验收**　Scheduler AI 提交任务后能读取真实 hello 输出。再用两个并发 Run 请求测试上游，核对各自的模型用量、撤销后拒绝访问、缺失 usage 保持未知。取消任务后进程退出，重试可获得新 Run，旧结果不会覆盖新结果。

### P1 构建、资源与开发体验

- [ ] 分离构建输入、实例配置和 Run 参数。缓存键覆盖模板版本、目标系统、锁定依赖和实际进入系统产物的配置。仅修改调度配额或模型绑定时避免重建。并发构建相同产物时合并请求。
- [ ] 验证只读根目录、工作区持久化、挂载、密钥和数据库授权。暂不支持的设置应在部署前明确拒绝。用户内部 DNS 与 NGINX 预览按实例注册，回收时移除，防止地址复用导致旧链接访问新实例。
- [ ] 记录排队、构建、容器启动、Runtime 就绪、执行与回收各阶段耗时和失败原因。提供按用户和任务查询的诊断信息，避免只返回空的 503。

## NixOS 容量验证

1000 个注册用户不等于 1000 个活跃网络。如果同时保留 1000 个用户网络、每人 3 个容器，则有 1000 个 Bridge、3000 对 veth。宿主侧约有 4000 个相关接口，另 3000 个端点位于容器内。当前 512 MiB 是单实例内存上限，不能据此推算实际常驻内存。

1. 在独立测试机记录内核、硬件、宿主网络配置和空载基线。先跑现有 smoke，再执行新增的真实任务验收。
2. 分别测试 100、500、1000 个空 Bridge，再逐步加入 veth、空闲容器、真实 Codex 和编译任务。区分冷构建与缓存命中，记录每个阶段相对上一阶段的增量。
3. 记录可用内存、内核 Slab、容器 cgroup 内存、CPU、压力指标、邻居表、连接跟踪、丢包及创建和销毁耗时的 P50/P95/P99。可用 ip -s link、bridge link、/proc/meminfo、/proc/pressure 和 systemd-cgtop 采样。
4. 测试突发创建、批量回收、控制面重启和反复复用 IP。每轮核对残留设备、规则、进程、凭证和数据库预留。出现隔离失效、OOM 或宿主管理失联迹象时停止加压。
5. 根据目标延迟、内存余量和错误率确定宿主配额与空闲时间。仅在证据表明 Bridge 管理成为瓶颈时评估 VLAN。尚无实测单机容量结论。
