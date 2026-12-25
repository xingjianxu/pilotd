# 阶段 0 验证报告：Issue #2 — SQLite 批量写入、事务确认与存储容量预算

- 关联 Issue：#2
- 依据：`docs/ARCHITECTURE.md` v0.4 第 1、7.1–7.3、10–12 节
- 原始数据：[phase0-issue-2-results.json](data/phase0-issue-2-results.json)
- 原型代码：`prototypes/phase0-sqlite/`
- 复现脚本：`scripts/phase0/run-issue-2.sh`

## 1. 测试环境与参数

| 项目 | 实测值 |
| --- | --- |
| 主机与内核 | `wks-lab` / Linux `7.3.0` x86_64 |
| 工具链 | `rustc 1.99.1`、`cargo 1.99.1`、`rusqlite 0.33.0`（`bundled` SQLite **3.48.0**） |
| 测试介质 | `/data/pilotd/dev/tmp/2/test/`（`/dev/sdc1` `btrfs`，非软路由 SSD/eMMC） |
| 基线提交 | `0c62bd16c2f89e061065cb76ffa724d75252c145` |
| Schema 策略 | `journal_mode=WAL`、`wal_autocheckpoint=0`（显式 `TRUNCATE` 对比）、全表 `WITHOUT ROWID` |
| 批次参数 | 16 条样本/批、在途窗口 32 批、提前提交阈值 24 批（75%）或等待满 1 s |
| 构建命令 | `cargo build --release`（设置 `TMPDIR` / `CARGO_HOME` / `CARGO_TARGET_DIR` 指向 `/data/pilotd/dev/`） |

## 2. 验收场景与实测结果

### 2.1 定时提交 vs 窗口压力提前提交（含 `NORMAL` vs `FULL`）

所有容量单位统一使用二进制单位（`KiB` = 1024 B，`MiB` = 1024² B）。

| 模式 | `synchronous` | 批次 / 事务（均值） | 总耗时 | 吞吐（批/s） | 提交耗时 p50 / max | ACK 延迟 p50 / p95 / max | WAL 峰值 / 最终 DB |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: |
| `normal-timer-10s` | `NORMAL` | 10 / 1（10.0） | 10,002.1 ms | 1.00 | 1.11 / 1.11 ms | 6001.7 / 10002.1 / 10002.1 ms | 60.4 KiB / 32.0 KiB |
| `backfill-timer-10s` | `NORMAL` | 64 / 2（32.0） | 10,003.5 ms | 6.40\* | 2.33 / 2.33 ms | 10002.6 / 10002.6 / 10002.6 ms | 148.9 KiB / 80.0 KiB |
| `backfill-early-75pct-1s` | `NORMAL` | 640 / 27（23.7） | **28.17 ms** | **22,716.2** | 1.03 / 1.46 ms | **1.03** / 1.40 / 1.46 ms | **7.80 MiB** / 568.0 KiB |
| `backfill-early-75pct-1s` | `FULL` | 640 / 27（23.7） | **107.51 ms** | **5,953.1** | 3.58 / 6.20 ms | **3.58** / 5.78 / 6.20 ms | **7.80 MiB** / 568.0 KiB |
| `backfill-timer-1s-subthreshold` | `NORMAL` | 10 / 1（10.0） | 501.1 ms | 19.96\*\* | 0.40 / 0.40 ms | 300.8 / 501.1 / 501.1 ms | 60.4 KiB / 32.0 KiB |

> \*`backfill-timer-10s` 的第 2 窗（批 33–64）因到达回放末尾触发 `drained` 立即提交，故总耗时仅 1 个 10 s 周期；稳态持续补传受限于 32 批 / 10 s = **3.2 批/s**（与架构 7.2 节一致）。
> \*\*`backfill-timer-1s-subthreshold`（10 批 × 50 ms 到达）在 501 ms 时已达末尾 `drained` 提前结束，尚未触及 1 s 定时器超时；纯 1 s 定时器触发场景需在阶段 2 持续低速流测试中补充验证。

**`NORMAL` vs `FULL` 单事务提交代价（200 次独立单批事务）**：

| `synchronous` | p50 | p95 | p99 | max | 持久性边界 |
| --- | ---: | ---: | ---: | ---: | --- |
| `NORMAL` | **0.06 ms** | 0.09 ms | 0.10 ms | 0.11 ms | 抵抗应用进程崩溃（checkpoint 时仍执行 fsync）；**掉电/内核崩溃可能回滚最近未 checkpoint 提交**，重连须识别进度回退并补缺口 |
| `FULL` | **1.68 ms** | 2.60 ms | 2.94 ms | 3.16 ms | 每次提交 `fsync` 保证掉电持久；同批测试此前一次运行在 `btrfs` 上曾出现 p50 8.35 ms / max 30.46 ms，受文件系统刷盘波动影响显著，且按机制会产生更高的同步刷盘开销 |

