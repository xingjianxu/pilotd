# 阶段 0 汇总报告与初始资源验收基准（Issue #6）

- 关联 Issue：#6
- 汇总基线提交：`38f0e0cf7ce9cf4657298f0d0e6aa067212c789c`（`master`，已包含 #1–#5 全部合并提交）
- 依据：`docs/ARCHITECTURE.md` v0.4 第 1、3.2、6.2–6.4、7.2、8.1、10–12 节
- 自动交叉校验脚本：`node scripts/phase0/verify-baseline.mjs`

## 1. 五项前置交付索引与统一实验口径

所有原型均在隔离目录 `/data/pilotd/dev/tmp/<issue>/` 与独立网络命名空间执行；主机统一为 `wks-lab`（Linux `7.3.0` x86_64、`Intel(R) Xeon(R) Gold 6430` 128 逻辑核、503 GiB RAM、`/dev/sdc1` `btrfs`）。

| Issue | PR / 合并提交 | 报告与原始数据 | 核心工具链 / 环境 |
| --- | --- | --- | --- |
| #1 Tonic/TLS/UDS 与单端口分流 | PR #34 / `0c62bd16c2f89e061065cb76ffa724d75252c145` | [phase0-issue-1-transport.md](phase0-issue-1-transport.md) · [JSON](data/phase0-issue-1-results.json) | `rustc 1.99.1`, `protoc 36.2`, `taskset -c 0`, `ip netns` + `tc tbf/netem` |
| #2 SQLite 批写、确认与容量 | PR #35 / `e6f765a036e5908424b48f0a4530ebcc1d381f61` | [phase0-issue-2-sqlite.md](phase0-issue-2-sqlite.md) · [JSON](data/phase0-issue-2-results.json) | `rustc 1.99.1`, `rusqlite 0.33.0`（SQLite `3.48.0`）, `/dev/sdc1` `btrfs` |
| #3 Conntrack 低频与按需读取 | PR #36 / `e4de83067c136a7471c36695e7644633b437d077` | [phase0-issue-3-conntrack.md](phase0-issue-3-conntrack.md) · [JSON](data/phase0-issue-3-results.json) | `rustc 1.99.1`, 纯 Rust `AF_NETLINK`, `ip netns`, `nf_conntrack_acct=0` |
| #4 Aya 构建、TC 观测与卸载 | PR #37 / `68ed81eb34d673df2eabffc3f044fb58dcf6720f` | [phase0-issue-4-aya-tc.md](phase0-issue-4-aya-tc.md) · [JSON](data/phase0-issue-4-results.json) | stable `1.99.1`（加载器）/ nightly `1.103.0` + `bpf-linker 0.13.0`, 3-netns NAT + `nftables flowtable` |
| #5 `mtone` 表格与 `uPlot` 性能 | PR #38 / `38f0e0cf7ce9cf4657298f0d0e6aa067212c789c` | [phase0-issue-5-web.md](phase0-issue-5-web.md) · [JSON](data/phase0-issue-5-results.json) | Chromium `158.0.8127.107`, React `19.3.1`, `@bixlab/mtone 6.0.2`, `uplot 1.6.32` |

## 2. 分场景初始资源预算与验收阈值

> 原则：**未在目标硬件实测的项目严禁标记为通过**；下表严格区分“阶段 0 主机已测参考值”与“目标平台待复测阈值”。

### 2.1 弱机 `pilotd-agent`（`basic`：仅 `sys` + 基础 `net_if`）

