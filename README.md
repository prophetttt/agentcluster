# agentcluster

[![License](https://img.shields.io/badge/License-Apache_2.0-blue.svg)](LICENSE)

[English](README.en.md)

agentcluster 是每台 NixOS 宿主机上的无状态执行环境服务。控制面按 Run 申请临时容器，可信传输进程通过 stdio 调用 Shell 或本地 MCP。Java 控制面与 PydanticAI Worker 在独立项目 `agentcluster-control` 中部署，纯对话无需容器。

## 职责

- Nix 构建 `schemaVersion = 2` 环境，声明软件、stdio MCP 和可选 DNS。示例见 [媒体处理](environments/media/agent.nix)、[数据采集](environments/data-scraper/agent.nix) 和 [stdio 探针](tests/nix/environment/agent.nix)。
- Rust 管理工作区代次、租户网络与配额、执行租约、临时目录、产物发布和终态事件。每个 Run 独占一个容器，结束后销毁。节点保留工作区、缓存和运维记录。
- Java 通过 Temporal Client 投递任务，负责授权、会话存储和节点调度。Python PydanticAI Worker 执行全部 Workflow 和 Activity。角色指令、Skills 和 HTTP MCP 留在控制面。凭证操作只向独立服务传授权引用。普通 Shell 可读取自己的环境和文件，禁止在其中注入个人密钥。

环境声明的 software 和 stdio MCP 均受[软件白名单](nix/allowed-packages.txt)限制。升级前检查已有版本，在审核后扩充清单并重建节点和 flake。通用 Shell 仍可执行用户代码，出站网络限制需要宿主单独配置。

## 运行

按 [ADR 0017 部署与验证](docs/adr/0017-stateless-execution-environments.md#部署与验证) 导出节点源码，在已配置网桥的 NixOS 机器上设置节点令牌、独立数据库、实例目录、地址池与 flake 引用。默认监听 127.0.0.1:8080。远程接入需受保护的传输通道。

```sh
nix build .#agentcluster
./result/bin/agentcluster serve
```

`control` 是同一服务的别名。所有节点管理 API 都要求认证。旧的混合节点库不能直接接入。迁移前排空节点并备份，旧会话、模型密钥和节点签名私钥不自动迁移或删除。

## 接入

1. 控制面绑定 workspace 和网络，使用 `agentcluster pack environments/media` 打包单个 `agent.nix`。同目录内的指令、Skills 和其他文件不会发送给节点。
2. 调用 `POST /internal/v1/environments`，通过私有通道把响应中的 stdioToken 交给可信传输进程。此令牌允许执行整个 Run 的 Shell。
3. 传输进程设置 `AGENTCLUSTER_STDIO_TOKEN_FILE` 指向私有令牌文件，调用 `agentcluster stdio RUN_ID shell` 或 `agentcluster stdio RUN_ID MCP_NAME`。
4. 工具从 `/workspace/shared` 只读访问既有文件，在独立 workDir 写入临时文件。把交付文件放入 `$ARTIFACT_DIR` 顶层。关闭进程后，控制面调用 `POST /internal/v1/environments/{runId}/complete` 发布，或 DELETE 环境取消。
5. 配置 `AGENTCLUSTER_SCHEDULER_URL` 后，节点向 Scheduler 发送 `run.ended.v1`。通过 `GET /internal/v1/environments/{runId}` 查询已发布的路径。业务结果由 Harness 返回。

详见 [节点 OpenAPI](docs/api/openapi.json) 和 [安全边界](SECURITY.md)。

## 验证

独立项目 `agentcluster-control` 的端到端测试覆盖幕僚长委派、子 Workflow、PydanticAI、节点租约、stdio、产物核对、失败回收和历史重放。

```sh
cargo fmt --check
cargo clippy --all-targets --locked -- -D warnings
cargo test --locked -- --include-ignored
cargo run --locked -- openapi > docs/api/openapi.json
nix flake check "path:$(bash scripts/node-source.sh)"
```

在隔离的 NixOS 测试节点上运行 `bash tests/nixos_environment_smoke.sh`。脚本会创建临时租户和两份租约，验证 stdio、只读共享目录、产物发布和撤销，再清理测试工作区。
