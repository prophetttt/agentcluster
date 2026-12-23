# Agent v1 定义和分发

一个版本的 Agent 由 `agent.nix` 和它引用的文件组成。参考 [抖音示例](../agents/douyin/agent.nix) 和 [专用 Nix 模块](../nix/agent-module.nix)。

## 最小单文件

```nix
{ pkgs, ... }:
{
  schemaVersion = 1;
  metadata = { name = "developer"; version = "1.0.0"; };
  engine = {
    type = "codex";
    package = pkgs.codex;
    executable = "codex";
    args = [ "exec" ];
  };
  software = with pkgs; [ git jq ];
  network = { mode = "bridge"; };
  environment = { TZ = "Asia/Shanghai"; };
}
```

网页按静态语法读取这个子集。使用嵌套属性集、列表、固定字符串、数值、布尔值、包内相对路径和 `pkgs.xxx`。软件列表也接受 `with pkgs; [ git jq ]`。不支持 `import`、`let`、动态插值、任意 NixOS 选项或用户提供的 derivation。导入时不调用 Nix。静态解析不会确认 nixpkgs 中的包版本或可构建性。

## 文件和覆盖规则

| 字段 | 含义 | 网页操作 |
| --- | --- | --- |
| `metadata`、`engine`、`software`、`skills`、`lifecycle` | 构建版本、引擎、软件、行为定义 | 只读，变更后发布新版本 |
| `llm` | Gateway Source 和模型偏好 | 选择本地 Source，未绑定时不能调度 |
| `network` | bridge、host 或 none，DNS 和端口 | 仅 bridge 支持在 Nix 中声明端口，按用户预留 TCP/UDP。声明 editable 的端口允许通过[用户部署](adr/0009-user-deployment-settings.md)覆盖。none 要求 internet 为 false 且 DNS 为空 |
| `filesystem` | Home、工作目录、挂载及 tmpfs | 工作目录固定为 /workspace，外部挂载位于 /mnt 下，临时目录位于 /tmp 下 |
| `environment`、`secrets` | 单行普通变量和密钥引用 | 同名或系统保留变量被拒绝 |
| `databases` | 资产引用、访问模式和目标变量 | 每个引用须在本机登记 |
| `resources` | CPU 核数、内存、进程数 | 内存和配额使用正整数 KiB、MiB 或 GiB |
| `instancePolicy` | 分配、并发与空闲回收 | 默认按用户复用，调度器读取保存值 |

以下片段可以放进上面的属性集。引用本地文件时要一并分发。

```nix
skills = [ { name = "review"; source = ./skills/review; } ];
filesystem = {
  workspace = { persistent = true; quota = "10GiB"; };
  mounts = [ { sourceRef = "projects"; target = "/mnt/projects"; mode = "ro"; } ];
};
secrets = { GH_TOKEN = { secretRef = "project-github"; }; };
databases = [ { assetRef = "project-db"; env = "PROJECT_DB"; access = "read-only"; } ];
resources = { cpu = 1; memory = "512MiB"; pids = 128; };
lifecycle = { onCreate = ./scripts/init.sh; };
```

每个 Skill 目录必须有 SKILL.md。engine.instructions 可指向 ./AGENTS.md。环境变量名不得占用 HOME、CODEX_HOME、PATH、AGENTCLUSTER_*、GATEWAY_TOKEN_FILE、AGENT_INSTANCE_ID 或 AGENT_RUN_ID。包内所有文件均视作公开内容，普通变量也会进入 Nix Store。凭证只通过引用声明。

## 发布与导入

1. 将定义放在独立目录。用 `cargo run --locked -- pack agents/douyin > douyin.agent.json` 生成可分发的 UTF-8 JSON 包。命令包含该目录内的文本文件，跳过隐藏项、*.env、*.agent.json 和 *.settings.json，拒绝符号链接。最多 128 个文件、原文总计 1 MiB，agent.nix 最多 256 KiB。传输时 JSON 请求体上限 2 MiB。
2. 在 Git 仓库中发布源码目录或生成的包。网页可选择本地检出的目录，或从 `https://raw.githubusercontent.com/OWNER/REPO/FULL_COMMIT_SHA/NAME.agent.json` 导入公开包。通过浏览器读取固定的 40 位提交，不携带控制面令牌。源码目录须自行检出。
3. 在 /agent-import 预览文件和默认配置。绑定 Source、资产并保存。首次保存创建独立定义。再次编辑只替换该定义的部署设置。存在活动 Run 时返回 409，设置更新会回收该定义下的空闲实例。恢复默认值后需点击保存。
4. “导出原包”返回上传的文件集合。部署参数单独下载为 *.settings.json，含本地引用与普通环境变量。旧草稿可以查看和导出原文，需转换到 v1 才能编辑。
5. 原包 JSON 的 files 对象以包内相对路径为键，文件原文为值。使用管理员 Bearer 令牌向 `POST /api/v1/agent-blueprints/preview` 提交原包，返回 build 和 settings。向 `POST /api/v1/agent-blueprints` 提交 `{ "package": <原包>, "settings": <完整部署配置> }`，省略 settings 可采用包内默认值。通过 `PUT /api/v1/agent-blueprints/{id}` 提交完整 settings，后端拒绝构建字段。

