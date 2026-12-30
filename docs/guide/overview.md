# 项目概览

`pilotd` 是一套面向 **Arch Linux 软路由与多节点 Linux 主机** 的轻量级分布式性能监控 Web 系统，由两个独立二进制组成：

- **`pilotd-hub`**：中心汇总节点，提供单端口 HTTP 复用服务（Agent gRPC、Web REST、WebSocket）、SQLite WAL 分层降采样存储，以及通过 `rust-embed` 内嵌的预压缩 Web 前端。
- **`pilotd-agent`**：轻量级常驻采集节点（Tokio `current-thread` 运行时），主动向 Hub 发起 UDS 或明文 HTTP/2 连接，也可通过 HTTPS 反向代理接入，不在本机监听任何网络端口。

初次使用请先[安装组件](./installation.md)，再[启动 Hub 并接入 Agent](./quick-start.md)。完整权威设计见 [系统架构设计](/ARCHITECTURE)。

## 核心设计红线

依据架构设计第 1 节，`pilotd` 全链路遵循以下硬约束：

1. **极低资源占用**：弱性能虚拟机处于常规监控时，`pilotd-agent` 常驻内存（RSS）控制在 10 MB 量级，单核平均 CPU 占用目标低于 0.5%。
2. **零外部进程派生**：所有指标均通过 `/proc`、`/sys`、Netlink、systemd D-Bus、Socket、受限本地文件与可选 eBPF 获取，禁止周期性 `fork` 外部命令行工具（如 `ip`、`ss`、`conntrack`、`ping`）。
3. **本机授权**。系统服务默认开放监控、启停和日志。可在 Agent 上按名称或通配符排除，也可分别限制启停和日志。Hub 可以在 Agent 本地策略范围内下发采集周期、申请实时监控租约与订阅明细，协议不定义任何通用命令执行 RPC。监测开关默认允许，主动探测仍需配置本机目标，eBPF 需要可用的观测点和系统权限。
4. **低写入放大**：高频实时指标与瞬时连接快照仅驻留内存；SQLite 以批量事务写入聚合桶、缺口与累计确认进度。
5. **按职责选取网络数据源**：接口与拓扑保留原生系统接口；Conntrack 在常规监控下提供容量和异常统计，按需提供连接明细；终端、策略及本机服务流量统一由本地授权的 eBPF 计量，不做 Conntrack 字节估算回退。

## 三种运行档位（Profile）

`pilotd-agent` 根据本地 `agent.toml` 中的 `[policy]` 字段自动推导运行档位（对应 `AgentConfig::profile_name()`）：

| 档位 | 触发条件 | 常规监控周期 | 建议 Linux Capabilities |
| :--- | :--- | :--- | :--- |
| `basic` | 未开启任何增强策略 | `30000 ms` | 空（`CapabilityBoundingSet=`、`AmbientCapabilities=`） |
| `router` | `allow_conntrack_details = true` 或 `probe_targets` 非空（且未开启 eBPF） | `30000 ms` | `CAP_NET_ADMIN`（WireGuard / ctnetlink）、按需 `CAP_NET_RAW`（原始 ICMP） |
| `router-ebpf`（默认策略） | `allow_ebpf_tc`、`allow_ebpf_cgroup`、`allow_domain_tracking` 任一为 `true` | `30000 ms` | `CAP_NET_ADMIN CAP_NET_RAW CAP_BPF CAP_PERFMON` |

所有档位沿用相同的采集默认值。档位不会自动授予 Linux Capabilities。

## 常规监控与实时监控

- **常规监控** 默认每 30 秒采集一次。Agent 按这个周期生成历史记录，断线时只缓冲常规数据。
- **实时监控** 默认每秒更新。Web 只为正在查看的模块申请订阅。多个页面共享同一模块的采集结果，最后一个订阅结束后恢复常规监控。
- 两种周期都可[按模块设置](../reference/agent-config.md#collector)，并受本机和模块最短周期限制。实时监控期间，历史记录仍按常规周期生成。

## 采集模块与非阻断降级

所有采集能力实现统一 `Collector` Trait，缺失权限或内核能力不支持时自动报告 `unauthorized`、`unsupported`、`permission_denied` 或 `degraded`，绝不阻断 Agent 启动：

| 模块 ID | 数据源 | 本地策略开关 | 权限与降级行为 |
| :--- | :--- | :--- | :--- |
| `sys` | `/proc/stat`、`/proc/softirqs`、`/proc/meminfo`、`/proc/loadavg`、`hwmon`、systemd D-Bus | 默认允许 | 无需额外 Capabilities；单项源不可读时保留其余指标 |
| `net_if` | Netlink 与 sysfs（可选 WireGuard、路由、邻居、PPPoE/VLAN） | 默认允许 | 基础速率无需特权；WireGuard 增强项按需 `CAP_NET_ADMIN` |
| `conntrack` | sysctl `nf_conntrack_count`/`max`、ctnetlink 每 CPU 统计、按需快照 | 明细需 `allow_conntrack_details` | 不依赖 `nf_conntrack_acct`；未授权时仅回报容量与异常统计 |
| `lan_clients` | eBPF TC、邻居表及可选 DHCP 租约 | 依赖 `allow_ebpf_tc` | 未授权时报 `unauthorized`；无 Conntrack 字节估算回退 |
| `dae` | 本机回环原生 API | 需启用 `[dae].enabled`，明细另需 `allow_details` | [代理节点和出站观测](./dae)，无须额外内核权限。按需快照独立于历史采集，不申请实时租约。 |
| `probe` | 异步 Socket（ICMP / TCP / DNS） | 需非空 `probe_targets` 白名单 | TCP/DNS 无需特权；原始 ICMP 需 `CAP_NET_RAW` |
| `ebpf_net` | 纯 Rust Aya TC（LAN/WAN）与 `cgroup_skb` | `allow_ebpf_tc` / `allow_ebpf_cgroup` | 挂载失败、撤权或无 `CAP_BPF`/`CAP_PERFMON` 时独立降级 |
| `domain_attr` | DNS 应答与 TLS ClientHello SNI（来自可用观测点） | `allow_domain_tracking` | 证据不足归 `unknown`，长尾归 `other`；撤权即刻清空缓存 |

## 数据质量与覆盖状态语义

Web 控制台与 API 严格区分以下状态，避免将缺失或未授权数据误画为零值：

- **真实零值**：`quality = ok` 且带有显式 `0` 数值。
- **无数据**：`quality = no_data`（数值省略，例如分母为零的 `loss_ppm` 或归属覆盖率）。
- **未授权 / 权限不足 / 不支持 / 降级 / 失败**：对应 `ModuleState`（`unauthorized`、`permission_denied`、`unsupported`、`degraded`、`error`）。
- **覆盖不完整 / 未知**：`coverage = partial` 或 `unknown`（例如 Conntrack 扫描达到上限或 `flowtable` 卸载导致部分 `fwmark` 不可见）。
- **缺口 / 时钟异常 / 计数重置**：`gap`、`clock_anomaly`、`counter_reset`，前端断点不插值。
