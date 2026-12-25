# 阶段 4 域名归属准确性、资源开销与转发性能验收报告（Issue #33）

- 关联 Issue：#33
- 候选基线提交：`6dd6894f6121d5c028d8f99f08c1189e6df0cb82`（`master`，已包含 #30、#31、#32 全部合并提交）
- 原始脱敏数据：[phase4-issue-33-results.json](data/phase4-issue-33-results.json)
- 复现脚本：[run-issue-33.sh](../../scripts/phase4/run-issue-33.sh)、[phase4_domain_eval.rs](../../crates/pilotd-agent/examples/phase4_domain_eval.rs)
- 依据：`docs/ARCHITECTURE.md` v0.4 第 1、5.1、6.2、7.3、8.3、10–12 节

## 1. 阶段 4 交付核对与候选构建

| Issue | PR / 合并提交 | 状态 |
| --- | --- | --- |
| #30 独立授权的 DNS 与 TLS 域名归属估算 | PR #63 / `8e11774c` | `CLOSED` |
| #31 域名流量小时归档、维度限制与覆盖率统计 | PR #64 / `429af7ed` | `CLOSED` |
| #32 域名流量 30 天排行与归属覆盖率视图 | PR #65 / `6dd6894f` | `CLOSED` |

同一候选 `release` 构建二进制（内嵌 Web 静态资源）：

| 二进制 | 体积 | SHA-256 |
| --- | --- | --- |
| `pilotd-hub` | `8,948,944` B（8.53 MiB） | `f4f61b4ecc80f7e2cfd2ea297de41c25ddf1ca21c854df47b6af4b85e08f264f` |
| `pilotd-agent` | `5,056,096` B（4.82 MiB） | `89d24c6d454ae4e2c89bfb89dfe82fca2fb3090f1d742b4e577e8f12fa17e5f0` |

实测主机：`Linux 7.3.0 x86_64 GNU/Linux`、128 逻辑核、`/sys/kernel/btf/vmlinux` 存在；`iperf3` 与 `bpf-linker` 未安装。

## 2. 验收场景与实测结果

### 2.1 域名归属准确性、隔离性与覆盖率口径

通过 `phase4_domain_eval` 直接驱动 `DomainAttrCollector`（`top_n = 4`），输入包含 DNS CNAME+A（含压缩指针）、TLS ClientHello SNI、ECH 扩展（`0xfe0d`）、共享 IP、TTL 过期、加密 DNS、QUIC、代理复用、跨节点/跨客户端隔离及长尾域名：

| 指标 | 实测值 | 说明 |
| --- | --- | --- |
| 总观测字节 (`total_bytes`) | `14,900` B | 全部合成流量守恒 |
| 正确归属字节 (`correct_bytes`) | `9,700` B | `dns_answer` + `tls_sni` + Top-N 保留域名 |
| 误归属字节 (`misattributed_bytes`) | `0` B | 已归属（非 `other`）准确率 `100.0%` |
| 长尾归并字节 (`other_bytes`) | `900` B | 计入已归属，标记为估算 |
| 已归属字节 (`attributed_bytes`) | `10,600` B | 与上报 `RatioValue` (`10600 / 14900`) 完全一致 |
| 归属覆盖率 (`attribution_coverage_ratio`) | `71.14%` | `10600 / 14900` |
| `unknown` 字节 / 占比 | `4,300` B / `28.86%` | `shared_ip=1000`, `expired=800`, `encrypted_dns=700`, `no_evidence=600`, `ech=500`, `quic=400`, `proxy_reuse=300` |
| 跨节点/跨客户端泄漏 (`isolation_leaks`) | `0` | 非本节点/本客户端证据完全隔离 |
| ECH `0xfe0d` 检测 | `true` | 未误取伪装 SNI |

### 2.2 跨小时及 30 天数据回放（SQLite / REST / 浏览器）

在隔离 SQLite 数据集中写入 720 个 30 天内 UTC 小时桶（含 24 个维度溢出归并元记录）与 24 个过期（第 31 天）小时桶，共计 `6,696` 行明细与 `25` 行 `domain_hourly_meta`（注：`pilotd.db` 主文件在未触发 WAL checkpoint 时显示 4,096 B，写入数据驻留于 WAL 文件中）：

