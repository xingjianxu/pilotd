# 阶段 1 基础监控同版本验收报告（Issue #13）

- 关联 Issue：#13（保持 **OPEN**：单核 CPU 实测超标且目标硬件为 `wks-lab` 主机而非真实 Arch Linux 弱机 / 软路由）
- 候选发布版本：`0a4bbfc9cd5e3059010b6f0f17b86a8d6fc189a4`（`dirty: false`，`build_time: 2026-12-25T05:32:19Z`）
- 原始脱敏数据：[phase1-issue-13-results.json](data/phase1-issue-13-results.json)
- 依据：`docs/ARCHITECTURE.md` v0.4 第 1、3、5、6.2、7、8.3、9、10–12 节；对照基准：[phase0-baseline.md](phase0-baseline.md)

## 1. 阶段 1 交付记录核对

| Issue | 标题 | PR / 合并提交 | 状态 |
| --- | --- | --- | --- |
| #7 | 建立 Rust Workspace、构建检查入口与基础服务部署能力 | PR #40 / `fa6277d` | `CLOSED` |
| #8 | 定义 `pilotd.v1` 协议并生成 Hub 与 Agent 共享绑定 | PR #41 / `8b47cbb` | `CLOSED` |
| #9 | 实现 Hub 单端口服务、Web 会话与节点 Token 认证 | PR #42 / `c32d88c` | `CLOSED` |
| #10 | 实现 Agent 基础采集框架及 `sys`、`net_if` 指标采集 | PR #43 / `6ad5b93` | `CLOSED` |
| #11 | 实现 Hub 指标接收、10 秒聚合与 SQLite 事务确认 | PR #44 / `781fb71` | `CLOSED` |
| #12 | 打通 Agent 接入、实时指标推送与内嵌 Web 多节点总览 | PR #45 / `0a4bbfc` | `CLOSED` |

实测二进制（release 构建）：

| 二进制 | 体积 | SHA-256 |
| --- | --- | --- |
| `pilotd-hub` | `8,009,232` B（7.7 MiB，含内嵌 Vite/`uPlot`/Brotli/Gzip） | `d93243d8693fc80ea9dec0b85278d88dfdc9cb42caffce1e92d98e111ca8eec6` |
| `pilotd-agent` | `4,436,336` B（4.3 MiB） | `80f2f6e7b5aeaa462aa6191e0b5451fe1df0c383808e47b17f018e562b7bc912` |

## 2. 弱机低频 30 分钟长稳观测（`wks-lab` 单核绑核隔离）

> 硬件说明：运行主机为 `wks-lab`（`Linux 7.3.0 x86_64` NixOS、128 逻辑核、503 GiB RAM，`loadavg` 起点 `1.31 1.38 1.82` / 终点 `1.73 1.69 2.10`）。**并非真实 Arch Linux 弱性能虚拟机或软路由**，按阶段 0 原则严禁将未在目标硬件实测的项目标记为通过。

配置：隔离 `pilotd-hub` 监听 `0.0.0.0:19143`（TLS 1.3 + UDS `0660`，`commit_interval_ms=10000`）；两个发布版 `pilotd-agent`（仅 `sys` + 基础 `net_if`）分别绑核 `taskset -c 0`（15 s）与 `taskset -c 1`（60 s），预热 `120 s` 后连续观察 `1800 s`（每 10 s 采样 `/proc/<pid>/status`、`/proc/<pid>/stat` 及全部 `/proc/<pid>/task/*/status`）。