| 指标 | 架构目标 / 初始预算 | 阶段 0 实测参考（#1） | 判定与复测条件 |
| --- | --- | --- | --- |
| 运行时模型 | 默认 Tokio `current-thread` | 比 `multi-thread(2)` 省 256–348 KiB RSS | **已选定**（阻塞采集入有界 `spawn_blocking`） |
| 静态二进制体积 | — | `pilotd-agent-proto` **3.1 MiB**（thin LTO, strip） | 已测参考；阶段 1 核查 `aws-lc-sys` 间接依赖 |
| 常驻内存（RSS） | **10 MiB 量级** | UDS **4.86 MiB** / TLS 15 s 低频 **5.30 MiB** | **主机达标**；待真实 Arch 弱机 30 min 复测 |
| 平均 CPU（单逻辑核） | **< 0.5%** | 短时（8–15 s）低于 10 ms tick 分辨率（`0.00%`） | **待复测**（须 30 min 连续观测，按架构第 12 节） |
| 唤醒次数 | 尽量低频 | TLS 15 s 低频 **1.3 /s**（仅主线程统计） | 待用 `/proc/<pid>/task/*/status` 复测全线程 |
| 入站监听端口 | **严格为 0** | `listening_sockets = 0` | **通过** |
| 断网缓冲 / 队列 | `4 MiB` / `4096 批`（下限 `64 KiB`） | 弱网 512 KiB 快照突增 +3.6 MiB RSS | 阶段 2 验证溢出缺口与在途淘汰 |

### 2.2 网络传输与单端口多协议复用（#1）

| 项目 | 初始约束 / 阈值 | 阶段 0 实测依据 |
| --- | --- | --- |
| 单端口复用 | ALPN `h2` / `http/1.1` + `content-type: application/grpc` 分流 | HTTP/1.1、HTTP/2、WS Upgrade、gRPC 均通过；5 类伪造凭据/证书全部拒绝 |
| 弱网队头阻塞门限 | 上行 `< 2 Mbit/s` 且持续订阅快照时**拆分 `FlowStream` 独立连接** | 1 Mbit/s 上行（40 ms RTT）下 512 KiB@2 Hz 使控制 RTT p50 由 **40.25 ms → 4,109.38 ms（102×）** |
| 常规传输优化 | 显式 `tcp_nodelay(true)`、`hyper_util` `TokioTimer`、快照压缩限频 | TLS 本机 p99 出现 ~40 ms 尖峰（待开启 `TCP_NODELAY` 复测） |

### 2.3 `pilotd-hub` SQLite 存储与提交策略（#2）

| 项目 | 初始预算 / 策略 | 阶段 0 实测依据（SQLite `3.48.0`, `btrfs`） |
| --- | --- | --- |
| 日志与同步 | `journal_mode=WAL`，默认 `synchronous=NORMAL`（可选 `FULL`） | 单批 `NORMAL` p50 **0.06 ms** vs `FULL` **1.68 ms**（此前一次运行 **8.35 ms**）；掉电安全仅 `FULL` 保证 |
| 提交触发 | 常规 `10 s` 定时；补传/压力按 **75% 窗口（24 批）或 `1 s`** 提前提交 | 定时稳态上限 **3.2 批/s**；提前提交实测 `NORMAL` **22,716.2 批/s** / ACK p50 **1.03 ms**，`FULL` **5,953.1 批/s** / **3.58 ms** |
| WAL 控制 | **禁止 `wal_autocheckpoint=0`**，须启用默认/有界周期 checkpoint | 关闭自动 checkpoint 导致 27 tx 后 WAL 达最终 DB **14.1×**（`7.80 MiB` vs `568.0 KiB`） |
| 表结构与单节点容量 | `WITHOUT ROWID` + 整型 `series_id` 字典（热表约 **50 B/行**） | 100 / 500 / 2,000 活跃序列，全保留期（10s/24h + 5m/30d + 1h/1y）含 50% 余量分别约 **184.79 / 936.66 / 3,765.29 MiB/节点** |
| 事务一致性 | 聚合、缺口与 `acked_seq` 同事务提交 | 提交前与提交后回 ACK 前 `abort()`（134）重放均精确收敛 `acked=15, gaps=1, count=96, delta=9600` |

### 2.4 软路由 Conntrack 与可选 eBPF TC（#3、#4）