| 验证项 | 实测结果 | 结论 |
| --- | --- | --- |
| 30 天 REST 与 SQLite 真值核对 | `observed=1,692,000`、`attributed=1,332,000`、`other=180,000`、`unknown=360,000`、`merged_rows=72`、`merged_bytes=6,000`、`returned_hours=720`、`coverage=78.72%`、`metering_coverage="partial"` | 完全一致 |
| 30 天 REST 查询耗时（20 次） | `p50=16.68 ms`、`p95=17.82 ms`、`max=24.06 ms` | 通过 |
| Chromium 浏览器渲染核对 | 展示估算横幅、`78.7%` 归属覆盖率、`部分覆盖` 计量状态、`other` 与 `unknown` 行、`小时桶 719`（前端按 `Date.now() + 3600s` 非整点窗口查询导致边界排除最老 1 小时桶）、零控制台错误、零 `domain_attr` 提频租约 | 通过 |
| 阶段 4 自动化测试 | `domain_attr_collector` 3/3、`domain_hourly` 3/3、`phase4_issue32.sh` PASS | 通过 |

### 2.3 禁用 / 启用 / 撤销授权对照实验（同硬件同负载）

在同一 `release` 二进制与同一负载（400 轮 × 200 条观测 = `80,000` 条观测）下测量用户态采集器开销：

| 模式 | 总耗时 (ms) | CPU 时间 (ms) | 吞吐 (obs/s) | 批处理延迟 p50 / p95 / p99 (µs) | 进程 VmRSS (KiB) | 缓存条目 | Map 淘汰 / 丢弃 | 模块状态 |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | --- |
| 禁用 (`disabled`) | 11.99 | 20.0 | 6,673,860 | 10.26 / 10.56 / 14.34 | 2,704 | 0 | 0 / 0 | `Unauthorized` |
| 启用 (`enabled`) | 69.72 | 70.0 | 1,147,452 | 161.41 / 168.18 / 170.74 | 2,780 | 64 / 4,096 | 0 / 0 | `Degraded` |
| 撤权 (`revoked`) | 12.85 | 10.0 | 6,226,336 | 11.25 / 11.52 / 11.87 | 2,808 | 0 | 0 / 0 | `Unauthorized` |

说明：启用后吞吐仍达 `1.15M obs/s`，每批 200 条观测的 p99 处理延迟为 `170.74 µs`，VmRSS 较禁用仅增 `76 KiB`；调用 `revoke_authorization()` 后缓存条目立即清零、样本发射归零、吞吐与延迟恢复至禁用水平。

实测常驻 `pilotd-agent` 基线进程（`release`、`basic`、`allow_domain_tracking=false`）：
- `VmRSS = 6,812 KiB`（6.65 MiB，低于 10 MB 量级预算）
- `cap_eff = 0000000000000000`、`listening_sockets = 0`
- `cgroup = 0::/user.slice/user-1000.slice/session-124.scope`
- `domain_attr = unauthorized`、`ebpf_net = permission_denied`、`lan_clients = unauthorized`

## 3. 发现与说明

- 前端 30 天历史查询以 `Date.now() + 3600s` 计算窗口右边界，在非整点时刻会截掉最老的第 720 个整点小时桶，实际渲染 `719` 个小时桶；如后续需要严格对齐 UTC 整点 720 桶，可在前端将 `endMs` 向上取整至整点。
- `db_bytes_after_seed` 记录的是未执行 WAL checkpoint 时的主库文件大小（4,096 B），实际写入保存在 SQLite WAL 文件中，不影响读写一致性。

## 4. 未覆盖平台与待现场复测项

受当前 `wks-lab` 宿主机物理与工具链条件限制，以下项目未标记为已通过：

- 物理软路由网卡硬件 Flow Offload 绕过观测覆盖对比。
- 内核态 TC 线速 `iperf3` 转发吞吐与尾延迟对照（宿主机未安装 `iperf3`）。
- 宿主机重新编译 CO-RE eBPF 字节码验证（宿主机未安装 `bpf-linker`）。
- 真实广域网多终端环境下的 DoH/DoT/ECH/QUIC 实网抓包对比实验。