| 指标 | 目标 / 基准 | `weak-15s`（`cpu_pin=0`） | `weak-60s`（`cpu_pin=1`） | 判定 |
| --- | --- | --- | --- | --- |
| 观察时长 / 样本数 | 30 min | `1800.02 s` / 180 | `1800.01 s` / 180 | 完成 |
| `VmRSS` 中位数 / 峰值 | 10 MB 量级 | **7.94 MiB** / **7.97 MiB** | **7.63 MiB** / **7.63 MiB** | 主机达标 |
| `VmHWM` 峰值 | 10 MB 量级 | **7.97 MiB** | **7.63 MiB** | 主机达标 |
| 单逻辑核平均 CPU% | **< 0.5%** | **1.168%**（`21.02 s`） | **1.169%**（`21.05 s`） | **未通过** |
| 子进程 CPU ticks（`cutime+cstime`） | `0` | `0` | `0` | 通过 |
| 全线程上下文切换速率 | 尽量低频 | `6.18 /s`（vol `6.01`, nonvol `0.17`） | `5.59 /s`（vol `5.54`, nonvol `0.05`） | 已记录（注 1） |
| `CapEff` | `0000000000000000` | `0000000000000000` | `0000000000000000` | 通过 |
| 入站监听端口 | `0` | `0` | `0` | 通过 |
| `acked_seq` / 缺口 / 错误 / 丢弃 | 无损 | `1514` / `0` / `0` / `0` | `374` / `0` / `0` / `0` | 通过 |
| SQLite `metrics_10s`（CPU / `net_if.rx`） | 持续落盘 | `24,639` / `1,910` | `24,123` / `1,870` | 一致 |

- Hub 结束时 `VmRSS = 40,204 KiB`（`39.26 MiB`），`VmHWM = 40,204 KiB`，`committed_batches = 1888`，`write_errors = 0`，`storage_ok = true`，日志精确凭据泄露 `0`、敏感模式泄露 `false`。
- `pilotd.db` 体积 `60,428,288` B（57.6 MiB），系 `wks-lab` 128 逻辑核单核指标及多接口共同产生，符合阶段 0 #2 序列数估算规律。
- 注 1：`/proc/<pid>/task/*/status` 仅覆盖采样时刻存活线程，不包含已退出的短生命周期 `spawn_blocking` 线程切换数。

### 失败归属与根因证据（单核 CPU > 0.5%）

`weak-15s`（`1.168%`）与 `weak-60s`（`1.169%`）尽管采集频率相差 4 倍，CPU 占用几乎完全一致。对空闲 60 s 周期的发布版 `pilotd-agent` 执行 10 s `strace -f -c`（`taskset -c 4`）直接确认根因：

- **`read`：`1,440` 次 / `105.88 ms`（占 syscall 耗时 31.7%，单核约 1.06%）**
- **`fsync`：`12` 次**、`rename`：`12` 次、`chmod`：`12` 次、`mkdir`：`12` 次、`openat`：`372` 次、`close`：`376` 次、`readlink`：`145` 次、`getdents64`：`42` 次
- **`execve`：`1` 次（仅进程启动本身）**、`fork`/`vfork`：`0` 次

**归属定位**：
1. 主根因：`crates/pilotd-agent/src/lib.rs:277-297` 使用硬编码 `Duration::from_secs(1)` 的 `status_tick`，无论 `default_interval_ms` 为 15 s 还是 60 s，每秒均全量扫描 `/proc/self/fd` 与 `/proc/net/{tcp,tcp6,unix}`（`count_listening_sockets()`），并对临时状态文件执行 `create_dir_all` + `f.sync_all()` + `chmod` + `rename`（`write_status()`）。这不仅使低频模式单核 CPU 超标（> 0.5%），还导致每秒一次非必要 `fsync`（违背低写入放大约束）。
2. 次要因素：`crates/pilotd-agent/src/transport/runner.rs:30` 硬编码 `STATUS_REPORT_INTERVAL = 5 s`，低频模式下仍每 5 秒唤醒一次。

**建议修复方向（待后续任务修复并复测）**：
- `status_tick` 仅在状态变化或按采集周期触发（且不对非持久 `run/agent-status.json` 调用 `f.sync_all()`）；
- `count_listening_sockets()` 仅在启动及低频自检时执行（如 ≥ 60 s 或显式请求）；
- `STATUS_REPORT_INTERVAL` 随 `default_interval_ms` 调整或下限钳制。

## 3. `0.0.0.0` 监听、UDS/TLS 接入、鉴权拒绝与零派生验证

