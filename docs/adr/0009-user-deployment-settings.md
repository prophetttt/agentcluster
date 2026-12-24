# 0009 用户部署配置与实例替换

## 归属

同一份蓝图服务多个用户。蓝图作者声明监听端口、允许修改的范围和程序读取端口的方式。管理员在「Agent 导入 → 已导入 Agent → 用户部署」按用户 ID 调整设置。管理接口依赖管理员令牌，接入终端用户时必须由可信服务根据登录身份确定用户，并授权其使用的蓝图、模型来源及资产。不能把管理员令牌发给普通用户。

| 位置 | 数据 |
|---|---|
| agent.nix 和 blueprint_revisions | 软件、Skill、引擎、命名端口、部署默认值和固定蓝图版本 |
| user_agents | 每个个人租户与蓝图键一行。runtime_overrides 只保存差异，config_revision 标识生效配置，updated_at 记录写入时间 |
| agent_instances | 固定蓝图版本、用户配置版本、runtime_snapshot、source_snapshot、workspace_key 和用户 IP |
| instance_ports | 按租户、协议和端口记录实际实例预留，包含创建中的实例 |

迁移 0018 已引入安装 ID：`user_agents.id` 即安装 ID，同一用户可多次安装同一蓝图，每个安装各自固定版本并保存一份配置，所有项目共用。安装变更记录在 installation_events。

## 声明与修改

在 agent.nix 的顶层声明一个可调整端口和一个固定端口。

```nix
network = {
  mode = "bridge";
  ports = [
    { name = "web"; default = 3000; protocol = "tcp"; environment = "PORT"; editable = true; }
    { container = 9000; protocol = "tcp"; }
  ];
};
environment = { APP_MODE = "development"; };
```

静态解析和 Nix 构建都把 default 解析为 container。可编辑端口必须有唯一名称和独立环境变量名。程序需要主动读取 PORT。仅声明端口不会启动 Web 服务、修改应用源码或放行防火墙。空列表适用于仅使用 Unix Socket 的 Codex。

GET 和 PUT 共用 `/api/v1/users/{user}/agents/{installationId}/settings`。最后的 ID 为安装 ID（`POST /api/v1/users/{user}/agents` 返回的 `userAgentId`），不是数字蓝图 ID。按 [ADR 0012](0012-api-contract.md) 该路径将迁移到 `/api/v1/me/installations/{installationId}/settings`，语义不变。用 GET 返回的两个版本号提交 PUT，overrides 整体替换，删除某个字段表示恢复继承，空对象重置全部。与默认值相等的值按继承处理。

```sh
url=http://127.0.0.1:8080/api/v1/users/alice/agents/$INSTALLATION_ID/settings
auth="Authorization: Bearer $AGENTCLUSTER_ADMIN_TOKEN"
current=$(curl -fsS -H "$auth" "$url")
body=$(jq '{blueprintRevision,configRevision,overrides} | .overrides.ports.web=8080' <<<"$current")
curl --fail-with-body -H "$auth" -H 'Content-Type: application/json' -X PUT -d "$body" "$url"
```

支持 ports、已声明的普通 environment、sourceRef、model、idleTimeoutSeconds 和 destroyOnIdle。sourceRef 使用来源 ID，不含 source: 前缀。Codex 仍要求 openai-responses。密钥、宿主路径、命令和配额不接受此接口覆盖。CPU、内存和进程数继续由既有资源接口管理。

## 保存与回收

1. SQLite 写事务校验版本、可编辑范围、端口重复和其他 Agent 的实际预留。无效参数返回 422。版本过期、已有端口冲突、来源不可用或存在旧版未挂载实例时返回 409。失败时事务回滚。保存设置不为未启动的实例占用端口，调度时再次原子检查。
2. 生效配置有变化时递增版本，空闲旧实例立即标记 retired_at。提交后通知后台任务执行销毁。HTTP 成功表示设置已提交，销毁异步完成。端口在旧实例停止前仍被占用。正常回收失败时定时任务重试。
3. 已签发的 Run 保持原快照直到结束、取消或到期，执行中的进程须确认退出。模型请求和资源调整期间也会推迟回收。构建期间修改配置不会中断 Nix 进程，旧版本在签发凭证前被拒绝，预留结束后回收。新 Run 按新版本匹配实例。没有变化时不因保存触发重建。
4. 宿主按实例生成只读 /opt/agentcluster.env，供 Codex systemd 服务和 agent 登录 shell 使用。用户环境覆盖值不写入 Nix 构建输入。该文件只适合普通配置，内容对容器可读。第三方服务应显式加载此文件。

## 工作目录与升级

新建容器将 `$AGENTCLUSTER_INSTANCE_ROOT/workspaces/<storage_key>` 读写挂载至 /workspace。宿主目录应由 root 管理，实例根目录权限 0700，路径仅用字母数字和 /_.-。本地驱动固定容器 agent UID 1000。启动后核对宿主与容器目录、环境文件的设备号和 inode，验证失败则不签发凭证。

**升级前先备份旧容器中的文件，再排空旧实例。** 迁移 0017 不复制旧容器文件，不持久化 /home/agent 或 Codex 对话。旧实例缺少工作区挂载记录时，用户设置接口拒绝变更。普通空闲回收仍适用。

同用户所有 Agent 共享整个可写工作区，允许互相修改文件。不同用户依靠各自的存储键分开。项目级授权视图、并发写入冲突处理、磁盘配额和多节点存储见 [ADR 0008](0008-tenant-workspaces.md)，当前只适合用户信任的 Agent。

## 验收

- `cargo test --locked --test user_deployment` 启动临时 Control 服务，用真实 HTTP 检查鉴权、修改、过期版本和跨用户隔离。
- `cargo test --locked --lib deployment` 在磁盘 SQLite 验证重开数据库、配置快照、端口冲突、旧实例退役和构建期间修改。
- 在 NixOS 执行 `nix flake check path:.`，再用升级后的 Control 和独立测试库执行 `tests/nixos_instance_smoke.sh`。测试会创建蓝图、来源、用户配置及容器，检查端口、网络命名空间、旧实例提前停止和新容器能读取工作区标记文件。
