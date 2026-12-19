# agentcluster

基于 NixOS 原生 `nixos-container` 的 Agent 集群初始实现。

```text
客户端 → 网关 :8080 → agent-1 / agent-2 :8081 → OpenAI 兼容 LLM
       ←           SSE 流逐块返回             ←
```

网关按请求轮询分流，`X-Agent-ID` 可指定容器。每个容器有独立网络、持久工作目录和 LLM 配置。当前 Agent worker 是流式 LLM 适配器；自主工具调用、调度队列、健康感知路由、会话粘性、并发限额和扩缩容属于后续工作。`/healthz` 仅表示进程存活。

## 本地运行

启用 Nix `nix-command flakes` 后，在项目目录分别启动三个终端：

```sh
nix develop path:.
AGENT_ID=agent-1 python3 agentcluster/server.py worker --port 8081
```

```sh
nix develop path:.
AGENT_ID=agent-2 python3 agentcluster/server.py worker --port 8082
```

```sh
nix develop path:.
AGENTCLUSTER_AGENTS='{"agent-1":"http://127.0.0.1:8081/v1","agent-2":"http://127.0.0.1:8082/v1"}' python3 agentcluster/server.py gateway
```

发送请求：

```sh
curl -N http://127.0.0.1:8080/v1/chat/completions \
  -H 'Content-Type: application/json' -H 'X-Agent-ID: agent-1' \
  -d '{"model":"mock","messages":[{"role":"user","content":"你好"}],"stream":true}'
```

未配置 `LLM_BASE_URL` 时 worker 返回 mock SSE。真实供应商配置使用包含 `/v1` 的基础地址，例如 `LLM_BASE_URL=https://api.openai.com/v1`，并设置 `LLM_API_KEY`；请求中的 model 使用供应商实际支持的名称。

## 接入 NixOS

在宿主机 flake inputs 中添加本项目，然后把以下模块加入目标 `nixosSystem.modules`：

```nix
inputs.agentcluster.nixosModules.default
./agentcluster-host.nix
```

`agentcluster-host.nix` 参考 [nix/example.nix](nix/example.nix)。修改出口网卡和容器 IP，确保与现有网段无冲突。
真实 LLM 模式下，为每个 Agent 设置 `environmentFile`，指向宿主机运行时文件，如 `/etc/agentcluster/agent-1.env`，内容：

```dotenv
LLM_BASE_URL=https://api.openai.com/v1
LLM_API_KEY=replace-at-runtime
```

文件应仅 root 可读（0600），不要通过 Nix 文本生成密钥；文件以只读形式挂载进对应容器。更换文件后重启对应 worker/容器。配置部署后由 `nixos-container list`、`nixos-container status agent-1` 和 `journalctl -u agentcluster` 检查状态。
先执行 `nixos-rebuild build --flake <宿主机 flake>#<主机名>` 审核构建，再由管理员部署。

网关默认绑定 `127.0.0.1`，不开放宿主机入站端口。远程使用需添加认证和 TLS 反向代理，关闭代理响应缓冲。容器通过 NAT 访问供应商；容器 IP 可由宿主机及相邻容器访问。共享内核容器不适合直接执行不可信代码。

## 验证

```sh
nix develop path:. --command python3 -m unittest discover -s tests -v
nix flake check path:.
```

测试覆盖轮询、指定路由、未知 Agent、SSE、非流式响应、两级代理、无效 JSON 和上游不可用。Nix 构建不等同于容器启动验证，仍需在目标 NixOS 宿主机检查网络与服务。

原生容器配置参考：[NixOS 官方手册](https://nixos.org/manual/nixos/stable/#ch-containers)、[NixOS Containers Wiki](https://wiki.nixos.org/wiki/NixOS_Containers)。