| 项目 | 初始预算 / 限制 | 阶段 0 实测依据 |
| --- | --- | --- |
| Conntrack 无订阅 | 仅读 sysctl + `IPCTNL_MSG_CT_GET_STATS_CPU`（type `4`），`0` 次全表扫描 | `nf_conntrack_acct=0` 兼容；128 CPU 末轮 **35 µs**（10 轮均值 **39.9 µs**），RSS **2.32 MiB** |
| Conntrack 按需扫描 | 上限 `max_entries=2000`、`max_bytes=512 KiB`、`max_scan_entries=20000`、`timeout_ms=1000`、最小周期 `1000 ms`、并发 `1` | 501 / 2,001 / 5,000 条扫描 **3.55 / 4.71 / 6.75 ms**（2,000 条 IPv4 紧凑估算 `93.75 KiB`）；`permission_denied` / `display_truncated` / `scan_incomplete` 严格区分 |
| eBPF 构建隔离 | 常规 Rust 构建零 eBPF 工具链依赖；`ebpf/` 单独 nightly + `bpf-linker` 构建 | `loader`（stable `1.99.1`）**859.9 KiB**，BPF ELF **8.1 KiB**；无 `CAP_BPF` 明确报 `PermissionDenied` |
| TC 观测点与口径 | **终端归属必须在 LAN 侧采集**；严禁跨 LAN/WAN 叠加；字节含 L2–L4 头（无 FCS） | `lan_ingress` 见 pre-NAT `10.202.1.2`（**10,420 B**），`wan_egress` 仅见 post-NAT `192.0.2.1` |
| 策略标记与卸载边界 | 仅证据充分时归属策略，**`ctmark` 与 `fwmark` 相互独立**；软件 `flowtable` 丢失 `fwmark` 时归 `unknown` | 软件 `flowtable` 下 TC 字节覆盖 100%（`1,063,080 B`），但 **590/592 包（99.987% 字节）丢失 `fwmark`** |
| eBPF 内存预算 | `max_entries` 必须按 `possible_cpus` 核算；监控加载期 `VmHWM` | `4096` 键 `PerCpuHashMap` 在 4 CPU 路由估算 **544 KiB**（128 CPU 宿主 **8.28 MiB**）；Aya 加载器 RSS **17.4 MiB** / 加载峰值 `VmHWM` **30.5 MiB**（需核验 `MemoryMax=64M` cgroup） |
| 安全卸载 | 仅释放本实例 `bpf_link` / 挂载 | Linux `7.3.0` 上 `aya 0.13.1` 走 TCX `bpf_link`；预置第三方 `pref 500 matchall` 过滤器卸载后完整保留 |

### 2.5 Web 前端与单二进制内嵌（#5）

| 项目 | 选型 / 阈值 | 阶段 0 实测依据（Chromium `158`） |
| --- | --- | --- |
| 高频连接表 | **`@bixlab/mtone` 原生 `DataTable virtual`**（不引入 `@tanstack/react-table`） | 2,000 行整表替换 **33.3 ms** / DOM **298** / Heap **27.05 MiB**（比未虚拟化 2,000 行快 **22.9×**、DOM 少 **101×**） |
| 暂停 / 恢复 | 单槽位覆盖，丢弃过期帧，零排队堆积 | 冻结 `#100` 推入 15 帧丢弃 14 帧，筛选正常，图表持续更新，恢复直切 `#115` |
| 实时图表 | `uPlot` 独立 chunk + `ResizeObserver` + `setCursor` 同步 + `tabular-nums` | 双图 `setData` **< 0.1 ms**；8,760 点视图 **83.0 ms**；联动游标同步（`synced=true`）；缩放 `680 → 340 → 680 px` |
| 静态资源体积门限 | `rust-embed` 内嵌前必须处理 Shiki 语言包体积 | 核心产物 gzip 仅 `296.5 / 48.0 / 22.6 KiB`，但 `@bixlab/mtone 6.0.2` 间接引入 `@shikijs/langs` 产生 **263 个懒加载 chunk（7.83 MiB）** |

