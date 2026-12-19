# Agentcluster 项目约定

## 目标
以 NixOS 为底座，使用原生 nixos-container（systemd-nspawn）提供 Agent 工作环境；由宿主机网关将 OpenAI 兼容 LLM 请求分流到容器，容器再调用 LLM 服务，并将 SSE 增量返回客户端。

## 架构和边界
- `flake.nix`：工具包、开发环境和测试；提交生成的 flake.lock。
- `nix/module.nix`：宿主机网关、容器、独立网络、systemd 服务。
- `agentcluster/server.py`：gateway / worker 两种角色；Python 标准库实现。
- 每个请求仅分配一个 Agent；支持轮询和 X-Agent-ID 指定路由。流开始后不自动重试，避免重复生成。
- 当前 worker 为 LLM 代理适配器，mock 模式可演示链路；工具执行循环、任务队列、会话持久化和动态扩缩容尚未实现。

## 实现约定
- 保持 SSE 增量转发，不整段缓存、不修改供应商数据帧。客户端断开后关闭上游。
- 不将 API key 写进 Nix 表达式或 Nix store，不记录请求内容、密钥和完整响应。
- 网关默认仅监听 loopback。需要远程访问时通过有认证和 TLS 的反向代理接入。
- 容器工作目录为 /var/lib/agentcluster；服务用非 root 动态用户运行。
- NixOS 容器共享宿主机内核，不能作为执行不可信代码的强隔离边界。
- 修改网络、挂载和服务权限时，在文档说明影响；不自动执行 nixos-rebuild switch。

## 验证
```sh
nix develop path:. --command python3 -m unittest discover -s tests -v
nix flake check path:.
```
Nix 必须开启 `nix-command flakes`。NixOS 模块还需在目标宿主机执行 `nixos-rebuild build`，并验证容器启动、DNS、NAT 和真实供应商流式响应。
