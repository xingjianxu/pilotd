# 阶段 0 验证报告：Issue #4 — Aya 构建、TC 流量计量观测点与卸载覆盖

- 关联 Issue：#4
- 依据：`docs/ARCHITECTURE.md` v0.4 第 1、2.3、5.1、6.2、10–12 节
- 原始数据：[phase0-issue-4-results.json](data/phase0-issue-4-results.json)
- 原型代码：`prototypes/phase0-ebpf/`（`common/`、`ebpf/`、`loader/`）
- 复现脚本：`scripts/phase0/run-issue-4.sh`

## 1. 测试环境与工具链

| 项目 | 实测值 |
| --- | --- |
| 主机与内核 | `wks-lab` / Linux `7.3.0` x86_64（128 逻辑核，`/sys/kernel/btf/vmlinux` **5.4 MiB**，`unprivileged_bpf_disabled=2`） |
| 基础构建工具链 | `rustc 1.99.1`（stable，无需 eBPF 工具链）→ `pilotd-ebpf-loader-p0` **880,504 B（859.9 KiB）** |
| 专用 BPF 工具链 | `rustc 1.103.0-nightly (33686a574)` + `rust-src` + `clang 21.1.8` + `bpf-linker 0.13.0`（`nix-shell` + 隔离 `RUSTUP_HOME`）→ `pilotd-ebpf-p0` **8,312 B（8.1 KiB）** |
| 隔离拓扑 | 3 个 `ip netns`：`pilotd-p0-ebpf-lan`（`10.202.1.2/24`, `fd00:202:1::2/64`）⇄ `pilotd-p0-ebpf-rtr`（NAT masquerade + `meta mark set 0x1234` + `ct mark set 0x5678`）⇄ `pilotd-p0-ebpf-wan`（`192.0.2.2/24`, `fd00:202:2::2/64`） |
| 基线提交 | `e4de83067c136a7471c36695e7644633b437d077` |

## 2. 验收场景与实测结果

### 2.1 基础构建 vs 专用 BPF 构建与权限失败条件

| 检查项 | 命令 | 结果 |
| --- | --- | --- |
| 基础构建（无 eBPF 工具链） | `cargo build --release`（`loader/`，stable） | 通过（15.78 s，零告警，产物 859.9 KiB） |
| 专用 BPF 构建 | `cargo +nightly build --release --target bpfel-unknown-none -Z build-std=core`（`ebpf/`） | 通过（14.87 s，零告警，产物 8.1 KiB） |
| 无 `CAP_BPF` / `CAP_NET_ADMIN` 加载失败 | 普通用户执行 `pilotd-ebpf-loader-p0` | 明确报错：`MapError(CreateError { name: "FLOW_MAP", os error 1: Operation not permitted })` |

> 架构 2.3 节验证通过：`ebpf/` 与常规 Rust 构建完全解耦，不含 eBPF 工具链的环境仍可正常编译基础目标。

### 2.2 已知字节 IPv4 NAT、IPv6、`fwmark` 与 `ctmark` 核对（`flowtable` 关闭）

发送 **10 × 1,000 B** IPv4 UDP（理论 L2–L4 帧长 `14+20+8+1000 = 1,042 B/包`，10 包共 **10,420 B**）与 **10 × 1,000 B** IPv6 UDP（理论 `14+40+8+1000 = 1,062 B/包`，10 包共 **10,620 B**）：

| 流量 | 观测点（Hook） | 源 IP → 目的 IP | `skb->mark`（`fwmark`） | 包数 / 字节 | 核对结论 |
| --- | --- | --- | --- | ---: | --- |
| IPv4 UDP（NAT 前） | `lan_ingress` | **`10.202.1.2`** → `192.0.2.2` | `0x0` | 10 / **10,420 B** | 字节精确匹配；保留真实终端内网 IP；位于 netfilter prerouting 前故无 `fwmark` |
| IPv4 UDP（NAT 后） | `wan_egress` | **`192.0.2.1`** → `192.0.2.2` | **`0x1234`** | 10 / **10,420 B** | 字节精确匹配；源 IP 已被 SNAT 改写；可见 `fwmark=0x1234`，**不可见 `ctmark=0x5678`** |
| IPv6 UDP | `lan_ingress` | `fd00:202:1::2` → `fd00:202:2::2` | `0x0` | 10 / **10,620 B** | 字节精确匹配；完整保留 IPv6 源/目的地址 |
| IPv6 UDP | `wan_egress` | `fd00:202:1::2` → `fd00:202:2::2` | **`0x1234`** | 10 / **10,620 B** | 字节精确匹配；可见 `fwmark=0x1234` |
| IPv4 ICMP（ping） | `lan_ingress` / `wan_egress` | `10.202.1.2` / `192.0.2.1` → `192.0.2.2` | `0x0` / `0x1234` | 20 / 1,960 B | 同一转发包在 LAN 与 WAN 双端重复出现，**严禁跨设备叠加** |

