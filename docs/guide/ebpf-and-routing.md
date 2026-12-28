# 软路由观测、主动探测与 eBPF

本文说明如何在 Arch Linux 软路由上按需启用增强观测能力，以及各数据源的权限要求与覆盖边界。

## Conntrack 常规监控与按需明细

- **空闲常规监控**：Agent 仅读取 `nf_conntrack_count` / `nf_conntrack_max` 与 ctnetlink 每 CPU 统计（`IPCTNL_MSG_CT_GET_STATS_CPU`），报告 `insert_failed`、`drop`、`early_drop`。无需开启 `nf_conntrack_acct`。
- **按需连接明细**：必须同时满足以下条件才会执行有超时与并发限制的 ctnetlink 扫描：
  1. Agent 允许连接明细（`policy.allow_conntrack_details` 默认为 `true`） 且持有 `CAP_NET_ADMIN`。
  2. 至少有一个 Web 订阅者打开连接流标签页且未暂停。
- **限制与零落盘**：默认最多展示 `limits.max_flow_entries`（`2000`）条且编码不超过 `512 KiB`。截断或扫描中断会分别标记 `display_truncated` 与 `scan_incomplete`。最后一个订阅结束后立即停止扫描并释放各端快照，连接明细全程不写入 SQLite 或日志。

## 主动探测（`probe`）白名单

主动探测仅允许对 Agent 本地 `[policy].probe_targets` 白名单匹配的目标执行。规则在 `crates/pilotd-agent/src/source/probe.rs` 中严格校验，支持三种协议：

| 协议 | 允许规则语法示例 | 权限与说明 |
| :--- | :--- | :--- |
| ICMP | `icmp://192.0.2.1`、`icmp://10.0.0.0/24` | 原始 ICMP 套接字需要 `CAP_NET_RAW`；禁止指定端口 |
| TCP | `tcp://192.0.2.10:443`、`tcp://127.0.0.0/24:*` | 无需额外 Capabilities；必须显式指定端口或 `*` |
| DNS | `dns://192.0.2.53:53/example.com`、`dns://10.0.0.0/8:*/*.example.com`、`dns://127.0.0.1:5353/*` | 无需额外 Capabilities；端口省略时默认 `53`，域名支持精确、后缀 `*.` 与 `*` |

安全约束：
- Hub 下发的探测目标在执行前必须匹配本地白名单。
- 域名目标解析出 IP 后会再次对照规则校验，防止 DNS 重绑定越权探测。
- 并发度、超时与周期探测次数分别由 `[probe]` 中的 `max_concurrency`、`timeout_ms`、`count_per_cycle`、`max_targets` 限制。

## 可选纯 Rust Aya eBPF 构建与计量

常规 Rust 构建（`./scripts/build.sh` 与 `./scripts/check.sh`）**不依赖** eBPF 工具链。需要编译内核态 CO-RE eBPF 字节码时使用独立入口：

```bash
# 需要 nightly Rust、rust-src 与 bpf-linker
./scripts/build-ebpf.sh
```

Arch 包已包含启用 eBPF 的 Agent 和同版本的 `/usr/lib/pilotd/pilotd-ebpf.o`。内核需支持 BTF、TC、BPF ring buffer 和 cgroup v2。缺少权限或内核支持时请查看模块状态。安装包默认仅对回环地址执行 ICMP 自检，其他目标由本机管理员授权。

省略整个 `[ebpf]` 节或设置 `auto_detect = true` 时，Agent 在启动时读取 Netlink 接口、主路由表和可用的 `/proc/net/pppoe` 会话。默认以 `system.slice` 汇总本机服务流量。

- **软路由**开启 IPv4 或 IPv6 转发时，优先选择唯一的 `br-lan*` 或 `lan*` 接口。没有这类名称时，需能确定默认出口，且只有一个可用的以太网、桥、聚合或 VLAN 接口带有直连子网。排除各默认出口、回环、从接口、Netkit 代理口、普通 veth 和已知的 PPPoE 底层接口。即使光猫管理口有私网地址，也不会把活动 PPPoE 会话的底层网口当成 LAN。
- **PPPoE** 使用默认路由的 PPP 接口（如 `ppp0`）作为 WAN。PPP 接口按 IP 层字节计量。匹配转发路径时比较去掉链路层头部后的包长，设备流量仍按 LAN 侧字节统计。代理重建连接时可能无法确定转发出口。
- **普通主机**按默认以太网出口的本机视角统计，发送为上传，接收为下载。除回环外只有一个以太网出口时，即使继承了转发开关也按普通主机处理。没有默认路由时仅在有唯一候选接口时使用它。

