# ADR 0018 语言无关无状态执行节点、S3 最终产物、动态 Profile 与 Firecracker 驱动契约

**状态** 已在节点侧重构落地。延续并演进 [ADR 0017](0017-stateless-execution-environments.md)。

## 背景

ADR 0017 仍将单机本地目录 `workspaces/<storageKey>/published/<runId>` 作为跨 Run 产物交换区，并在文档中绑定了特定语言的控制面。随着多微服务协作、跨节点调度与强隔离（Firecracker microVM）需求明确，执行节点需要进一步收敛为彻底无状态、语言无关的执行单元。

## 决策

### 1. 语言无关与零用户数据留存
- 移除节点侧持久化工作区表 `local_workspaces` 及 `/internal/v1/workspaces` 路由（数据库架构升级至 `0011_stateless_node`）。
- 节点 SQLite 仅保存瞬时租约、公开 Nix 构建哈希缓存、租户私网地址/配额与终态事件 outbox，绝不落库任何用户文件、S3 预签名 URL、请求头或 Profile 凭据。
- 所有任务状态、逻辑产物版本链（`artifact_id` + `version` + CAS 乐观锁）、审阅审批与用户身份由外部微服务管理，跨语言统一通过 OpenAPI 3.1 + WebSocket 交互。

### 2. 纯 Nix 环境 + 运行时 S3 最终产物发布
- `agent.nix` 保持纯软件与 stdio MCP 声明，不包含用户个人 S3 地址，避免破坏 `/nix/store` 跨用户缓存和泄露租户地址。
- 创建 Run（`POST /internal/v1/environments`）时传入 `inputs`（含 `artifactId`、`version`、`mountName`、`sha256`、`downloadUrl`），由节点宿主机侧拉取并校验 `sha256` 后挂为只读 `/workspace/inputs`。
- 执行期草稿写入容器独占临时目录 `/workspace/out/<container>/runs/<runId>`，销毁即删，绝不上传对象存储。
- 完成 Run（`POST /internal/v1/environments/{runId}/complete`）时传入 `outputUpload`（支持 S3 SigV4 `presigned_put` 与 `http_put` 网关模式）。节点仅收集 `$ARTIFACT_DIR` 顶层常规文件，保留 `openat2` 防逃逸检查并单遍计算 `sha256` 与 `mediaType`，上传到用户 S3 后返回不可变清单（含 `objectKey`、`sha256`、`mediaType`、`sizeBytes`、`producerRunId`）。

### 3. 动态挂载用户显式授权的 Profile
- 支持在创建 Run 时传入 `profiles`，以及在 Run 存活期间通过 `PUT/DELETE /internal/v1/environments/{runId}/profiles/{name}` 动态挂载、更新与即时撤销（`GET .../profiles` 仅返回挂载路径元信息，绝不回显凭据正文）。
- 支持 `http_get`（从外部 Profile 微服务短期拉取并可选校验 `sha256`）与 `inline_files` 两种来源。
- `LocalNixos` 驱动在 Linux 特权环境下将 `/run/profiles` 挂载为 `tmpfs` 内存盘，原子替换写入，撤销与销毁即清零，绝不落持久盘。

### 4. WebSocket 全双工流式 stdio 增强
- 继续采用 `GET /internal/v1/environments/{runId}/stdio/{tool}` WebSocket 双向流，兼容 `"eof"` 及结构化 JSON 控制帧（`{"type":"eof"}`、`{"type":"kill"}`）。
- 修复子进程提前关闭 `stdin` 导致误杀输出排空的竞态。
- 以内存 `watch` 通道事件驱动撤销替代 250ms SQLite 轮询，并增加服务端 30s WebSocket `Ping` 心跳检测半开连接。

### 5. Firecracker microVM 扩展边界
- `RuntimeDriver` 不再返回 `tokio::process::Child` 或暴露 `systemd` unit，改由后端无关的 `GuestProcess` + `GuestProcessControl`、`InstanceHandle`、`mount_profile` / `unmount_profile` 与 `collect_artifacts` 表达。
- 未来接入 Firecracker 只需在 `src/implementation/` 新增 `firecracker` 驱动：复用同一份 `agent.nix` 构建只读 `erofs/squashfs` rootfs，经 `virtio-vsock` 桥接 `GuestProcess`、向 VM 内 `tmpfs` 推送动态 Profile 并流式收集 `$ARTIFACT_DIR`，上层应用、HTTP/WebSocket 契约与外部微服务零改动。
