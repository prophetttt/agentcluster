# 0007 每个用户一个 IPv4，Agent 声明监听端口

2026-12-23 修订。单机部署共用一座 br-agent。用户首次启动时获得一个私有 IPv4，所有属于该用户的 Agent 容器加入同一网络命名空间，共用一对 veth。容器仍各自拥有文件系统、进程、资源限额和 Run 凭证。

```text
br-agent 10.247.0.1/24
  ├─ Alice 10.247.0.17    开发 Agent TCP 8080，评审 Agent TCP 8081
  └─ Bob   10.247.0.18    开发 Agent TCP 8080
```

## 分配与回收

1. 管理员通过用户网络接口指定 /32，或由控制进程从专用 AGENTCLUSTER_IP_POOL 分配。tenant_networks 保存固定归属。容器接口沿用宿主网桥的前缀，默认路由经网桥地址。地址池不得与 DHCP、宿主或其他服务重叠。
2. 调度器在一个 SQLite 写事务中确认用户、项目、蓝图版本和容量。创建实例时按 tenant_id、protocol、port 在 instance_ports 预留端口。重复声明在导入时拒绝。同一用户的其他实例已预留该端口时返回 HTTP 409，包括同一蓝图的并行扩容。可选用其他端口，或等待原实例回收。不同协议独立计数。
3. [Rust 驱动](../../src/instance_runtime/user_network.rs)配置网络，再通过 [NixOS 容器启动脚本](https://github.com/NixOS/nixpkgs/blob/master/nixos/modules/virtualisation/nixos-containers.nix) 的 NETWORK_NAMESPACE_PATH 让容器加入已有命名空间。交付凭证前核对 Leader 网络命名空间。宿主应安装 iproute2。容器关闭 DHCP 和独立防火墙。
4. 空闲容器继续持有端口。销毁确认或实例失败后释放端口。最后一个容器退出后清理空命名空间，用户 IP 保留至管理员释放。1000 个活跃用户各运行三个容器时需要 1000 对 veth、3000 个容器。地址容量取决于累计保留的用户数，/24 无法承载上千个用户。

## 安全边界

跨用户复用同一个实例的 shared 策略已废弃并移除。per-user 允许同一用户在相同项目、相同版本下串行复用自己的空闲实例，per-task 还要求任务一致。每个实例同时最多执行一个 Run，参见 [ADR 0005](0005-isolate-work-instances-and-coordinate-handoffs.md)。

同用户容器共享 localhost，应用仍需鉴权。声明端口仅用于调度，服务必须自行监听声明的端口。未声明的监听和系统服务也可能发生冲突。受信任的蓝图才能上线。桥端口隔离不能替代宿主防火墙，部署时还需限制宿主转发、IPv6、管理端口和外网访问。Gateway 继续通过 Run Token 鉴权。外部预览入口需要独立授权，当前不自动发布端口。