无法确定 LAN 时，软路由停止自动挂载 TC。「内网设备」实时页会提示手工指定接口。编辑 `/etc/pilotd/agent.toml`，将 `tc_lan_ifaces` 设为接入终端的接口，将 `tc_wan_ifaces` 设为实际出口，然后重启 Agent。任一列表非空时不会自动补全另一侧。多出口、复杂桥、隧道等场景建议手工配置。拨号重新创建接口或拓扑变更后，请在网络就绪时重启 Agent。新的观测点只影响后续采样，旧记录按原保留期清理。

手工配置示例


```toml
[policy]
allow_ebpf_tc = true
allow_ebpf_cgroup = true

[ebpf]
obj_path = "/usr/lib/pilotd/pilotd-ebpf.o"
tc_lan_ifaces = ["br-lan"]
tc_wan_ifaces = ["ppp0"]
cgroup_paths = ["/sys/fs/cgroup/system.slice/nginx.service"]
max_map_entries = 4096
max_map_bytes = 16777216
```

观测边界与防误判规则：
- **终端归属必须在 LAN 侧采集**：`lan_ingress` 可见 NAT 前真实终端 IP，而 `wan_egress` 仅可见 NAT 后地址。
- **严禁重叠叠加**：禁止将 LAN/WAN 或 `cgroup_skb` 与 TC 对同一流量重复计入总量。
- **策略标记独立性与卸载影响**：数据包 `fwmark` 与 Conntrack `ctmark` 含义相互独立。当启用软件 `nftables flowtable` 或硬件 Flow Offload 导致标记丢失或流量绕过时，需如实标记 `coverage = partial` / `unknown`（可配合 `ebpf.software_offload_active`），不可猜测归属。
- **Per-CPU Map 内存核算**：内存预算须按 `possible_cpus` 计算；异常退出或撤权时仅清理本实例拥有的 `bpf_link`/挂载，保留其他程序过滤器。

## 终端与对端通信

在节点的「网络 → 内网设备」查看流量排行。点击设备进入详情页，查看名称、IP、MAC、网络和收发概览。点击面包屑中的「内网设备」、页面上的「返回设备排行」，或使用浏览器后退，可以回到排行。由排行进入详情时，返回会恢复排行的时间范围、排序和位置。详情地址可直接重新打开。

实时详情中的「转发接口」筛选通信对端，顶部概览始终显示整台设备的流量。点击「设备合计」恢复全部对端。对端支持按 IP 搜索和按流量或速率排序，点击一行会在行下展开该对端的收发速率曲线。切换实时或历史时保留设备和已选对端。历史提供 1、7、30 天，速率按有效观测时段平均，接口筛选仅在实时模式可用。展开「设备身份与策略明细」可查看当前设备的识别依据和策略标记，明细按采集时的地址与策略保留原始身份记录。

