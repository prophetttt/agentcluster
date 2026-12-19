# 动态 Agent 环境与网页配置

状态：更新后的目标设计，尚未实现。本文优先于旧方案中“每个 Agent 写入 NixOS services/containers 配置”和“默认独立桥网络”的建议。当前静态面板仍为只读；本文中的创建 API、实例管理器和 TUN 后端均为待实施能力。

## 1. 配置模型

以网页为管理入口，配置保存到 cluster SQLite；Nix 只提供可复现软件包、skill 和 NixOS rootfs。创建、修改、启动、停止、删除、导入和导出都走 Rust 管理 API，不需要修改 `/etc/nixos/configuration.nix` 或执行 `nixos-rebuild switch`。

宿主机只需安装控制进程、模型代理与后端所需能力。可以选择一次性的开机服务，但 Agent 列表、环境变量、网络、挂载和模型绑定不固化在 NixOS module 中。服务管理器的 transient unit 可以作为实现工具，属于运行期资源，不是每个 Agent 一段永久 NixOS 配置。

### Nix 初始化与网页管理的关系

允许 Nix 安装基础进程与可选的首次初始化清单，但不再通过 `containers.<name>` 永久管理这些动态 Agent。首次初始化使用和网页导入相同的 schema、校验与绑定解析，写入同一个 SQLite 配置库；每条 Agent 只有一个持久化配置来源。

初始化默认仅在空配置库中、用户显式选择时执行，记录 seed 的 digest、对象 ID 和导入结果；重复启动不重复导入。网页编辑或删除后，不从旧 seed 自动覆盖或复活实例。以后再次应用清单是一次显式导入：先预览 ID 冲突和差异，再按用户指定的创建/更新策略操作，不依赖名称猜测覆盖。

因此目标可以同时支持“Nix 安装/首次导入”和“网页运行期管理”，但不是两套并行拥有同一实例的配置系统。当前 `nix/module.nix` 仍为静态原型，bootstrap/seed 和 SQLite 导入都尚未实现；不能把本节目标理解为当前可用选项。

用户选择拆成独立维度，避免“装 Ubuntu 就必须使用某个模型或代理”：

| 配置组 | 选项 | 默认与语义 |
| --- | --- | --- |
| 模型调用 | `gateway` / `builtin` | gateway：调用 Rust 模型代理；builtin：Agent 自带模型客户端/登录流程，具体含义待用户确认 |
| 网络 | `host` / `tun` | 轻量 Linux 容器默认 host；TUN 为单实例网络出口隔离 |
| 操作系统与后端 | NixOS container、Ubuntu container、Ubuntu KVM、Windows VM、macOS runner/VM | UI 根据主机真实能力启用，不能显示成全都已支持 |
| 文件系统 | 托管 workspace、宿主目录挂载、持久卷、临时卷；只读/读写 | 默认每 Agent 一个托管 workspace 与独立 home |
| 环境变量 | 普通键值、secret 引用、配置组 | 只注入当前实例，启动前解析；不自动继承宿主机全部环境 |
| 软件/skill | Nix 包/Flake、固定 digest 镜像、工具/skill 包、guest 原生安装配置 | 按后端选择构建方案，Linux Nix 闭包不直接用于 Windows/macOS |

控制配置、模型网关配置与运行观测状态分开存储。持久化 desired spec，执行后记录 observed status、backend handle、config generation 和 artifact digest。

## 2. 控制面与运行期组件

```mermaid
flowchart TB
    UI[纯 HTML / CSS / JS 面板] --> API[Rust 管理 API]
    API --> V[配置校验 / 导入预览 / 能力检查]
    V --> DB[(SQLite: 配置 / 版本 / Jobs / 实例)]
    DB --> R[Reconciler 与有界作业队列]
    R --> B[普通权限构建器: Nix / 镜像准备]
    R --> H[受限本地运行时 helper]
    H --> N[NixOS nspawn 容器]
    H --> L[Ubuntu 容器]
    H --> K[Ubuntu / Windows KVM]
    R --> M[已登记 macOS runner]
    N --> G[Rust LLM 代理]
    L --> G
    N --> T[实例 TUN 出口，可选]
    L --> T
    T --> P[已配置代理服务器]
```

