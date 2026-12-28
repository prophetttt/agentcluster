# Append-only Workspaces

每个 Run 独占一台临时容器，节点强制只读共享挂载。升级前排空旧节点并撤销旧的可写共享挂载。

| 宿主路径（相对于 `AGENTCLUSTER_INSTANCE_ROOT`） | 容器路径 | 用途 |
| --- | --- | --- |
| `workspaces/<storageKey>` | `/workspace/shared` | 同一 Workspace 的共享只读底座 |
| `workspace-outputs/<instanceId>` | `/workspace/out/<containerName>` | 每个容器独占的可写暂存 |

容器中的进程以 agent 身份运行，起始目录为 `/workspace/out/<containerName>/runs/<runId>`。同一租约中的进程可读取彼此暂存的数据。不同 Run 只通过共享目录交付文件。容器销毁成功后，节点清理对应临时输出目录。

## 声明式 NixOS 容器示例

运行时使用 `nixos-container create` 后追加 nspawn bind 参数。手工维护的声明式容器可以使用等效的 `bindMounts`。下面的例子假设发布者是宿主 root、容器 agent 在宿主映射为 UID/GID 1000。把示例路径和容器名替换为实际值。

```nix
{
  systemd.tmpfiles.rules = [
    "d /srv/agentcluster/workspaces/WORKSPACE_KEY 1775 root root -"
    "d /srv/agentcluster/workspaces/WORKSPACE_KEY/published 0755 root root -"
    "d /srv/agentcluster/workspace-outputs 0755 root root -"
    "d /srv/agentcluster/workspace-outputs/INSTANCE_ID 0700 1000 1000 -"
  ];

  containers.ac-example.bindMounts = {
    "/workspace/shared" = {
      hostPath = "/srv/agentcluster/workspaces/WORKSPACE_KEY";
      isReadOnly = true;
    };
    "/workspace/out/ac-example" = {
      hostPath = "/srv/agentcluster/workspace-outputs/INSTANCE_ID";
      isReadOnly = false;
    };
  };
}
```

动态驱动给已有 Workspace 模式追加 sticky bit，保留原有读写权限。Sticky bit 按文件和目录所有者限制删除及重命名，同一个宿主 UID 下的两个容器可被视为同一所有者。底座的写入保护由只读挂载提供。发布目录及其祖先需要由可信宿主帐户控制。

如果 nspawn 已使用私有 UID/GID 映射，并且宿主目录按未偏移的 UID/GID 准备，可以设置 `AGENTCLUSTER_WORKSPACE_IDMAP=1`。驱动会为两条 bind 增加 `idmap`，由 nspawn 按容器映射解释权限。这个开关只配置 bind，需要宿主内核、文件系统和 nspawn 支持。部署前用容器内 `agent` 身份验证共享目录可遍历、输出目录可写。手工声明式部署也可以由管理员为固定映射准备对应 UID/GID 的目录和 ACL。

## 发布和读取

Runtime 在执行前为 Run 创建 `$ARTIFACT_DIR`，其路径为 `<workDir>/artifacts`。控制面关闭进程并调用 `POST /internal/v1/environments/{runId}/complete` 后，节点收集该目录顶层可见的普通文件，忽略隐藏文件、符号链接和子目录。整批成品通过一次目录重命名发布到 `/workspace/shared/published/<runId>`。空产物目录可正常完成。发布失败应按 runId 对账，不依赖临时目录保留。

宿主命令 `agentcluster publish` 仍可用于人工补传或恢复，日常任务通过节点自动发布。

```sh
agentcluster publish /srv/agentcluster/workspaces/WORKSPACE_KEY/published ac-example mp4 < exported.mp4
```

`artifact_publish::publish_readonly` 在目标目录里独占创建 `.tmp.<uuid>`，流式写入，设置 `0444`，同步文件，再用 Linux `RENAME_NOREPLACE` 发布成 `<containerId>-<timestampMillis>-<uuid>.<ext>`，最后同步目录。文件同步或重命名前失败时会清理临时文件。若目录同步失败，正式文件可能已经可见，重试前需查询发布结果。

`artifact_publish::published_files` 同时用于节点采集和读取已发布的 Run 目录。可写输出目录是暂存区。正式发布文件由宿主发布者所有，并通过只读底座分发。节点中断发生在文件发布与 SQLite 状态更新之间时，成品目录可能已存在，恢复时可按 `runId` 核对。

## Scheduler 获取交付物

`GET /internal/v1/environments/{runId}` 响应包含 `artifacts`。节点在成功发布后把清单和终态写入同一个 SQLite 事务。下例为详情响应节选。

```json
{
  "runId": "run_a1",
  "state": "ended",
  "outcome": "succeeded",
  "artifacts": [
    {
      "originalName": "captions.srt",
      "path": "/workspace/shared/published/run_a1/ac-abcdef01-1798200000000-44dd7100-3bc8-40e9-94da-be7733d21cb8.srt",
      "sizeBytes": 512
    }
  ]
}
```

Scheduler 收到终态回调后查询清单，必要时使用退避轮询对账。查询无需调用模型。仅在成功时按任务要求匹配清单，确认下游挂载同一租户、同一 Workspace 和有效代次，直接传递 `path`。原文件名由生产者提供，仅作标签。缺少必需文件时记录交付不完整。运行中、无产物、失败、取消及升级前缺少清单的记录返回 `[]`。清单是发布时的记录，Workspace 后续被清理时路径可能失效。

## 完成回调设计草案

跨组接口、事件正文与重试约定见 [ADR 0014](adr/0014-event-triggers-and-resident-listeners.md#62-runtime--scheduler-完成接口)。

当前节点支持查询和回调。配置 AGENTCLUSTER_SCHEDULER_URL 后，Runtime 将 `run.ended.v1` 投递到控制面预配置的 Scheduler 服务地址，由 Java 控制面发送 Signal，Temporal Workflow 推进依赖。只在需要规划或判断时调用 Scheduler AI。

1. 在 SQLite 中为首次进入 `ended` 的更新设置触发器，同一事务写入 outbox。覆盖正常收尾、取消、租约过期、实例丢失、预留失败和重启恢复。每个 `nodeId + runId + 事件类型` 只建一条事件，重投沿用 `eventId`。若节点在目录发布后、终态落库前中断，按 Run 核对目录和清单，避免把中断事件当成成功交付。
2. 独立投递线程通过经服务身份认证的 HTTPS 发送 `eventId`、`nodeId`、`runId`、`tenantId`、`workspaceId`、`workspaceEpoch`、`outcome`、`endedAt`。Scheduler 收到后按需取一次详情获取清单，事件中省去文件内容、任务正文和凭证。
3. Scheduler 校验节点与任务归属，按 `eventId` 去重，在同一事务保存事件和待处理任务后返回 202。重复事件返回 200。只允许当前任务尝试推进依赖，防止迟到的旧 Run 触发重复派单。
4. 节点按至少一次投递处理超时、429 和 5xx，持久化重试次数与下次投递时间，指数退避并加抖动。永久错误或重试耗尽进入待处理队列并告警。Scheduler 低频核对逾期未收到事件的 Run，复用同一幂等处理逻辑。

## 宿主验收

运行 `bash tests/nixos_environment_smoke.sh`，检查两份独立租约、只读输入、临时 HOME、跨 Run 发布和撤销。并发场景下可再为同一工作区申请两份租约，验证各自的 workDir 可以放同名文件且互不可见。完成两份租约后再用第三份租约读取两批产物，检查权限为 `0444`。使用私有 UID/GID 映射的宿主需要重复验证。