- 多出口软路由应在 Agent 的 `[ebpf]` 中同时指定 `tc_lan_ifaces` 与 `tc_wan_ifaces`，例如 `["lan0"]` 和 `["wan0", "wan1"]`，随后重启 Agent。自动探测只选一个默认出口。
- 接口卡片使用 LAN 侧字节。发送方向按实际 TC 出口估算。每个 CPU 只保留最近一个 LAN 包的头部特征，1 毫秒内按入口、协议、目的地址、包长和 TCP/UDP 特征关联，可跨 IPv4 源 NAT。并发、迁核、分片、封装和卸载可能导致漏配或误配。接收方向读取发往 LAN 时的入口接口，允许非对称路由。没有接口证据时，采集时属于本机的对端地址归入「路由器本机地址」，其余归入「未归属」。本机地址包含可能被转发的端口映射。旧 Agent 的记录全部显示为未归属。
- 以终端为视角。LAN 入口的源 IP 是发送终端，出口的目的 IP 是接收终端。对端是同一报文另一端的 IP。网关自身服务、跨网段及外网通信均计入。同网段直连若绕过观测点则不可见。两个受监控 LAN 之间的通信会分别出现在两端的视角下，不能将两端相加当作路由器总流量。组播地址代表整个接收组。
- 实时和历史排行在同一节点内按 MAC 区分设备。同一 MAC 更换 IP、同时使用 IPv4 和 IPv6 或出现在多个 LAN 接口时，只显示一行，列出所选时段内的 IP 和网络。收发量、速率、对端及转发接口均合并统计。同一 IP 被不同 MAC 使用时分列。MAC 未知时按网络和 IP 单列，后续识别出的 MAC 不会回填之前的流量。
- 主机名显示所选区间内最近一次通信时的名称。速率按 TC 实际观测字节和单调时钟间隔计算，包含可见的网络头部。同一轮采样覆盖多个地址或接口时，观测时长只计一次。加密代理或隧道只能显示观测位置可见的地址。
- 常规监控默认每 30 秒读取，内网设备的实时监控默认每秒读取，实际周期受本地配置限制。页面关闭后仍采样。实时显示最新速率和近 15 分钟收发量，Hub 重启后实时窗口重新累积。历史的 1 天使用分钟桶，7 天和 30 天使用小时桶，包含当前未结束的桶。均速为累计字节除以有效观测时间，计入正常空闲，缺失区间留空。
- 本地 `[policy]` 下的 `allow_lan_peers` 默认开启，设为 `false` 可关闭对端上报。需要允许 `allow_ebpf_tc` 并启用 `ebpf_net` 和 `lan_clients`。无需打开连接明细或域名分析。仅升级后采集的对端信息可查询，关闭后已有归档按原保留期清理。
- 对端 IP 属于可识别的网络活动记录。只向可信用户开放 Hub。每节点保留期内最多保存 65,536 个明细组合，超出后新对端归入对应终端的「其他对端」，显示归并次数和收发量。另预留 4,096 个终端归并项，耗尽后新终端按接口归入「其他设备」。实时缓存全局预算 32 MiB，提前淘汰、采集不完整和缺失分片会标记部分覆盖。

登录后通过 `GET /api/v1/nodes/{node_id}/lan_clients/peers` 查询实时数据，在路径末尾追加 `/history?days=1` 查询历史。设备行的 `ips` 和 `scopes` 分别列出所有地址和网络，`ip` 和 `scope` 保留最近一次通信的地址与网络。单独传入 `mac` 查询该设备的所有地址，追加 `peer` 返回该对端曲线。传入 `scope`、`ip` 和 `mac` 可限定单个地址，`mac=unknown` 必须同时指定网络和 IP。设备合计 `device` 和实时接口列表 `interfaces` 独立于分页与搜索。追加 `via=wan0` 筛选列表和曲线，`via=:local` 选择本机地址，`via=` 选择未归属。列表支持 `search`、`sort`、`asc` 和 `offset`，每页 50 条。速率单位为 B/s，流量单位为字节。

## 域名归属估算

在「网络 → 域名流量」查看「域名流量排行（估算）」。已识别但合并显示的「其他域名」计入已归属流量，无法确定域名的流量单列为「未归属」。

域名分析默认允许。以同一 LAN 接口上的 TC 字节增量为分母，上下行共享该接口、客户端和节点下的域名证据，WAN 和 cgroup 不重复计入。首轮建立基线后等待新流量。仅处理单包内可见、最长 2048 字节的 UDP 53 应答与 TCP ClientHello，不重组分片。512 KiB 环形缓冲满时丢弃新证据并记录丢弃数。可用 `policy.allow_domain_tracking = false` 单独关闭。

- 仅提取可见 DNS 应答（含 CNAME 链路）与 TLS ClientHello SNI 证据，按节点、客户端及观测点严格隔离并遵循 TTL 有效期。
- 遇到共享 IP、TTL 过期、加密 DNS（DoH/DoT）、TLS ECH（`0xfe0d`）、QUIC、代理复用或无证据流量时，一律归入 `unknown`。
- 长尾已识别域名合并为 `other` 并标为估算；以同一观测点与时间段的已观测字节为分母单独计算归属覆盖率，分母为零时报告无数据。
- 撤销授权后立即清空内存缓存并停止发射样本，模块回退至 `unauthorized`。