使用同一 `0a4bbfc` 发布二进制在隔离目录（`0.0.0.0:19243` + UDS `0660`/`0750`）完成验证：

| 场景 | 实测结果 | 判定 |
| --- | --- | --- |
| `0.0.0.0` 通配监听 | `ss -ltn` 确认 `0.0.0.0:19243` 监听 | 通过 |
| UDS 权限边界 | 目录 `0o750`、套接字 `0o660`；`sudo -n -u nobody` 连接返回 `DENIED` | 通过 |
| 错误密码 / 无效会话 / 未认证总览 | 分别返回 `401` / `401` / `401` | 通过 |
| 固定密码 `1` 登录 | 返回 `200`，Cookie 含 `Secure`、`HttpOnly`、`SameSite=Strict`；无强制改密或提醒（UI 核验见 #12 / PR #45） | 通过 |
| 写操作缺少 CSRF | `POST /api/v1/tokens` 返回 `403` | 通过 |
| WS 异常 Origin / 缺 Origin / 假会话 / 合法升级 | 分别返回 `403` / `403` / `401` / `101` | 通过 |
| 跨节点 Token 伪造（`node-cross` 持 `node-uds` Token） | `connected=false`, `acked_seq=0`, 未出现在总览, SQLite 0 行 | 通过 |
| 吊销 Token 关闭存量流 | `POST .../revoke` 返回 `200`, `closed_streams=2`, `node-tls` 立即离线, `node-uds` 保持在线 | 通过 |
| 双路径落盘 | `metrics_10s` CPU 桶：`node-uds=258`, `node-tls=258` | 通过 |
| 零外部命令派生（`strace -f -e trace=fork,vfork,clone,clone3,execve`） | `total_execve=1`（仅 `pilotd-agent` 自身），`non_agent_execve=0`, `fork/vfork=0` | 通过 |
| 日志脱敏 | 精确凭据泄露 `0`，节点 Token 前缀、会话 Cookie 键、私钥 PEM 头与密码字段均未出现 | 通过 |
| 服务权限隔离（`deploy/systemd/`） | `pilotd-hub` 与 `pilotd-agent` 独立用户、`NoNewPrivileges=yes`、`CapabilityBoundingSet=` 空、`ProtectSystem=strict`、`MemoryMax=64M`、`CPUQuota=10%` | 通过 |

## 4. 固定后续恢复测试输入（阶段 2）

- Golden Protobuf 样例：`tests/fixtures/proto/`（`v1_hello_req.bin`、`v1_telemetry_batch.bin`、`v1_sequence_gap.bin`、`v1_node_status.bin`、`v1_flow_snapshot.bin`），由 `crates/pilotd-proto/tests/contract_and_compat.rs` 校验。
- 会话、缺口、ACK 与聚合表契约：`crates/pilotd-hub/migrations/0002_metrics_10s_and_ingest.sql`（`ingest_sessions(node_id, session_id, acked_seq, ...)`、`sequence_gaps(node_id, session_id, first_seq, last_seq, ...)`、`metrics_10s(node_id, metric_id, labels_json, bucket_start_ms, sample_count, covered_duration_ms, min_val, max_val, weighted_sum, delta_sum, ...)`）。
- 后续进展：Hub 会话接管、在途防早确认与故障回滚已由 #14（PR #46，`9bffa9d`）落地并验收。

## 5. 未覆盖项与保持开放原因

本单按规则保持 **OPEN**，结项前须完成：

1. **修复并复测 `pilotd-agent` 1 Hz `status_tick` / `count_listening_sockets()` / `fsync` 缺陷**：验证 15 s / 60 s 模式下单逻辑核平均 CPU 低于 `0.5%` 且低频模式无每秒 `fsync`。
2. **在真实 Arch Linux 弱性能虚拟机与软路由上同版本复测**：按架构第 12 节补测 15 s / 60 s 各 30 分钟真实 RSS/CPU、受控网络 `0.0.0.0` + 同机 UDS + 远端 TLS 与浏览器总览核对。