API 进程不直接拥有任意 root shell。普通构建使用 Nix daemon 和固定参数；需要 namespace、挂载、TUN、VM 的操作通过本地 Unix socket helper 完成。helper 校验对端身份、实例 ID、路径与资源额度，只接受声明式 `prepare/start/stop/inspect/delete` 操作，不接受浏览器传来的任意 shell 命令。

后端接口建议：`capabilities()`、`validate(spec)`、`prepare(resolvedSpec)`、`start(handle)`、`inspect(handle)`、`stop(handle)`、`delete(handle, retention)`。后端拥有其 namespace、端口、卷和虚拟机句柄，所有资源带稳定 instance_id。Web 服务重启后通过句柄与实际运行环境对账，不将仍在运行的 Agent 重复创建。

浏览器控制台会获得宿主挂载、环境注入和实例创建能力；已有 `0.0.0.0:8080` 只读界面继续保留。启用写操作前增加管理身份、Host/Origin 校验和同源请求约束；Agent ID 只用于归属，不能拿来授权创建容器。不把无认证本地用量查看模式直接扩展成局域网 root 控制入口。

## 3. HOST 网络优先

### 3.1 Linux 轻量容器

NixOS/systemd-nspawn 容器共享宿主网络 namespace，明确配置 `Private=no`、关闭 veth/独立网络；driver 使用自有 transient 启动参数，避免默认模板的 --network-veth 等参数覆盖该选择。HOST 下复用宿主协议栈、路由与 DNS，不建立逐实例 NAT/bridge。

模型代理可监听宿主 `127.0.0.1:8787`，HOST 容器可直接调用。worker 的本地 HTTP 端口由 cluster 原子分配并登记，不能每个实例都占用 8081。优先支持 Unix socket；HTTP 兼容时由 helper/driver 预绑定或检测端口冲突后重分配，不向网页声称“数据库分配成功就一定已经监听成功”。仅本地使用的 worker 绑定 loopback。

HOST 容器能访问其他宿主 loopback 服务，端口也会冲突；网络命名空间隔离不是该模式提供的能力。禁止 Agent 运行时自行改动宿主路由和防火墙。

### 3.2 TUN 网络

为每个 TUN Agent 建独立 network namespace，在该 namespace 内启动代理适配器，创建 TUN、设置路由、DNS、IPv4/IPv6 策略。TUN 需要真实代理出口配置；仅创建 `/dev/net/tun` 不会自动具备网络访问能力。代理适配器是出网程序，与 Rust LLM 协议代理是两个组件。

namespace 通过最小 veth 或专用出口接入宿主；为代理服务器自身、实例管理通道与本地模型代理入口设置明确路由，避免 TUN 递归代理自身。namespace 内的 `127.0.0.1` 不等于宿主地址，必须由 driver 注入可达的 gateway endpoint；必要时在该专用链路地址上提供模型入口，并按接口限制访问。

代理握手、DNS 和出口探测通过后才将实例标为网络就绪。探测目标由用户配置，不以 ping 成功代替模型/工具连通性。代理失败默认停止该实例的业务出网，保留管理通道；配置页面明确展示 DNS、UDP、IPv6 是否由适配器支持，避免无声绕过代理。

`host` 与 `tun` 是实例的互斥网络模式。选择 tun 后允许只对该实例创建 namespace，但绝不在共享 HOST namespace 中创建全局 TUN、改默认路由，以免影响其他 Agent 与宿主。

### 3.3 VM 与远端 runner

KVM guest 有独立内核，不能像 Linux 容器一样复用宿主 network namespace。UI 的 HOST 选项对这些后端禁用并解释原因；可增加“宿主出口”的 bridge/NAT 选项，但实际网络模式必须显示为 `guest`，不能伪装成 host。

VM 的 TUN 可由 guest 内代理实现，或由宿主每 VM 的专属出口 namespace 实现，能力由 driver 返回。macOS 远端 runner 的 host 指该 runner 所在机器，不能声称共享当前 NixOS 机器协议栈。

## 4. 模型 API 两种模式

### 4.1 LLM API：Rust 模型代理

```text
Agent 的平台客户端 → Rust LLM 代理 → 供应商
```

