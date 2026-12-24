# 0010 用户模型与身份传递

2026-12-24 目标设计，待实施。修订 [ADR 0008](0008-tenant-workspaces.md) 中“身份”一节的逻辑表，接口约定见 [ADR 0012](0012-api-contract.md)。

## 背景

当前实现里，用户只是一个自由文本 ID：

- 身份有三种传法：路径中的 `{user}`、`X-Agentcluster-User` 请求头（缺省时当作 `admin`）、请求体中的 `userId`。三者都只依附于同一个管理员 Bearer。
- [workspace::personal](../../src/workspace.rs) 遇到陌生 ID 会自动创建 tenant、workspace 和 users 记录。拼错一次就会多出一个租户。
- `users`、`tenants`、`workspaces` 被唯一约束锁成 1:1:1，触发器的方向是“先有租户，再有用户”。
- 0018 新增的 roles、permissions、user_roles 没有任何代码在读。
- tasks、task_runs、agent_credentials、llm_requests 中的 `user_id` 只是普通 TEXT，没有外键。

架构已经按服务拆分（静态前端、控制服务、模型网关、Workspace，以及后续的协调 Agent），用户模型必须满足下面四点：

1. 任一服务都能离线校验调用方，不需要每个请求都回调中心服务；
2. 用户停用后，各服务能在有限时间内拒绝其请求；
3. 服务之间只传稳定 ID，不共享会话；
4. 拆库之后，服务之间不再依赖跨库外键。

## 决策

### 1. 认证外置，控制服务不保存密码

登录、密码、MFA 和社交登录都交给标准 OIDC 身份提供方（IdP）。Agentcluster 只记录“哪个外部身份对应哪个用户”。这样省掉一整套高风险代码，以后对接企业 SSO 也不用改用户模型。

**不绑定具体产品。** Keycloak、Zitadel、Authentik 都可以用，部署时任选一个；企业已有的 IdP 也可以。平台只依赖下面这些标准能力：

- 授权码流程加 PKCE；
- 通过 Discovery 获取 JWKS；
- ID Token 中的 `iss`、`sub`、`email`、`email_verified`、`auth_time`；
- 支持 `max_age` 或 `prompt=login` 强制重新认证（注销时用，见第 5 节）。

**不依赖任何产品私有的 API**，包括 IdP 自带的 token exchange、管理接口和自定义 claim。委托令牌（第 4 节）和内部访问令牌（第 6 节）都由 Agentcluster 自己签发。更换 IdP 只需改 OIDC 配置，并为已有用户重新绑定 identity。

代价是部署时多一个组件。单机开发可以用 IdP 的嵌入式模式，或者沿用引导管理员令牌（见第 6 节）。

### 2. 账户模块单独负责用户、租户和成员关系

| 模块 | 拥有的数据 | 其他模块怎么用 |
|---|---|---|
| 账户（Account） | users、user_identities、tenants、tenant_members、平台角色、service_principals、audit_log | 通过 `resolve(principal) → {userId, status, platformRoles}` 和 `authorize(principal, tenantId, action)` 两个接口 |
| 调度（Control） | 安装、任务、Run、实例、配额 | 只保存 `user_id`、`tenant_id`，不保存用户名或邮箱 |
| 模型网关 | Source、Run 凭证、用量 | 用户归属从 Run 凭证推出，不信任调用方的请求头 |
| Workspace | 空间、版本、授权（ADR 0008） | 只接受账户模块已经确认过的 tenant_id |

首版这些模块仍在同一个 Rust 进程里，共用同一个 SQLite。约束如下：账户相关的表只允许账户模块写；新代码通过模块接口取身份，不再直接 `JOIN users`；现有 SQL 中的只读 JOIN 可以保留，拆库前清理掉。

### 3. 数据模型

下面是逻辑模型。字段名就是建议的列名，时间统一用 INTEGER unixepoch。

**users：一个人在平台上的稳定身份。**

| 字段 | 约束 | 说明 |
|---|---|---|
| id | TEXT PK，不可变，永不复用 | 新用户格式为 `usr_` + ULID。历史 ID（如 `alice`）原样保留，避免改写外键 |
| handle | TEXT UNIQUE NOT NULL，小写，可改 | 给管理员和网页看的短名。**不能用作外键或授权依据** |
| display_name | TEXT NOT NULL | |
| email | TEXT NULL，不唯一 | 只用于联系和邀请匹配，不作为身份键 |
| status | `active` / `suspended` / `deleted` | 见第 5 节 |
| created_at、updated_at、suspended_at、deleted_at | | |

