# Agent 部署配置与运行边界

[项目设计](project-design.md)定义组件职责，[ADR 0007](adr/0007-user-networks-and-scale-out.md)确定用户网络和实例分配策略。配置项及导入格式见[Agent 包分发](distribution.md)。

## 当前管理入口

NGINX 提供网页，Rust 控制面校验管理员身份并将配置写入 SQLite。当前管理接口尚未按终端用户过滤可用蓝图，不能直接作为用户授权依据。

| 操作 | 控制面路径 | 生效时机 |
| --- | --- | --- |
| 预览包 | POST `/api/v1/agent-blueprints/preview` | 静态解析，不创建实例 |
| 导入定义 | POST `/api/v1/agent-blueprints` | 保存包、部署设置和资产需求 |
| 修改设置 | PUT `/api/v1/agent-blueprints/{id}` | 准备中或有活动 Run 时拒绝，更新后退役空闲实例 |
| 管理来源与资产 | `/api/v1/llm-sources`、`/api/v1/assets` | 绑定来源，登记资产引用，授权另行处理 |
| 申请 Run | POST `/api/v1/runs` | 构建或复用容器，交付凭证，返回元数据 |
| Codex 指令 | POST / GET `/api/v1/runs/{id}/turn` | 提交指令并查询单轮结果 |

当前驱动使用宿主指定的全局网桥。现有 Run 接口没有任务目标字段，容器服务启动不代表引擎就绪。配置可保存的范围大于驱动可执行的范围，部署前应按驱动能力检查。

## 目标部署模型

- 用户身份来自可信会话。按用户、项目和授权筛选蓝图，校验每次读取、修改、派发和结果访问。
- 宿主共用一座网桥。每个用户有一个私有 IPv4，同用户的容器共用网络命名空间、localhost 和一对 veth。Agent 在 agent.nix 中声明监听端口，同一用户不能同时重复占用相同协议和端口。跨用户共享实例已废弃。
- 每实例同时只执行一个 Run。空闲实例仅在用户、项目、版本和权限均兼容时复用。忙时按配额扩容或排队。回收前撤销预览路由和授权，排空连接后释放实例地址。
- 每个 Run 使用独立[模型网关凭证](llm-stream-distribution.md)。配置导出只保留符号引用，不包含凭证、会话和工作数据。

## 运行时待落实的约束

### 文件系统

默认 rootfs 来自版本化构建产物，workspace 与 home 独立持久化。配置表达：rootfs 只读/可写 overlay、workspace 保留策略、托管卷、显式目录挂载及 ro/rw 模式。部分 backend 的不可变 rootfs 是能力选项，不是统一强行实现。

网页选择已登记的宿主目录引用，例如 `projects`，再选择子目录；运行时解析到绝对路径。导入文件不能通过 `../../` 或 symlink 绕过目录边界，也不能自动申请 `/`、`/etc`、宿主 Nix daemon socket 等特权挂载。预检显示解析后的源路径、目标路径、模式与文件属主映射。容器 UID 映射和 VM 文件共享的读写能力由 driver 校验。

删除实例默认保留 workspace/home/登录卷；删除数据需单独选择明确资源并再次操作。删除 Agent 配置不删除共享 Nix store 路径。快照/备份属于数据操作，配置导出不包含磁盘和工作目录。

### 环境变量

普通环境以键值保存，敏感值用 secretRef。例：`GIT_AUTHOR_NAME`、`GIT_AUTHOR_EMAIL` 属于普通配置；GitHub 的 `GH_TOKEN`/`GITHUB_TOKEN` 引用 secret。创建进程/guest session 时按实例注入，不修改宿主的全局环境或 Git 配置，不在命令行、作业事件及导出文件回显密钥。

环境修改默认下一次启动生效；网页提示需重启，而不是声称正在运行的进程已读取新环境。原生 CLI 登录也可使用单独凭证卷，导入后重新绑定或登录。UI 区分“secret 已绑定”和“GitHub 操作已验证”，不能通过 env 存在推断访问成功。

VM 通过已登记 guest agent 注入环境和启动进程，不能把 NixOS systemd 的 EnvironmentFile 硬套到 Windows。受控的 guest bootstrap 是驱动协议的一部分。

具体实施和验收以[执行路线图](agent-runtime-roadmap.md)为准。