网页选择已登记 provider profile、原生协议和模型别名。供应商 key 仅在代理侧解析。Agent runtime 注入 Agent/Instance/Run/Task 上下文，沿用 [LLM 流分发设计](llm-stream-distribution.md) 的 request/attempt、背压、取消与用量规则。

本次偏好明确将 Rust 代理作为产品目标；旧文档“可优先复用独立 Go 网关”降为可选兼容路径，不再作为默认实现。多平台仍通过原生适配器接入，不能强迫所有调用转为 Chat Completions。

HOST 模式直接访问 `127.0.0.1:8787`。TUN 模式只代理需要代理的业务出口，访问本地模型代理与管理通道通过受控直达链路；如果供应商出口也需代理，由 Rust 模型代理自身的 provider transport 配置，容器的 TUN 不会自动影响宿主模型代理。

### 4.2 Built-in API：Agent 原生调用（待确认解释）

```text
原生 Agent / CLI 与其自身登录 → 实例网络（HOST 或 TUN）→ 供应商
```

暂按 Claude Code 等工具自身管理模型请求/登录来设计；不是“内置一个免费 API”，也不意味着凭证可跨供应商复用。具体 CLI 名称和登录机制由用户确认，不能把“clawed”直接当成已验证的软件包。

该模式不强制改写工具的 base URL，也不把原生登录状态转为共享 API key。每实例使用独立 home/凭证卷，或引用用户显式选择的认证配置；不默认挂载宿主完整 home。TUN 转发加密流量，不解密 TLS、不伪造 Token 统计；健康状态最多证明网络可达。

模型响应不经过 Rust LLM 代理时，该代理无法直接获得 Token/费用或取消供应商请求。支持工具的官方 telemetry/结构化结果适配器时，可单独标记来源为 `client_reported` 并按 client_event_id 去重；没有观测来源就显示 unknown。cluster 仍可统计任务、进程状态、运行时间和出口流量字节，网络字节数不转换为 Token。