**user_identities：外部身份和平台用户的绑定。**

| 字段 | 约束 |
|---|---|
| id | PK |
| user_id | FK users(id) |
| issuer、subject | UNIQUE(issuer, subject)。按 OIDC 的 `iss` + `sub` 识别，**绝不按邮箱识别** |
| created_at、last_seen_at | |

一个用户可以绑定多个身份，例如企业 SSO 和 GitHub 各一个。解绑最后一个身份前必须先停用这个用户。

**tenants：数据隔离的边界。**

| 字段 | 约束 |
|---|---|
| id | TEXT PK |
| kind | `personal` / `team` |
| display_name | |
| personal_owner_user_id | NULL UNIQUE；要求 `(kind='personal') = (personal_owner_user_id IS NOT NULL)` |
| status | `active` / `suspended` / `deleted` |
| created_at | |

**tenant_members：用户在租户里的角色。**

| 字段 | 约束 |
|---|---|
| tenant_id、user_id | PK(tenant_id, user_id) |
| role | `owner` / `admin` / `member` / `viewer` |
| created_at | |

个人租户只有 owner 一个成员。首版不开放团队租户，但表结构现在就留好，以后支持团队不用重建 tenants。

**平台角色**沿用 0018 的 roles、user_roles 两张表，语义收窄为“跨租户的平台权限”，只保留两个角色：`admin`（运维平台）和 `developer`（发布蓝图）。所有活跃用户默认就是普通用户，现有的 `user` 角色行作废，不再参与判断。

**service_principals：服务账号，详见第 4 节。**

| 字段 | 说明 |
|---|---|
| id | 格式 `svc:<name>`，如 `svc:coordinator`、`svc:gateway` |
| allowed_scopes | JSON 数组 |
| credential | 凭证哈希，或 mTLS 证书标识 |
| status、created_at | |

**audit_log：所有管理操作和越权拒绝都要留痕。**

| 字段 | 说明 |
|---|---|
| id、occurred_at | |
| actor_type | `user` / `service` / `bootstrap` |
| actor_id | 操作者 |
| on_behalf_of_user_id | 代用户操作时，被代表的用户 |
| tenant_id | |
| action | |
| target_type、target_id | 操作对象 |
| request_id | |
| outcome | 结果 |

**account_outbox：** 记录 `user.suspended`、`user.deleted`、`tenant.member_removed` 等事件，和状态变更写在同一个事务里。拆服务后由消费方幂等处理。

### 4. 三类调用主体（Principal）

| 主体 | 怎么认证 | 能调用什么 |
|---|---|---|
| 用户 `user` | 浏览器会话。边缘层（NGINX 或 BFF）完成 OIDC 登录，向内部签发短期访问令牌 | `/api/v1/me/**`；平台 admin 还可以调用 `/api/v1/admin/**` |
| 服务 `service` | 单机阶段用 Unix Socket 对端凭证或独立的服务密钥；多机阶段用 mTLS | `/internal/**`，以及 allowed_scopes 列出的工具接口 |
| Run `agent_run` | 现有的 Run 凭证（只存哈希、有 TTL、可撤销） | 只能访问模型网关和 `/agent/v1/**`（提交结果、事件），永远不能访问 `/me` 或 `/admin` |

协调 Agent（Scheduler AI）作为 `svc:coordinator` 运行。它替某个用户调用 `submit_task` 等工具时，持有的令牌同时带上 `sub=<userId>`（被代表的用户）和 `act={sub: svc:coordinator}`（实际操作者），参考 RFC 8693 的委托语义。这个令牌由账户模块签发，不依赖 IdP 是否支持 token exchange。接口最终按“用户权限 ∩ 服务 scope”判定，所以协调 Agent 不可能做到用户本人做不到的事，也永远拿不到 admin 权限。

### 5. 用户生命周期

```mermaid
stateDiagram-v2
    [*] --> active: 管理员创建，或首次登录时按邀请绑定
    active --> suspended: 停用
    suspended --> active: 恢复
    active --> deleted: 删除
    suspended --> deleted: 删除
    deleted --> [*]: 保留墓碑记录，ID 永不复用
```