## 3. 平台不支持/超出预算项、降级办法与待复测清单

以下事项在阶段 0 主机环境**未测或存在约束**，均**不得当作已通过**；已列出降级方案与进入对应阶段的前置复测条件：

| 类别 | 未测 / 受限项 | 适用平台与降级办法 | 归属阶段与复测条件 |
| --- | --- | --- | --- |
| 弱机开销 | 真实 Arch Linux 弱性能虚拟机 30 分钟低频观测（RSS 中位数/峰值、单核 CPU%、全线程唤醒） | 若 TLS `current-thread` 仍超预算，维持 `basic` 清空 Capabilities 并增大基准采集间隔至 30–60 s | 阶段 1 结项前（#13） |
| 传输延迟 | 显式 `tcp_nodelay(true)` 复测、Hub 端 `FlowStreamAck` 实收打印、生产 20 s/45 s keepalive NAT 半开检测、弱网拆分 `FlowStream` | 弱网 `< 2 Mbit/s` 降频快照（`<= 0.5 Hz` / `<= 64 KiB`）或拆分独立连接 | 阶段 1 / 2 |
| 存储介质 | 软路由 SSD/eMMC 上 `FULL` fsync 尾延迟与掉电回滚、多节点并发读写 checkpoint 阻塞、纯 `1 s` 定时器触发、`series_dict`/小时表容量 | 默认 `NORMAL` + 重连回退缺口告警；需要掉电保证的节点按配置切 `FULL` 并增大批提交 | 阶段 1 / 2 |
| Conntrack | 高并发 `iperf3` 转发与扫描并发尾延迟、TCP 多状态 + IPv6/NAT 映射（`AF_UNSPEC`）、运行时 `recv_timeout`/`ENOBUFS` 与撤权停止循环 | 无权限或关闭 `nf_conntrack_acct` 时降级为 sysctl 容量（无明细/无字节估算）；中断标 `scan_incomplete` | 阶段 3（#22/#23/#29） |
| eBPF & 卸载 | 物理网卡硬件 Flow Offload 绕过 TC、线速吞吐/尾延迟、PPPoE/WG/VLAN 实包、`MemoryMax=64M` cgroup 与 `VmHWM`（30.5 MiB）优化、`< 6.6` 传统 `clsact` 卸载、`flowtable` 下策略标记缺失 | 硬件/软件卸载导致不可见时明确报告覆盖未知或策略归 `unknown`；挂载失败降级为 `UNSUPPORTED`/`DEGRADED` 不阻断基础监控 | 阶段 3（#25/#26/#29） |
| Web 前端 | 弱设备/CPU 4× 节流 30 分钟长稳 GC、100k 点缩放、真实 WS 慢客户端断流、`MtoneProvider` 根背景同步、X 轴 `HH:MM:SS` 格式、`@shikijs/langs` 剥离 | 启用 `DataTable virtual` 为默认实现；`MtoneProvider` 外层包裹全屏背景；构建侧剔除未使用 Shiki 语言包 | 阶段 1 / 2 / 3 |

## 4. 进入阶段 1 的准入结论

- **技术路线全部验证可行**：Tonic/TLS 1.3/UDS 单端口分流、SQLite WAL 批写与崩溃幂等确认、纯 Rust `AF_NETLINK` 零 fork Conntrack 读取、解耦 Aya CO-RE eBPF 构建与 TC 观测、以及 `@bixlab/mtone` `DataTable virtual` + `uPlot` 均已由隔离原型与真实数据证实。
- **准入条件**：允许立即进入阶段 1 基础监控开发；阶段 1 必须同步落地本报告第 2–3 节标明的工程避坑项（`current-thread`、`tcp_nodelay(true)`、`TokioTimer`、`series_dict` + 有界 `wal_autocheckpoint`、`MtoneProvider` 根背景与 `@shikijs/langs` 体积处理），并在真实 Arch Linux 弱机与软路由上按第 3 节清单补齐物理实测。
