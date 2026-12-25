# 阶段 0 验证报告：Issue #3 — Conntrack 低频统计与按需连接读取资源开销

- 关联 Issue：#3
- 依据：`docs/ARCHITECTURE.md` v0.4 第 1、5.1、6.2–6.3、10–12 节
- 原始数据：[phase0-issue-3-results.json](data/phase0-issue-3-results.json)
- 原型代码：`prototypes/phase0-conntrack/`
- 复现脚本：`scripts/phase0/run-issue-3.sh`

## 1. 测试环境与参数

| 项目 | 实测值 |
| --- | --- |
| 主机与内核 | `wks-lab` / Linux `7.3.0` x86_64（128 逻辑核，隔离 `ip netns`：`pilotd-p0-ct-a` / `pilotd-p0-ct-b`） |
| 工具链 | `rustc 1.99.1`、`cargo 1.99.1`、`libc 0.2`（直接 `AF_NETLINK` / `NETLINK_NETFILTER`，零外部命令派生） |
| 产物大小 | `pilotd-conntrack-probe` **385 KiB**（release, thin LTO, strip） |
| 内核计数配置 | 隔离 netns 内显式设置 `net.netfilter.nf_conntrack_acct=0` |
| 基线提交 | `e6f765a036e5908424b48f0a4530ebcc1d381f61` |
| 初始上限 | `max_entries=2000`、`max_bytes=524288`（512 KiB）、`max_scan_entries=50000`、`timeout_ms=2000` |
| 构建命令 | `cargo build --release`（设置 `TMPDIR` / `CARGO_HOME` / `CARGO_TARGET_DIR` 指向 `/data/pilotd/dev/`） |

## 2. 验收场景与实测结果

### 2.1 无订阅低频统计（`nf_conntrack_acct=0`）

| 场景 | 全表扫描次数 | sysctl 读取 | `IPCTNL_MSG_CT_GET_STATS_CPU` | 单次耗时 | RSS / VmHWM | CPU ticks 增量 |
| --- | ---: | --- | --- | ---: | ---: | ---: |
| 特权（隔离 netns，10 轮） | **0** | `count=0`, `max=262144`, `acct=0` | `ok`，回报 **128** 个 CPU，recv `12,820 B` | **35 µs**（末轮；10 轮均值 39.9 µs） | 2,376 KiB | 0 |
| 非特权（无 `CAP_NET_ADMIN`） | **0** | `count=529`\*, `max=262144`, `acct=0` | `permission_denied`（`errno=1 / EPERM`） | 124 µs | 2,380 KiB | 0 |

> \*非特权测试在宿主命名空间执行，读取宿主全局 `nf_conntrack_count=529`（仅数值，无明细）。

**内核头文件核对避坑**：直接核对 Linux headers 7.2 `nfnetlink_conntrack.h`，确认正确枚举值为：
- `IPCTNL_MSG_CT_GET_STATS_CPU = 4`（而非 5，`5` 为 `GET_STATS`）
- `CTA_STATS_INSERT_FAILED = 9`、`CTA_STATS_DROP = 10`、`CTA_STATS_EARLY_DROP = 11`

### 2.2 按需连接扫描缩放（隔离 netns 真实 UDP Conntrack 表）

基线 `ping` RTT（扫描前）：`min/avg/max/mdev = 0.008/0.012/0.048/0.008 ms`。

| 连接数（sysctl） | 总扫描数 | 保留条目 | 编码字节（IPv4 估算 48 B/条） | 原始 Netlink 字节 | 扫描耗时 | `display_truncated` | `scan_incomplete` | RSS / VmHWM | 扫描后 `ping` avg / max\* |
| ---: | ---: | ---: | ---: | ---: | ---: | --- | --- | ---: | ---: |
| 501 | 501 | 501 | 24,048 B | 82,200 B | **3.55 ms** | `false` | `false` | 2,440 KiB | 0.010 / 0.025 ms |
| 2,001 | 2,001 | 2,000 | 96,000 B | 328,216 B | **4.71 ms** | **`true`** | `false` | 2,380 KiB | 0.013 / 0.030 ms |
| 5,000 | 5,000 | 2,000 | 96,000 B | 820,068 B | **6.75 ms** | **`true`** | `false` | 2,448 KiB | 0.011 / 0.030 ms |