## 在独立仓库中使用 Nix

将以下 flake.nix 放在 agent.nix 旁边。发布时提交 flake.lock，并固定可信的 AgentCluster 版本。

```nix
{
  inputs.agentcluster.url = "github:prophetttt/agentcluster";
  inputs.nixpkgs.follows = "agentcluster/nixpkgs";
  outputs = { agentcluster, nixpkgs, ... }: let
    system = "x86_64-linux";
    pkgs = import nixpkgs { inherit system; };
  in {
    packages.${system}.default = agentcluster.lib.mkAgent {
      inherit pkgs;
      nixpkgsRev = nixpkgs.rev;
    } (import ./agent.nix { inherit pkgs; });
  };
}
```

在上述独立仓库中运行 `nix build .`。平台根 flake 只发布运行时和通用构建函数，新增 Agent 无需在其中注册。产物包括引擎、软件、share/agentcluster/manifest.json、Skill 和可选的 AGENTS.md。首次 Run 会求值管理员导入的 Nix 源码并构建系统；管理员应先审核来源与内容，不向普通用户开放导入或 Run 权限。

开发环境可运行 `bash tests/nix_cli.sh`：先通过 `agentcluster pack` 的 CLI 集成测试检查单个 `agent.nix` 与完整目录的打包、引用缺失和符号链接等错误，再用 Nix CLI 构建两个测试 Agent 包并求值容器实例配置。Nix 检查需要 x86_64-linux 或 aarch64-linux；它验证可构建的包和容器声明，不会启动正在运行的容器。

## 宿主侧配置

> 注意：Agentcluster 架构本身支持微服务部署（控制面、模型网关、前端静态托管可分离），但**核心容器层硬依赖 NixOS 宿主**（`boot.enableContainers`、`nixos-container`、`systemd` / `machinectl`）。

受信任的 NixOS 配置可使用以下形式生成容器选项。这里假定 agentcluster 和 bundle 已由宿主 flake 提供。

```nix
containers.demo = agentcluster.lib.mkAgentContainer {
  inherit bundle;
  stateVersion = "26.05";
  networkNamespace = "/run/netns/acu-0af70011";
  homePath = "/var/lib/agentcluster/users/alice/demo/home";
  workspacePath = "/var/lib/agentcluster/users/alice/demo/workspace";
  grants.projects = { path = "/srv/alice/projects"; writable = false; };
  # 可选，默认使用原始声明
  # settings = builtins.fromJSON (builtins.readFile ./demo.settings.json);
};
```

宿主提供独立的持久目录、访问权限和已连接网桥的用户网络命名空间。独立使用此适配器不会触发 Rust 的 SQLite 端口预留。目录声明只能使用已授予的引用，读写需要宿主同步授权。此适配器生成软件、基础网络、用户、挂载以及 /etc/agentcluster 下的配置文件，默认关闭自动启动。未支持的端口映射和独立出网策略会被拒绝。

首次 Run 由 Rust 驱动构建 NixOS 系统、创建并启动容器；SQLite 记录 preparing、running、failed、stopped 状态。控制面目前只在 bridge 模式下执行用户工作区绑定、普通环境变量、tmpfs 和 CPU、内存、进程数限制。Codex 通过 [Run 指令接口](../README.md#向-codex-下发指令) 按需启动并使用 Responses 网关。自定义目录挂载、密钥解析、数据库授权、生命周期钩子、根目录只读和存储配额仍未实现；不支持的运行时绑定会在启动时拒绝。

## 抖音数据 Agent 的落地顺序

第一版建议先做授权 API 的固定流程采集器：明确账号、scope、字段、时间窗口，保存游标和去重键；用 Rust 工具实现超时、限流退避和 JSONL 输出，将该工具加入 `software`。开放平台 API 和用户授权范围以官方文档及实际应用权限为准。

第二版再加入受限工具协议：LLM 只能调用预先注册的采集工具，工具接受结构化参数，不直接执行模型生成的 shell；执行器读取运行时凭证，并将真实结果反馈给模型。只安装 curl/jq 或浏览器不会建立这条工具调用链。

第三版加入任务队列、checkpoint、预算、并发限额和数据存储。需要浏览器工作流时，把浏览器、驱动、字体和适配器全部声明进 Nix，运行状态及登录凭证留在实例侧；根据负载配置容器资源。当前共享内核容器不能提供不可信代码所需的强隔离。

## 参考

- Flake 分发与锁定：https://nix.dev/concepts/flakes
- 二进制缓存：https://wiki.nixos.org/wiki/Binary_Cache
- 抖音授权与 scope：https://partner.open-douyin.com/docs/resource/zh-CN/dop/ability/user-authorization/solution
