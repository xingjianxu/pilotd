# 阶段 3 软路由真实连接观测与 eBPF 基础计量同版本验收报告（Issue #29）

- 关联 Issue：#29
- 候选基线提交：`d76e9c3925e739cfa9c6c0afa9fc8ef575193deb`（`master`，已包含 #20–#28 全部合并提交）
- 原始脱敏数据：[phase3-issue-29-results.json](data/phase3-issue-29-results.json)
- 对比基准：[phase0-baseline.md](phase0-baseline.md)
- 依据：`docs/ARCHITECTURE.md` v0.4 第 1、5.1、6.2–6.4、7.3、8.3、10–12 节

## 1. 阶段 3 交付核对与候选构建

| Issue | PR / 合并提交 | 状态 |
| --- | --- | --- |
| #20 网络接口增强、PPPoE/VLAN/WireGuard 与拓扑 | PR #53 / `f3c64954` | `CLOSED` |
| #21 本地授权 ICMP/TCP/DNS 主动探测 | PR #54 / `4263a34f` | `CLOSED` |
| #22 低频 Conntrack 容量与每 CPU 异常统计 | PR #55 / `824fe073` | `CLOSED` |
| #23 按需 Conntrack 连接明细、NAT 与实时连接页 | PR #56 / `12b64170` | `CLOSED` |
| #24 软路由详情页与多节点网络指标对比 | PR #57 / `6c32164c` | `CLOSED` |
| #25 可选 eBPF TC 流量计量与策略归属 | PR #58 / `0a995037` | `CLOSED` |
| #26 `cgroup_skb` 本机服务流量计量与独立授权降级 | PR #59 / `4133cc7b` | `CLOSED` |
| #27 终端时序身份识别与实时流量排行 | PR #60 / `d47c8b88` | `CLOSED` |
| #28 终端与策略流量小时归档及 30 天排行 | PR #61 / `d76e9c39` | `CLOSED` |

同一候选 `release` 构建二进制（内嵌 Web 静态资源）：

| 二进制 | 体积 | SHA-256 |
| --- | --- | --- |
| `pilotd-hub` | `8,766,000` B（8.36 MiB） | `14b431704fa611bf4ee69075ea4ca5cc0a2bc6da065b381e31d030d7e38fb15a` |
| `pilotd-agent` | `4,977,080` B（4.75 MiB） | `04ba8457758b68bd44338da1a8fb219faef6eedcf66598ef44ef943132263abb` |

实测主机：`Linux 7.3.0 x86_64 GNU/Linux`、128 逻辑核、`/sys/kernel/btf/vmlinux` 存在、`nf_conntrack_acct=0`、`nf_conntrack_count=967`、`nf_conntrack_max=262144`。

## 2. 验收矩阵与实测结果

| 验收场景 | 执行入口与实测结果 | 结论 |
| --- | --- | --- |
| 无订阅 / 获准多订阅 / 暂停冻结 / 最后订阅退出与零落盘 | `conntrack_stats` 2/2、`leases_and_slow_client` 2/2、`bash tests/e2e/phase3_issue22.sh` PASS（`nf_conntrack_acct=0`）、`bash tests/e2e/phase3_issue23.sh` PASS（`phase3_issue23_browser PASS`、`db_hits=0 log_hits=0`） | 通过 |
| PPPoE、VLAN、WireGuard、路由、邻居与三种探测 | `net_if_topology` 3/3、`probe_collector` 3/3、`router_detail_overview` 1/1、`topology_reassembly` 1/1、`bash tests/e2e/phase3_issue20.sh` PASS（含浏览器）、`bash tests/e2e/phase3_issue21.sh` PASS（TCP 实测 `rtt_ms=0.27737`、未授权目标 0 发包） | 通过 |
| IPv4 NAT/IPv6、重叠观测防双计、地址重分配、cgroup 归属与小时归档幂等 | `ebpf_tc_collector` 2/2、`ebpf_cgroup_collector` 2/2、`lan_clients_collector` 2/2、`lan_client_hourly` 3/3（跨 UTC 小时 Hamilton 守恒拆分、拒绝 Conntrack/WAN/cgroup 源、ACK 丢失重放幂等、维度溢出归并、30 天清理、REST 401/200 与零租约） | 通过 |
| Map 上限、计数重置、挂载失败、撤权清理与基线对比 | `ebpf_tc_collector` 与 `ebpf_cgroup_collector` 验证独立降级、撤权仅卸载本实例且保留其他挂载、generation 重建基线；开发环境运行态 `cap_eff=0000000000000000`、`listening_sockets=0`、`storage_ok=true` | 通过（宿主机范围） |

## 3. 与阶段 0 基准对照

- 二进制体积：`pilotd-agent` 由阶段 0 原型约 3.1 MiB 增至 4.75 MiB（纳入完整 `sys`/`net_if`/`probe`/`conntrack`/`ebpf`/`lan_clients` 模块），`pilotd-hub` 为 8.36 MiB（含内嵌前端静态产物）。
- 安全边界：默认 `basic` profile 保持 `cap_eff=0000000000000000`、`listening_sockets=0`、`ebpf_net=permission_denied`、`lan_clients=unauthorized`（无 Conntrack 字节估算回退）。
- 连接明细零落盘：实测 `db_hits=0`、`log_hits=0`。

## 4. 未覆盖平台与待现场复测项

按阶段 0 与项目准则，以下项目在 `wks-lab` 主机**未具备物理条件**，未标记为已通过：

- 物理软路由网卡硬件 Flow Offload 绕过 TC 观测测试。
- 宿主机无真实 PPPoE 接口（PPPoE 在线时长逻辑已由集成测试覆盖）。
- 宿主机未安装 `iperf3` 与 `bpf-linker`，未在当前候选版本上重跑线速 `iperf3` 转发吞吐/尾延迟及 BPF 重新编译对比（历史真机 eBPF TC 与双 cgroup v2 结果分别见 #25、#26 交付记录）。
- 十万级活跃连接生产路由压力测试及 `< 6.6` 内核传统 `clsact` 回退路径。