> \*`ping` 在单次扫描结束后执行，用于确认无持续阻塞或状态残留；**未**在高速并发转发流量下同步压测尾延迟（见第 3 节未覆盖项）。

- 原始 Netlink 平均约 **164 B/条**（IPv4 UDP、`acct=0`）；使用紧凑二进制估算 48 B/条时，2000 条仅 **93.75 KiB**（96,000 B，远低于 512 KiB 上限；IPv6 估算 80 B/条，2000 条约 156.25 KiB，仍留有充裕余量）。
- 两点斜率估算：从 501 → 5,000 条耗时由 3.55 ms 增至 6.75 ms（截距 ~3.20 ms + 边际 ~0.71 µs/条，主机 Xeon 平台；`max_scan_entries=1000` 单次 1.95 ms 快于首轮 501 条，存在冷启动/预热波动）。

### 2.3 权限不足、显示截断、聚合不完整与释放验证

| 场景 | 状态字段 | `incomplete_reason` | 扫描 / 保留 / 编码字节 | `display_truncated` | `scan_incomplete` | 说明 |
| --- | --- | --- | ---: | --- | --- | --- |
| 无 `CAP_NET_ADMIN` 执行扫描 | `permission_denied` | — | —（`errno=1`） | — | — | 与截断/不完整严格区分，sysctl 容量仍可读 |
| 限制 `max_scan_entries=1000`（表 5,001 条） | `incomplete` | `scan_limit_reached` | 1,000 / 1,000 / 48,000 B | `false` | **`true`** | 明确标记聚合不完整并立即停止 dump |
| 限制 `max_bytes=16384`（表 5,001 条） | `ok` | — | 5,001 / 341 / 16,368 B | **`true`** | `false` | 字节上限严格生效（`<= 16,384 B`），且完成全量遍历 |

- 原型在返回前显式 `drop(snapshot_buf)`，不向磁盘写入任何连接明细文件，且零外部 `conntrack`/`ip`/`ss` 进程派生。

### 2.4 限制与预算建议（供 Issue #6 汇总）

1. **无订阅期**：仅读 sysctl（`count`/`max`）+ 低频 `IPCTNL_MSG_CT_GET_STATS_CPU`（建议软路由 10–30 s，弱机 60 s），CPU 与内存开销可忽略。
2. **按需订阅期**：维持默认 `max_entries=2000`、`max_bytes=512 KiB`，建议默认 `max_scan_entries=20000`、`timeout_ms=1000`、最小扫描周期 `1000 ms`、单模块并发度 `1`。
3. **关闭 `nf_conntrack_acct`**：完全兼容；流量计量按架构约束改走 eBPF（Issue #4），Conntrack 不提供字节估算回退。
4. **注意 `SO_RCVBUF`**：原型使用 4 MiB 接收缓冲以防大表 `ENOBUFS`；生产弱机可按需设 512 KiB–1 MiB，并在 `ENOBUFS` 时标记 `scan_incomplete` (`enobufs_interrupted`)。

## 3. 未覆盖项与后续验证

1. 真实软路由高并发转发流量（如 `iperf3`）与周期 `ctnetlink` 扫描并发时的转发吞吐和尾延迟对比（阶段 3 验证）。
2. 包含 TCP 多状态（`ESTABLISHED`、`TIME_WAIT`、`SYN_SENT`）与 IPv6 / NAT 映射（`CTA_TUPLE_REPLY`）的真实连接聚合核对（本次使用 UDP 生成条目，`tcp_state_counts` 为空）。
3. 模拟内核阻塞/极慢接收触发 `recv_timeout` 与 `ENOBUFS` 中断、以及运行时撤销订阅/撤权停止循环的端到端测试（本次验证了 `scan_limit_reached` 与 `EPERM` 静态拒绝）。
