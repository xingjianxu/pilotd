# 阶段 0–4 验收报告汇总

本目录收录 `pilotd` 在阶段 0（原型基准）至阶段 4（域名归属）期间产出的全部脱敏验收报告。所有报告均以仓库基线文件直接渲染，报告中的原始 JSON 数据与复现脚本自动链接至 GitHub。

::: info 环境说明
现有验收报告均在开发机 `wks-lab`（Linux `7.3.0` x86_64、128 逻辑核、503 GiB RAM、`btrfs`）的隔离目录与网络命名空间内完成。**未在真实 Arch Linux 弱性能虚拟机或物理软路由硬件上实测的项目，一律未标记为已通过。**
:::

## 阶段总览表

| 阶段 | 报告 | 核心验证结果 | 已知限制 / 未覆盖项 |
| :--- | :--- | :--- | :--- |
| 阶段 0 | [汇总基准 (#6)](phase0-baseline) | 确认 `current-thread`（UDS 4.86 MiB / TLS 5.30 MiB）、SQLite WAL 批写提前提交（`NORMAL` 22,716.2 batch/s）、纯 Rust Conntrack 零全表扫描（`nf_conntrack_acct=0`）、Aya TC 观测边界与 `@bixlab/mtone` `DataTable virtual`（2,000 行 33.3 ms） | 待目标弱机与软路由复测物理开销与卸载覆盖 |
| 阶段 1 | [基础监控验收 (#13)](phase1-issue-13-acceptance) | `0.0.0.0` 监听、UDS `0660` 权限、固定密码 `1`、CSRF、WS Origin、跨节点 Token 拒绝、吊销关流、`fork/vfork=0` 全部通过；30 min RSS 中位 7.63–7.94 MiB | **保持开放**：1 Hz `status_tick` 导致空载 CPU 约 `1.17%`（> `0.5%`）及每秒 `fsync`，且待真实 Arch 弱机复测 |
| 阶段 2 | [可靠性与调度 (#19)](phase2-issue-19-acceptance) | 溢出淘汰与在途缺口裁剪、进度回退检测、ACK 丢失幂等重放、`SIGKILL` 恢复、跨 5 分钟桶迟到修正守恒通过；50 节点并发 286.15 batch/s、Ping p99 1.141 ms、ACK p50 11.63 ms | 磁盘满为 SQLite 触发器模拟；待 >50 节点长压测与广域网真实抖动验证 |
| 阶段 3 | [软路由与 eBPF 基础 (#29)](phase3-issue-29-acceptance) | Conntrack `nf_conntrack_acct=0` 兼容与明细零落盘（`db_hits=0 log_hits=0`）、PPPoE/VLAN/WG/探测白名单、TC/cgroup/终端识别与小时归档幂等通过 | 缺物理硬件 Flow Offload、真实 PPPoE 接口、`iperf3` 与 `bpf-linker` 环境 |
| 阶段 4 | [域名归属验收 (#33)](phase4-issue-33-acceptance) | 合成回放总观测 14,900 B，误归属 0 B、覆盖率 71.14%、跨节点隔离泄漏 0；30 天 720 桶 REST 查询 p50 16.68 ms；启用态吞吐 1.15M obs/s、撤权缓存即刻归零 | 缺硬件 Flow Offload、线速 `iperf3`、DoH/DoT/ECH/QUIC 实网抓包对比 |

## 阶段 0 单项原型报告

- [#1 Tonic、TLS 1.3、UDS 与单端口多协议接入](phase0-issue-1-transport)
- [#2 SQLite 批量写入、事务确认与存储容量预算](phase0-issue-2-sqlite)
- [#3 Conntrack 低频统计与按需连接读取资源开销](phase0-issue-3-conntrack)
- [#4 Aya 构建、TC 流量计量观测点与卸载覆盖](phase0-issue-4-aya-tc)
- [#5 `@bixlab/mtone` 高频表格与 `uPlot` 实时图表性能](phase0-issue-5-web)