**提交策略结论**：
- 常规采集沿用 10 s 定时提交 + `synchronous=NORMAL`（1 tx / 10 s）。
- 补传与窗口压力期启用 75% 窗口（24 批）/ 1 s 提前提交，纯本地提交 ACK p50 仅 **1.03 ms**（`NORMAL`）或 **3.58 ms**（`FULL`），吞吐达 **22,716 批/s**（`NORMAL`）或 **5,953 批/s**（`FULL`），彻底突破定时提交 3.2 批/s 上限。
- **WAL 膨胀机制说明**：原型设置 `wal_autocheckpoint=0`，在 `backfill-early-75pct-1s` 的 27 个事务中，因持续重写不断增长的 `metrics_10s` B-tree 页及 `ingest_state` 行（`series_id % 200` 且每 10 批推进一次桶时间，无桶键冲突更新），WAL 累计达 **7.80 MiB**，约为最终 DB（568.0 KiB）的 **14.1 倍**。生产 Hub 必须启用有界 `wal_autocheckpoint`（如默认 1000 页 ≈ 4 MiB）或按体积/周期执行 `PASSIVE`/`TRUNCATE` checkpoint，才能将 WAL 控制在 §2.3 的 50% 余量预算内。

### 2.2 崩溃一致性与幂等累计确认（`std::process::abort()`，退出码 134）

初始已提交批次 `1..=5`（每批 8 样本，期望 `sum_count=40`、`sum_delta=4000`），随后同一事务写入缺口 `6..=8` 与批次 `9..=12`，最后重放 `1..=5`、缺口 `6..=8`、`9..=15`（合法累计 12 批 × 8 样本 = **96**、`sum_delta` = **9600**、缺口 **1** 条）：

| 故障注入点 | 崩溃后 `acked` / `gaps` / `count` / `delta` | 重放跳过重复 / 新应用 | 重放后 `acked` / `gaps` / `count` / `delta` | 结果 |
| --- | --- | ---: | --- | --- |
| **提交前 abort** | `5` / `0` / `40` / `4000` | `5` / `7` | `15` / `1` / `96` / `9600` | 通过（未提交完全回滚，不提前确认） |
| **提交后回 ACK 前 abort** | `12` / `1` / `72` / `7200` | `9` / `3` | `15` / `1` / `96` / `9600` | 通过（已提交不丢失，重放严格幂等无双计） |

### 2.3 活跃序列扩展与 Checkpoint 容量预算（360 桶/序列实测）

| 活跃序列数 | 实测行数 | 单事务批量插入耗时\* | Checkpoint (`TRUNCATE`) 耗时 | DB 大小（CP 后） | WAL（CP 后） | 实测字节/行 | 单节点推算：10s(24h) / 5m(30d) / 1h(1y) | 单节点合计（含 50% WAL/维护余量） |
| ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 100 | 36,000 | 31.4 ms | 11.7 ms | 1.70 MiB | 0 B | **49.61 B** | 40.88 / 40.88 / 41.44 MiB | **123.19 MiB**（184.79 MiB） |
| 500 | 180,000 | 162.5 ms | 29.3 ms | 8.63 MiB | 0 B | **50.29 B** | 207.19 / 207.19 / 210.07 MiB | **624.44 MiB**（936.66 MiB） |
| 2,000 | 720,000 | 671.9 ms | 100.1 ms | 34.70 MiB | 0 B | **50.54 B** | 832.88 / 832.88 / 844.44 MiB | **2,510.19 MiB**（3,765.29 MiB） |

> \*单事务纯顺序插入上限值（非分批 upsert 并发场景）。JSON 中 `checkpoint_log_frames=0, checkpoint_frames=0` 是 SQLite `wal_checkpoint(TRUNCATE)` 截断完成后的正常返回值（由 `wal_bytes_after_cp=0` 佐证）。
> 说明：使用 `WITHOUT ROWID` 且主键为 `(node_id, series_id, bucket_ms)` 时，无需额外二级索引，实测稳定约 **50 B/行**。若直接存字符串 `metric_id`/`dimensions`，单行体积将显著增大；**建议阶段 1 引入 `series_dict` 映射表将热表压缩为整型 `series_id`**（`series_dict` 与 `ingest_*` 自身开销及二级索引未在本次容量测算内，且 50% 维护余量需配合周期 checkpoint 保障）。

## 3. 未覆盖项与后续验证

1. 真实软路由 SSD / eMMC 介质上的 `synchronous=FULL` fsync 尾延迟与掉电回滚测试（`dm-flakey` 或断电）。
2. `lan_client_hourly` / `domain_hourly` / `series_dict` 维度表及多节点并发读写交错下的 WAL 膨胀与 checkpoint 阻塞。
3. 低于提前提交阈值的连续 1 s 定时器超时触发、24 小时迟到数据修正与跨保留期延迟清理 SQL 实测（阶段 2 验证）。
4. `crash_worker` 核对 `ingest_gaps` 具体区间 `(6, 8)` 与 `PRAGMA integrity_check`（当前核对了 `COUNT(*)` 及 `sum_count`/`sum_delta`）。