TUN 是可选出网策略，不是 Claude 类客户端一律必需。部分原生工具也支持 HTTP(S) 代理环境变量，按工具版本能力配置；例如 Claude Code 的官方网络配置列出了 HTTP(S) 代理变量。不能把 SOCKS 地址直接填进不支持 SOCKS 的客户端。[官方说明](https://code.claude.com/docs/en/network-config)

## 5. 文件系统、环境与软件

### 5.1 文件系统

默认 rootfs 来自版本化构建产物，workspace 与 home 独立持久化。配置表达：rootfs 只读/可写 overlay、workspace 保留策略、托管卷、显式目录挂载及 ro/rw 模式。部分 backend 的不可变 rootfs 是能力选项，不是统一强行实现。

网页选择已登记的宿主目录引用，例如 `projects`，再选择子目录；运行时解析到绝对路径。导入文件不能通过 `../../` 或 symlink 绕过目录边界，也不能自动申请 `/`、`/etc`、宿主 Nix daemon socket 等特权挂载。预检显示解析后的源路径、目标路径、模式与文件属主映射。容器 UID 映射和 VM 文件共享的读写能力由 driver 校验。

删除实例默认保留 workspace/home/登录卷；删除数据需单独选择明确资源并再次操作。删除 Agent 配置不删除共享 Nix store 路径。快照/备份属于数据操作，配置导出不包含磁盘和工作目录。

### 5.2 环境变量

普通环境以键值保存，敏感值用 secretRef。例：`GIT_AUTHOR_NAME`、`GIT_AUTHOR_EMAIL` 属于普通配置；GitHub 的 `GH_TOKEN`/`GITHUB_TOKEN` 引用 secret。创建进程/guest session 时按实例注入，不修改宿主的全局环境或 Git 配置，不在命令行、作业事件及导出文件回显密钥。

环境修改默认下一次启动生效；网页提示需重启，而不是声称正在运行的进程已读取新环境。原生 CLI 登录也可使用单独凭证卷，导入后重新绑定或登录。UI 区分“secret 已绑定”和“GitHub 操作已验证”，不能通过 env 存在推断访问成功。

VM 通过已登记 guest agent 注入环境和启动进程，不能把 NixOS systemd 的 EnvironmentFile 硬套到 Windows。受控的 guest bootstrap 是驱动协议的一部分。

### 5.3 软件环境

| 用户选择 | 拟议 driver | 说明与实现顺序 |
| --- | --- | --- |
| nix-container | NixOS rootfs + systemd-nspawn | 第一阶段；HOST 默认、按需 TUN；Nix 打包 skill/软件 |
| Ubuntu container | rootfs + nspawn/容器后端 | 第二阶段；Linux 用户态可共享宿主网络，发行版 rootfs 固定 digest |
| Ubuntu KVM | KVM/QEMU，后端可复用 Incus/libvirt 其一 | 后续；guest 网络、镜像、guest agent；不得重复造两套 VM 管理器 |
| Windows | KVM VM 或 Windows runner | 后续；不能在 Linux nspawn 中运行 Windows 内核；依赖 guest 架构、虚拟化支持和用户提供的镜像 |
| macOS | 已登记 Apple 机器 runner，或该机器管理的 macOS VM | 后续；不承诺当前 Linux 主机直接创建可用 macOS 容器 |

容器共享宿主 Linux 内核，VM 有独立内核；HOST 对容器的语义不能直接用于 VM。[Incus 官方说明](https://linuxcontainers.org/incus/docs/main/explanation/containers_and_vms/)

Ubuntu 可以提供预构建工具镜像或在其用户态安装 Nix，二者均固定软件来源。Windows/macOS 使用各自的 artifact/安装清单；同一份 Nix Linux 闭包不会跨 OS 或 CPU 架构直接运行。

UI 先查询 `/api/v1/capabilities`，根据当前主机架构、后端安装、`/dev/kvm`、TUN 权限、可用 runner 与镜像显示可创建选项；未实现或不可用的选项禁用并给出具体原因。后端再次校验，不能只依赖浏览器禁用按钮。

## 6. 网页操作与配置版本

界面建议采用“Agent 列表 + 新建/编辑抽屉 + 作业详情”：

1. 基础信息：名称、能力标签、模板。
2. 模型：LLM API / Built-in API；前者选 Rust provider，后者选原生客户端和登录/凭证配置。
3. 环境：OS、后端、软件/skill 来源及固定版本。
4. 网络：HOST/TUN；TUN 展开代理配置、DNS/IPv6 和出口探测。
5. 文件系统：workspace、home、挂载目录及权限、数据保留策略。
6. 环境变量：普通变量、secret 引用、GitHub 等配置组。
7. 预检：显示真实解析后的后端/网络、资源变更、端口、缺失 secret/目录/镜像和可导出配置，再创建。

保存配置只写 desired spec；创建/启动由异步 job 执行。状态至少区分 `draft → validating → preparing → starting → running`，以及 stopped、failed、deleting、deleted。构建中展示实际构建 job 日志与产物，不从 worker 健康推断成功。

每次保存递增 generation，用 ETag/If-Match 防止多个网页覆盖修改；同 Agent 的生命周期操作串行化。提交 job 用 Idempotency-Key 防止重复点击产生两个实例，区别于模型请求的 client_request_id。

创建失败按阶段清理本次新分配的端口、namespace、临时目录和实例，保留用户已有数据。停止先取消任务和流，再关闭运行时。删除先冻结新任务、停止实例、回收资源；共享卷使用引用计数，不自动删除别的 Agent 数据。宿主重启后根据持久 desiredState 和实例现场对账，决定恢复还是标为 stopped/failed。

## 7. 导入与导出

使用版本化 JSON 描述可移植意图：`apiVersion`、`kind`、名称、spec；示例见 [HOST + Rust 模型代理](../examples/agent-host-gateway.json) 和 [TUN + Built-in](../examples/agent-tun-builtin.json)。以下接口与文件均为拟议契约，当前 runtime 不会直接读取。

导出默认包含：固定版本的软件/skill 引用、模型 profile 引用、网络模式与代理 profile 引用、普通 env、secret 引用、符号化目录引用及卷保留策略。明确排除：secret 明文、登录 Cookie/Token、宿主绝对目录、PID/实时端口、VM 磁盘、任务上下文和历史用量。

导入流程：解析与大小限制 → 版本/schema 校验 → 来源与能力预检 → 目录/secret/provider/proxy/镜像映射 → 差异预览 → 确认保存 → 用户启动。默认导入为 stopped，不能仅上传文件就创建容器、自动启动或覆盖同名实例。未知 schema 字段、版本不兼容、未批准软件来源、不可用组合要给出可定位错误。

示例中的 artifactRef/release-revision 是待绑定的占位引用，真实导入前必须映射到已登记且固定版本的产物。远端 runner 需单独登记身份和受认证的控制通道，不能复用本地免认证假设。

网页可导出单 Agent 或模板集合；集合额外附 requiredBindings 列表。普通 env 若用户放入敏感值，导出预览可将其转为 secretRef；不能承诺仅靠变量名自动识别所有密钥。默认不提供明文 secret 导出功能；备份凭证属于独立的受限备份流程。

导入的 Nix 引用也会引入可执行构建/启动代码。只允许用户预先登记的软件源与固定 revision，预览来源并解析为构建产物。外部 JSON 不能携带任意 Nix 表达式、root shell hook 或动态远程脚本直接交给 helper 执行。

## 8. 管理 API 与持久化

拟议接口全部为新能力，当前 `/api/status` 保持兼容：

| API | 行为 |
| --- | --- |
| `GET /api/v1/capabilities` | 后端、OS、架构与网络/挂载/软件能力；含禁用原因 |
| `GET/POST /api/v1/agents` | 列表/保存新 Agent 配置；POST 不默认启动 |
| `GET/PATCH/DELETE /api/v1/agents/{id}` | 配置与观测状态、版本化更新、异步删除 |
| `POST /api/v1/agents/{id}/start`、`/stop` | 返回 202 与 job_id |
| `GET /api/v1/jobs/{id}`、`/events` | 作业状态和 SSE 事件；事件脱敏、有限重放 |
| `GET /api/v1/agents/{id}/export` | 默认无 secret 的 JSON |
| `POST /api/v1/import/preview` | 纯校验/映射预览，不启动实例 |
| `POST /api/v1/import/commit` | 固定预览摘要、版本和映射后保存 stopped 配置；不信任客户端篡改后的预览 |

SQLite 至少保存 agent_specs、spec_revisions、instances、jobs、volumes、port_leases、binding_refs；secret 本体由受限本地凭证库管理。job 保存步骤、资源句柄、错误与恢复点，generation 关联产物和观测状态。启动/删除具有幂等后端操作与补偿记录，数据库回滚不等于 namespace/VM 已经回滚。

所有结构以 schema 管理；UI 表单、导入校验和后端一致使用规范。长耗时构建不占 HTTP 请求直到完成；job 事件与模型 token 流分开。

## 9. 实施顺序

1. 实现配置 schema、SQLite、capabilities、CRUD 与导入/导出预览；保留当前只读面板，新增编辑 UI。启动接口未接入 driver 前明确返回 unsupported，不能返回假成功。
2. 接入 NixOS/nspawn HOST 后端、workspace/secret/env、动态端口与构建 job。验收网页创建两个 Agent、不同环境变量和目录，独立停止/删除及重启恢复，全程无需 nixos-rebuild。
3. 接入 Rust 模型代理的 gateway 模式与归属契约；验证 Agent → request → attempts → usage；配置修改在新调用/重启的明确边界生效。
4. 接入单实例 TUN 和 Built-in 原生客户端。验证 TUN 崩溃、DNS/IPv6、管理通道与宿主路由不受影响；无法观察的 usage 为 unknown。
5. 再添加 Ubuntu container、KVM/Windows、macOS runner，按真实能力逐项开放 UI。没有安装或没有适配的后端保持不可选。

本次只更新设计与可移植配置示例，不修改正在运行的网络、容器、模型代理或 NixOS 服务。

## 参考

- systemd-nspawn 网络选项与默认值：https://www.freedesktop.org/software/systemd/man/262/systemd.nspawn.html
- NixOS 容器的命令式生命周期：https://nixos.org/manual/nixos/stable/#ch-containers
- Linux 容器与 VM 边界：https://linuxcontainers.org/incus/docs/main/explanation/containers_and_vms/
- Claude Code 网络配置：https://code.claude.com/docs/en/network-config
- Apple 平台 macOS 虚拟机：https://developer.apple.com/documentation/virtualization/running-macos-in-a-virtual-machine-on-apple-silicon