| 动作 | 立即生效 | 最终一致 |
|---|---|---|
| 创建 | 一个事务里完成：写 users、创建个人租户和 owner 成员关系、创建默认 Workspace、写 outbox | 网络地址、配额等在首次调度时分配（沿用现状） |
| 停用 | 账户模块拒绝签发新的访问令牌；调度器停止为该用户派发任务；撤销该用户所有未结束 Run 的凭证 | 已签发的访问令牌最多再有效 5 分钟（等于 TTL）；正在执行的 Run 按“确认进程退出”流程停止 |
| 恢复 | 可以再次登录；任务不会自动重放 | |
| 注销（删除） | 和停用相同；另外 handle 立即释放，identities 解绑，个人租户进入 `deleted` | 后台按下文“注销流程”销毁实例，**物理删除工作区内容，释放磁盘**；只保留用量和审计记录（含 user_id）用于对账 |

#### 注销流程

注销后，用户个人租户里的工作区内容会**立即永久删除**，没有保留期，也无法恢复。这是 [项目设计](../project-design.md) 中所说“清理数据需要单独明确操作”的一种情况。

**谁可以发起：**

- **用户本人**：调用 `DELETE /api/v1/me`。要求最近 5 分钟内重新认证过（检查 `auth_time`，否则让 IdP 带 `max_age=300` 重新登录），并在请求体里提交 `confirmHandle` 等于自己的 handle。
- **平台 admin**：调用 `DELETE /api/v1/admin/users/{userId}`，同样要提交 `confirmHandle`，并写审计日志。
- 不能删除系统里最后一个平台 admin。

**执行步骤：** 一个事务写入 `deleted` 状态和 outbox 事件，然后由后台清理任务按下面的顺序执行。每一步都幂等，失败就重试，并记录进度：

1. 拒绝新的访问令牌，取消该用户所有 `queued` / `blocked` 任务，撤销所有未结束 Run 的凭证。
2. 停止执行中的 Run：等待进程退出确认，超时后直接销毁容器，**不再等待交付**。
3. 销毁该用户的全部实例，删除 instance_ports 预留，释放 tenant_networks 中的 IP 地址。
4. 撤销 Workspace 授权，确认宿主上已没有挂载之后，删除 `$AGENTCLUSTER_INSTANCE_ROOT/workspaces/<storage_key>` 以及以后的版本和候选内容（ADR 0008），然后把 storage_bindings 标记为已删除。存储键永不复用。
5. 删除业务数据：安装及其覆盖配置、项目、任务内容（goal、结果、事件 payload）、codex_turns 输出。
6. 保留墓碑记录：users 行只留 id、status 和时间字段，handle、display_name、email 清空。llm_requests、llm_attempts 和 audit_log 保留 user_id，不保留任何内容。
7. 全部完成后写一条 `user.purged` 审计日志，并发出 outbox 事件。

**边界：**

- 只删除**个人租户**的数据。以后上线团队租户时，用户在团队租户中的成员关系会被移除，团队数据不删。
- 不包含宿主级备份和快照。运维备份有自己的过期策略，需要在部署文档中说明。
- 删除期间，不能用同一个 handle 新建用户，直到 `user.purged` 为止，避免新旧数据混在一起。

首版不开放注册。管理员先建好用户（handle、display_name，以及可选的预期邮箱）。用户首次 OIDC 登录时，如果 IdP 返回的**已验证邮箱**与预期邮箱一致，就绑定这个 identity；否则拒绝登录。开放注册和邀请链接留到以后再做。

**不再隐式创建用户。** 除“创建用户”和“绑定身份”两个入口外，任何接口遇到不存在或非 active 的用户，一律返回 404 或 403。`workspace::personal` 只在创建用户时调用。

### 6. 令牌与身份传递

```mermaid
sequenceDiagram
    participant B as 浏览器
    participant E as 边缘层 NGINX/BFF
    participant I as OIDC IdP
    participant C as 控制服务
    participant W as Workspace 等服务
    B->>E: 带会话 Cookie 的请求
    E->>I: 首次登录走 OIDC 授权码流程
    E->>E: 按 iss+sub 解析出 userId，签发内部访问令牌
    E->>C: Authorization: Bearer 内部 JWT
    C->>C: 用 JWKS 本地验签，检查 aud/exp，再调用 authorize
    C->>W: 透传或换发 aud=workspace 的令牌
```

