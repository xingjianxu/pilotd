# 阶段 2 可靠性与调度同版本验收报告（Issue #19）

- 关联 Issue：#19
- 候选基线提交：`f1cb33528e8c4c3c4ac31c5ad016f41ba7e61421`（已包含 #14–#18 全部合并）
- 原始脱敏数据：[phase2-issue-19-results.json](data/phase2-issue-19-results.json)
- 依据：`docs/ARCHITECTURE.md` v0.4 第 1、3.2、6.3–6.4、7、8.3、10–12 节；执行入口：`scripts/phase2/run-issue-19.sh`

## 1. 阶段 2 交付核对与候选构建

| Issue | 标题 | PR / 合并提交 | 状态 |
| --- | --- | --- | --- |
| #14 | 实现 Hub 接收确认、会话接管、序列缺口与 10 秒聚合落盘 | PR #46 / `9bffa9dc` | `CLOSED` |
| #15 | 实现 Agent 有界缓冲、断网重连与限速补传 | PR #48 / `53f32b4c` | `CLOSED` |
| #16 | 实现采集配置下发、本地策略校验与离线配置恢复 | PR #49 / `5b37bf88` | `CLOSED` |
| #17 | 实现按模块提频租约、订阅合并与慢客户端保护 | PR #50 / `597136f7` | `CLOSED` |
| #18 | 实现分层降采样、迟到数据修正与历史趋势查询 | PR #51 / `f1cb3352` | `CLOSED` |

同一候选 `release` 构建二进制（内嵌 Web 资源 `PILOTD_WEB_DIST`）：

| 二进制 | 体积 | SHA-256 |
| --- | --- | --- |
| `pilotd-hub` | `8,410,832` B（8.02 MiB） | `e24d30564a7b4f2345e2748dbf2d4fb34e5a87b3d1cc8ea64d08beaf4f8b3601` |
| `pilotd-agent` | `4,660,768` B（4.44 MiB） | `e149bd180429432df9319708e84899552ef3b02290606d3b6fc78b5c68d39261` |

## 2. 故障矩阵 A：断网在途淘汰、ACK 丢失、新旧接管与进度回退

| 检查项 | 实测结果 | 结论 |
| --- | --- | --- |
| 有界缓冲溢出与在途淘汰 | `evicted_batches = 4`，`peak_buffered_bytes = 2,136` B | 通过 |
| 进度回退告警检测 | `regression_detected = true` | 通过 |
| 重放已确认帧（模拟 ACK 丢失） | `duplicate_frames_skipped = 1`，累计增量无重复放大 | 通过 |
| 新旧连接交叠接管 | `superseded_ok = true`（旧连接收到取消/错误通知） | 通过 |
| 前缀裁剪与真实缺口记录 | 声明 `[1, 5]` 后落盘 `[2, 5]` | 通过 |
| 计数严格单次累计 | `counter_delta_sum = 150`（预期 `150`） | 通过 |
| 恢复耗时 / 数据库体积 | `recovery_ms = 166` ms / `db_size_bytes = 280,168` B | 已记录 |

## 3. 故障矩阵 B：Hub `SIGKILL`、写入故障注入、Agent 重启与跨桶迟到修正

| 检查项 | 实测结果 | 结论 |
| --- | --- | --- |
| 提交前注入磁盘满（触发器 `RAISE(ABORT)`） | 未发 ACK，返回 gRPC `Unavailable` | 通过 |
| 提交后 `SIGKILL` 并用同一 SQLite 库重启 | `post_kill_acked_seq = 2`，重放 `seq=2` 仍保持 `delta_sum = 100` | 通过 |
| Agent 重启（新 `session_id`） | `new_session_acked_seq = 0`，`distinct_ingest_sessions = 2` | 通过 |
| 跨 5 分钟边界迟到采样重算守恒 | `late_cross_bucket_sum_5m = 1001`，`late_cross_bucket_sum_1h = 1001` | 通过 |

## 4. 容量矩阵 C：1 / 10 / 50 节点提频、补传、慢客户端与浏览器联调

| 节点数 | 总批次数 | 吞吐 (batch/s) | 控制 Ping p50/p95/p99 (ms) | 确认延迟 p50/p95 (ms) | 进程峰值 `VmHWM` | 实时内存峰值 | DB+WAL 体积 | 慢客户端断开 | 快照替换 | 关闭后活跃租约 | 写入错误 | 判定 |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| 1 | 6 | 5.82 | 0.030 / 0.094 / 0.094 | 101.58 / 101.97 | 11,212 KiB | 43,052 B | 354,328 B | 3 | 58 | 0 | 0 | 可持续 |
| 10 | 60 | 58.45 | 0.154 / 0.173 / 0.356 | 103.85 / 109.86 | 13,436 KiB | 56,876 B | 502,648 B | 3 | 58 | 0 | 0 | 可持续 |
| 50 | 300 | 286.15 | 0.743 / 0.925 / 1.141 | 11.63 / 13.91 | 19,904 KiB | 118,316 B | 1,685,088 B | 3 | 58 | 0 | 0 | 可持续 |

- 50 节点并发场景下因快速触达 `early_flush` 批量阈值，确认延迟 p50 反而由 100ms 定时落盘降至 `11.63 ms`，控制面 `Ping` p99 维持 `1.141 ms`。
- 慢客户端保护（连续投递 60 份大 `FlowSnapshot`、不消费端连接）：`slow_client_disconnects = 3`（覆盖 3 路未消费 WS 客户端），`flow_snapshot_replacements = 58`，关闭后 `active_leases_after_close = 0`。
- 发布版 Chromium E2E（端口 `19059`）：`phase2_issue19 browser PASS`（完成登录、节点总览、详情提频、连接明细暂停冻结、1 小时历史视图零租约及诊断面板校验；控制台仅出现预期的未登录 `/api/v1/auth/session` `401` 与浏览器 `/favicon.ico` `404`）。

## 5. 环境范围与未覆盖项

- 实测主机为 `wks-lab`（Linux x86_64），全部测试均使用独立临时目录、端口与 SQLite 数据库，未写入共享开发环境。
- 磁盘满通过 SQLite `BEFORE INSERT` 触发器精确模拟事务中止回滚，未对宿主机真实磁盘做写满操作。
- 真实弱性能 Arch Linux / 软路由硬件上的 15s/60s CPU 调优复测继续由 #13 跟踪。
- 50 节点以上更大规模长时压测、跨广域网真实抖动丢包及真实内核 `conntrack` 连接快照将于后续阶段继续补充。
