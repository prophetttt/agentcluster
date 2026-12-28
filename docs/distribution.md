# 环境定义和分发

环境由单个 `agent.nix` 声明。只接受 schemaVersion 2。控制面保管完整版本，节点按声明摘要校验 revisionId，复用已构建的 Nix 系统。一个 Run 始终分配一个新容器。

```nix
{ pkgs, ... }:
{
  schemaVersion = 2;
  metadata = { name = "media"; version = "1.0.0"; };
  software = with pkgs; [ ffmpeg yt-dlp jq curl python3 ];
  stdioMcp = [ ];
}
```

使用 `agentcluster pack environments/media` 输出 JSON，作为 [环境创建请求](api/openapi.json) 的 package。可以直接给出 agent.nix 路径。打包命令不遍历其他文件。角色指令和 Skills 由 Harness 单独管理。

`software` 使用顶层 pkgs 属性。可选的 `network.dns` 接受 IP 地址数组。`stdioMcp` 为固定程序列表，每项包含 name、package、executable 和可选的 args。见 [JSON-RPC 探针](../tests/nix/environment/agent.nix)。`shell` 是保留名。所有参数都视为公开数据，不允许夹带个人凭证。

Nix flake 暴露 `lib.mkEnvironment { inherit pkgs; } definition`。Rust 静态解析上载的声明，在固定的 flake 中构建环境。宿主机配置和权限由节点控制。详见 [ADR 0017](adr/0017-stateless-execution-environments.md) 和 [工作区](append-only-workspaces.md)。