- **内部访问令牌**为 JWT，TTL 不超过 5 分钟。声明包括 `iss`、`sub`（userId 或 `svc:*`）、`aud`（目标服务）、`exp`、`jti`、`typ`（principal 类型）、`act`（可选）、`scp`（服务 scope）、`roles`（平台角色）。
- **令牌里不放租户成员关系。** 每个服务按请求里的 tenantId 现场调用 `authorize`。代价是多一次本地查询；好处是成员被移除后立即生效，令牌也不会因为加入的租户多而变大。
- **签名密钥**由边缘层或账户模块持有，其他服务只拿公钥（JWKS）。单机阶段可以由控制服务自己签发、自己校验，接口形状不变。
- **废弃 `X-Agentcluster-User`。** 过渡期内只在引导令牌下接受，并写一条审计日志。正式版本中边缘层必须删除外部传入的同名请求头。
- **引导管理员令牌**（`AGENTCLUSTER_ADMIN_TOKEN`）只映射为 `bootstrap` 主体，用途限于创建第一个 admin 用户和应急处理，每次使用都写审计日志。配置项 `AGENTCLUSTER_BOOTSTRAP_TOKEN_ENABLED=false` 可以彻底关闭它。

### 7. 授权矩阵（首版）

| 动作 | 普通用户 | 平台 developer | 平台 admin | svc:coordinator（代用户） |
|---|---|---|---|---|
| 读写自己租户里的项目、任务、安装、部署设置 | ✓ | ✓ | ✓（走 /admin） | ✓（受 scope 限制） |
| 读写其他租户的数据 | ✗ | ✗ | ✓（走 /admin，写审计） | ✗ |
| 导入或发布蓝图 | ✗ | ✓ | ✓ | ✗ |
| 管理 Source、资产、配额、网络 | ✗ | ✗ | ✓ | ✗ |
| 创建、停用用户 | ✗ | ✗ | ✓ | ✗ |

“自己的租户”指该用户在 tenant_members 里有记录的租户。首版就是他的个人租户。

### 8. 迁移现有数据（下一个迁移编号，暂称 00xx_accounts）

1. 给 users 增加 handle、display_name、status 和时间列。历史行的 `handle = id`、`display_name = id`、`status = active`。
2. 给 tenants 增加 kind、display_name、status，把 `owner_user_id` 的语义改为 `personal_owner_user_id`，并按现有 owner 回填 tenant_members。
3. 删除 `register_personal_user` 触发器（改为先建用户、再建租户），删除 `assign_default_role` 触发器。`users.tenant_id` 暂时保留为兼容列，现有 SQL 全部改完后再删除。
4. 新建 user_identities、service_principals、audit_log、account_outbox。
5. 历史数据中由缺省请求头产生的 `admin` 用户，迁移为一个普通 users 行（handle=`admin`），**不自动赋予平台 admin 角色**，由运维人员手动确认后再授予。
6. 新表里的 `user_id` 一律加 `REFERENCES users(id)`。旧表在单库阶段用一致性检查脚本兜底；拆库后变为不透明引用，靠 outbox 事件收敛。

## 被否决的方案

- **控制服务自建用户名和密码**：要额外维护密码学、找回、MFA 和防爆破，而且以后接企业 SSO 还得再改一遍。
- **把 handle 当主键**：改名会牵动所有外键和用量记录，历史上的 `alice` 也会被新用户复用。
- **令牌里携带完整的租户角色**：成员被移除后要等令牌过期才失效；租户一多，令牌就会变得很大。
- **每个服务都实时回调账户服务校验令牌**：账户服务会成为单点和瓶颈。所以选择 JWKS 本地验签，配合短 TTL 和事件撤销。

## 待确认

- ~~选哪个 IdP~~：已确定，任何符合第 1 节要求的 OIDC IdP 都可以（Keycloak、Zitadel、Authentik）。
- ~~用户删除后工作区保留多久~~：已确定，注销后立即删除，见第 5 节。
- 团队租户上线时，个人空间里的数据能否迁到团队空间。默认不能，见 ADR 0008。
