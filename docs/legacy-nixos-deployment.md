# 旧版静态 NixOS 部署

此文档描述当前静态原型的可用部署方式，不是网页动态管理的目标入口。它要求在 `services.agentcluster.agents` 中逐个声明容器，并通过 NixOS 重建更新实例。当前也没有同时运行的动态 Agent 配置库。

需要网页创建/删除的用户请先参阅 [实现状态](../README.md#实现状态) 和 [动态管理设计](dynamic-agent-management.md)；动态管理尚未实现。


宿主机 flake 添加本项目 input，然后在目标主机的 `modules` 中导入：

```nix
inputs.agentcluster.nixosModules.default
({ ... }: {
  services.agentcluster = {
    enable = true;
    externalInterface = "ens3"; # 修改为实际出口网卡
    agents.dy-1 = {
      hostAddress = "10.231.1.1";
      address = "10.231.1.2";
      profile = inputs.agentcluster.packages.${system}.douyin-agent;
      environmentFile = "/etc/agentcluster/dy-1.env";
    };
  };
})
```

这里 `system` 是宿主机 flake 中定义的平台，例如 `aarch64-linux`。网段需避免冲突。更多基础配置见 [nix/example.nix](../nix/example.nix)。不设置 profile 时保持普通 worker 行为。

运行时环境文件（宿主机 root 所有，0600）示例：

```dotenv
LLM_BASE_URL=https://api.openai.com/v1
LLM_API_KEY=replace-at-runtime
```

密钥不放进 Nix 表达式、skill、Git 或 store。环境文件只读挂载进容器，修改后重启容器中的 worker。宿主机网关默认监听 `0.0.0.0`；启用 NixOS 模块后默认放行网关端口；设置 `services.agentcluster.openFirewall = false` 可关闭自动放行。通过反向代理接入时配置认证与 TLS，并禁用代理响应缓冲。容器通过 NAT 出网，工作目录 `/var/lib/agentcluster` 持久保存；NixOS 容器共享内核。

先用 `nixos-rebuild build --flake <宿主机flake>#<主机名>` 检查，审核后由管理员部署。检查状态：`nixos-container list`、`nixos-container status dy-1`、`journalctl -u agentcluster`。