**观测点边界结论**：
1. **终端归属必须在 `veth-lan`（LAN 侧）采集**：`wan_egress` 仅能看到 masquerade 后的公网 IP，无法区分终端。
2. **策略标记（`fwmark`）与 `ctmark` 相互独立**：`lan_ingress` 先于 netfilter 运行，`skb->mark` 始终为 `0x0`；`wan_egress` 虽可见 `fwmark=0x1234`，但 `ctmark=0x5678` 不会自动反映在 `skb->mark` 中，且 **software flowtable 会绕过 mangle 导致后续包丢失 `fwmark`（见 2.3）**。
3. **字节口径**：`ctx.len()` 含 Ethernet 头（14 B）及 VLAN/IP/L4 头，不含物理 FCS；报告中须标明该口径。

### 2.3 软件卸载（`nftables flowtable`）、安全卸载与资源开销

启用 `nftables` 软件 `flowtable`（`devices = { veth-lan, veth-wan }`，`meta l4proto tcp flow add @ft`），从 LAN 向 WAN 发送 **1,024,000 B** TCP 净荷：

| 观测点 | `skb->mark` | 包数 | TC 计入字节 | 占比说明 | 关键发现 |
| --- | --- | ---: | ---: | ---: | --- |
| `lan_ingress` | `0x0` | 592 | **1,063,080 B** | 相对净荷 +3.82% | 软件卸载下字节覆盖完整（GSO 超包平均 1,796 B/包） |
| `wan_egress` | **`0x1234`** | **2** | **140 B** | 占出向 TC 0.013% | 仅建连前 2 包经过 `nft` mangle |
| `wan_egress` | **`0x0`** | **590** | **1,062,940 B** | 占出向 TC 99.987% | **软件 `flowtable` 绕过 mangle，导致 `fwmark` 丢失！** |

- **实例级安全卸载**：加载前在 `veth-lan ingress` 预置第三方过滤器 `pref 500 matchall action ok`，`drop(bpf)` 后 `tc filter show dev veth-lan ingress` 与挂载前**逐字符完全一致**（仅清理本实例挂载）。注意 Linux 7.3.0 上 `aya 0.13.1` 默认走 **TCX `bpf_link`**（`>= 6.6`），而非传统 netlink `clsact` 过滤器；`< 6.6` 兼容卸载路径及 `bpftool net show` 直接核验 TCX 挂载/卸载列表将在阶段 3 补充。
- **内存与延迟**：
  - `FlowKey` = 40 B，`FlowStats` = 16 B/CPU，`MAX_FLOW_KEYS` = 4,096。
  - **Per-CPU Map 估算内存**：128 CPU 宿主为 **`8.28 MiB`**（`4096 × (40 + 16×128 + 32) = 8,683,520 B`）；同配置在 4 CPU 软路由上仅 **`544 KiB`**（必须按 `possible_cpus` 核算预算）。
  - **用户态加载器**：`VmRSS = 17.4 MiB`（`17,824–17,836 KiB`），`VmHWM = 30.5 MiB`（`31,224–31,228 KiB`，加载 ELF/BTF 时峰值；阶段 3 须验证 64 MiB cgroup 限额下的加载峰值）。
  - **延迟（`ping` 20 包）**：基线 avg `0.018 ms`（max `0.077 ms`），TC 挂载 avg `0.018 ms`（max `0.050 ms`），`flowtable` 开启 avg `0.020 ms`（max `0.069 ms`）。

## 3. 未覆盖项与后续验证

1. **硬件 Flow Offload（NIC 驱动 / ASIC 卸载）与物理转发吞吐/尾延迟压测**：`veth` 虚拟接口不支持硬件卸载，高 pps 线速吞吐与尾延迟须在真实软路由硬件上复测（阶段 3）。
2. **PPPoE / WireGuard / VLAN（802.1Q / 802.1ad）实包封装字节核对**：BPF 代码已支持 802.1Q/802.1ad 标签跳过，本次未在拓扑中发送带标签或 PPPoE/WG 流量。
3. **cgroup 内存实测与 `loader` 加载期 `VmHWM`（30.5 MiB）优化**：需在 `MemoryMax=64M` 的真实 systemd unit 中验证并评估精简 ELF/释放解析缓冲。
4. **`bpf_conntrack` / `bpf_skb_ct_lookup` 或其他策略标记来源验证**：鉴于 software flowtable 导致 `fwmark` 丢失，阶段 3 需明确标记丢失时归入 `unknown` 或评估替代方案。
