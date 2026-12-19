# 配置好的 Agent 如何分发

建议采用“版本化 Nix Flake + Agent 包 + NixOS 部署模块 + 二进制缓存”。一个 `agent.nix` 是声明入口，skill 和自研软件仍是独立的可审查文件；构建结果包含它们以及依赖闭包。无需把所有代码塞入单个配置文本。

## 最新目标：软件包与网页运行配置分开

本文下面的宿主机 Flake/NixOS 模块示例描述当前静态原型。用户更新后的目标是 [网页动态管理](dynamic-agent-management.md)：Nix 构建并发布软件/skill/rootfs，网页导入或导出运行配置并调用 driver 创建和删除实例；轻量容器默认 HOST，不需要每增删一个 Agent 就修改宿主机 NixOS 服务。配置导出只含引用和普通配置，不打包 Token、workspace 或 VM 磁盘。原型兼容路径保留到动态 driver 通过验收后再迁移。

## 三个层次

| 层次 | 声明内容 | 更新方式 |
| --- | --- | --- |
| Agent 定义 | 软件依赖、skill、默认提示词、版本 | Git commit / release，锁定 flake input |
| 构建产物 | Rust runtime、工具、manifest、依赖闭包 | Nix build / binary cache / nix copy |
| 部署实例 | 网络模式、动态端口、挂载、env/secretRef、运行后端 | 目标：网页配置库与运行期 driver；当前原型使用 NixOS module |

分发的是可复现运行环境与行为定义，LLM 模型本身和线上数据不包含在包内；模型升级或采样参数变化仍会影响行为。

## 当前项目已实现

- `lib.mkAgent { pkgs; runtime; } definition` 生成 Agent 包。
- `agents/douyin/agent.nix` 声明 curl、jq、skill、提示词、版本。
- 包中 `share/agentcluster/manifest.json` 可检查；包装入口设置 `AGENT_PROFILE` 并启动 Rust worker。
- NixOS Agent 实例的 `profile` 选项选择包，worker 启动时加载 manifest，将 skill 注入 LLM 提示词。容器的服务 PATH 包含所声明的软件。
- `environmentFile` 仅在部署时挂载，未进入 Nix store。每个实例有独立工作目录与容器网络。

## 专业 Agent 与副本路由

同能力副本可放在一个网关后轮询；不同专业 Agent 当前通过 `X-Agent-ID` 显式选择。下一阶段可在 manifest 加入 capabilities、工具协议版本、模型要求和资源需求，再由调度器按能力选择副本；当前网关尚未实现能力匹配和健康感知，应在部署时为不同能力分组。

## 发布流程

1. 开发者修改 Agent 定义或 skill，运行 Cargo 与 Nix 检查。
2. 为每个目标架构构建 runtime 和 Agent 包，并进行真实平台的小范围验收。
3. 发布 Git commit/tag，CI 把完整闭包推送到配置好的 binary cache；部署端预先配置受信任的缓存公钥。
4. 宿主机 Flake 锁定 Agent 的 Git revision 与 nixpkgs，不追踪漂移分支。部署只更新被审核的 input lock。
5. `nixos-rebuild build` 审核生成结果，再部署并执行健康、出网和小样本任务验证；失败时回退到上一代系统配置。

Nix 回滚恢复软件和配置，不会回滚工作目录、外部数据库、线上任务或供应商已执行的操作；这些需另设备份和任务幂等策略。

二进制缓存负责加速分发，不是自动化调度器。第一阶段用宿主机 Flake + SSH 部署即可；主机规模扩大后再引入部署控制器，负责主机清单、分批升级和回滚。当前项目没有实现控制器或缓存基础设施。

## 自建 Agent 仓库

Agent 可以单独放在团队仓库：

```nix
{
  inputs.agentcluster.url = "github:YOUR_ORG/agentcluster";
  inputs.nixpkgs.follows = "agentcluster/nixpkgs";
  outputs = { agentcluster, nixpkgs, ... }: let
    system = "aarch64-linux";
    pkgs = import nixpkgs { inherit system; };
  in {
    packages.${system}.default = agentcluster.lib.mkAgent {
      inherit pkgs;
      runtime = agentcluster.packages.${system}.agentcluster;
    } (import ./agent.nix { inherit pkgs; });
  };
}
```

仓库需提交 flake.lock；发布时部署端应固定 revision。`agent.nix` 可使用 `skills = [{ name = "collector"; path = ./skills/SKILL.md; }];` 与 `software = [ pkgs.curl pkgs.jq myCollector ];`。自研采集器必须是 Nix derivation，并锁定其源代码依赖。

临时转移已构建产物可执行：

```sh
nix build path:.#douyin-agent
nix copy --to ssh-ng://deploy@HOST ./result
```

它只复制闭包，不会创建容器或启用服务。NixOS 部署仍需在目标主机导入模块、设置 profile 和运行时文件。

## 抖音数据 Agent 的落地顺序

第一版建议先做授权 API 的固定流程采集器：明确账号、scope、字段、时间窗口，保存游标和去重键；用 Rust 工具实现超时、限流退避和 JSONL 输出，将该工具加入 `software`。开放平台 API 和用户授权范围以官方文档及实际应用权限为准。

第二版再加入受限工具协议：LLM 只能调用预先注册的采集工具，工具接受结构化参数，不直接执行模型生成的 shell；执行器读取运行时凭证，并将真实结果反馈给模型。只安装 curl/jq 或浏览器不会建立这条工具调用链。

第三版加入任务队列、checkpoint、预算、并发限额和数据存储。需要浏览器工作流时，把浏览器、驱动、字体和适配器全部声明进 Nix，运行状态及登录凭证留在实例侧；根据负载配置容器资源。当前共享内核容器不能提供不可信代码所需的强隔离。

## 参考

- Flake 分发与锁定：https://nix.dev/concepts/flakes
- 二进制缓存：https://wiki.nixos.org/wiki/Binary_Cache
- 抖音授权与 scope：https://partner.open-douyin.com/docs/resource/zh-CN/dop/ability/user-authorization/solution
