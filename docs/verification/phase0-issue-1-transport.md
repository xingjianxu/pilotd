# 阶段 0 验证报告：Issue #1 — Tonic、TLS 1.3、UDS 与单端口多协议接入

- 关联 Issue：#1
- 依据：`docs/ARCHITECTURE.md` v0.4 第 1、2.3、3、4.1、5、10–12 节
- 原始数据：[phase0-issue-1-results.json](data/phase0-issue-1-results.json)
- 原型代码：`prototypes/phase0-transport/`
- 复现脚本：`scripts/phase0/run-issue-1.sh`

## 1. 测试环境与参数

| 项目 | 实测值 |
| --- | --- |
| 主机与内核 | `wks-lab` / Linux `7.3.0` x86_64 |
| CPU / 内存 | `Intel(R) Xeon(R) Gold 6430`（128 逻辑核，Agent 通过 `taskset -c 0` 绑定单核）/ 503 GiB RAM |
| 工具链 | `rustc 1.99.1`、`cargo 1.99.1`、`libprotoc 36.2`（`nix-shell -p protobuf`） |
| 发布构建参数 | `opt-level = "s"`, `lto = "thin"`, `codegen-units = 1`, `strip = "symbols"` |
| 产物大小 | `pilotd-agent-proto` **3.1 MiB**，`pilotd-hub-proto` **3.2 MiB** |
| 基线提交 | `361955d1399e407a15abe03d31d7f760d1e15e49` |
| 隔离路径 | `/data/pilotd/dev/tmp/1/`、`ip netns`（`pilotd-p0-hb` / `pilotd-p0-ag`） |

## 2. 验收场景与实测结果

### 2.1 运行时与传输矩阵（UDS vs TLS 1.3，`current-thread` vs `multi-thread`）

| 场景 | 握手耗时 | 监听端口数 | RSS 峰值 / VmHWM | 单核 CPU% | 上下文切换/s | 控制 RTT p50 / p99 / max | Telemetry 发送/确认 |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| UDS · `current-thread` | 0.83 ms | 0 | 4976 KB (4.86 MiB) | 0.00% | 8.9 | 0.23 / 0.48 / 0.48 ms | 9 / 9 |
| UDS · `multi-thread`(2) | 0.68 ms | 0 | 5232 KB (5.11 MiB) | 0.00% | 3.1\* | 0.33 / 0.70 / 0.70 ms | 8 / 8 |
| TLS 1.3 · `current-thread` | 45.81 ms | 0 | 5436 KB (5.31 MiB) | 0.00% | 6.5 | 0.36 / 40.54 / 40.54 ms | 9 / 9 |
| TLS 1.3 · `multi-thread`(2) | 45.79 ms | 0 | 5784 KB (5.65 MiB) | 0.00% | 2.9\* | 0.43 / 40.89 / 40.89 ms | 8 / 8 |
| TLS 1.3 · 15s 低频 · `current-thread` | 43.94 ms | 0 | 5432 KB (5.30 MiB) | 0.00% | 1.3 | 0.50 / 40.83 / 40.83 ms | 2 / 2 |

> \*测量说明：`/proc/self/status` 的 `voluntary_ctxt_switches` 仅统计进程主线程，不累加 `multi-thread` 工作线程的唤醒次数；`/proc/self/stat` 的 CPU 节拍分辨率为 10 ms，短时（8–15s）低频运行下呈 0 ms 属正常量化下界。正式弱机 CPU 验收须按架构第 12 节执行 30 分钟连续观测。

**关键发现**：
- `pilotd-agent-proto` 全程 `listening_sockets = 0`（核验 `/proc/self/fd`、`tcp`、`tcp6` 与 `unix` 监听状态），严格满足零入站监听约束。
- TLS 场景 p99 出现 ~40 ms 尖峰，推测源于默认未显式开启 `TCP_NODELAY` 时 Linux delayed ACK（40 ms）与 HTTP/2 帧交互（待阶段 1 开启 `tcp_nodelay(true)` 复测确认）。
- **运行时选型结论**：弱机与常规 `pilotd-agent` 推荐默认使用 Tokio **`current-thread`**，相比 `multi-thread`(2) 节省约 256–348 KB RSS，避免多线程 Worker 的额外栈与调度复杂度（阻塞采集按架构 6.3 节放入有界 `spawn_blocking` 池）。

### 2.2 单端口多协议分流与安全拒绝

在同一 TLS 1.3 端口（`ALPN: ["h2", "http/1.1"]`，`hyper_util::server::conn::auto::Builder` + `TokioTimer` + `Tower` 按 `content-type: application/grpc` 与路径 `/pilotd.v1.PilotdService/` 分流）：

| 检查项 | 实测结果 |
| --- | --- |
| HTTP/1.1 `GET /healthz` | 通过，`{"ok":true,"proto":"HTTP/1.1"}` |
| HTTP/2 `GET /healthz` | 通过，`{"ok":true,"proto":"HTTP/2"}` |
| HTTP/1.1 WebSocket Upgrade `/ws` | 通过，`101 Switching Protocols`，`ping:42` → `pong:42` |
| Tonic gRPC 三流 | 通过（同端口分流：`ControlStream` / `TelemetryStream` 在步骤 1 验证，`FlowStream` 在步骤 4 独立 netns 同端口验证；HTTP/1.1、HTTP/2、WS 与 gRPC 在脚本中按顺序探测） |
| 错误 CA 证书 | 拒绝（`PASS_REJECT:wrong_ca`） |
| 错误 SNI / 服务名 | 拒绝（`PASS_REJECT:wrong_sni`） |
| 错误 Bearer Token | 拒绝（`PASS_REJECT:bad_token`） |
| 跨节点 Token（`node-1` Token 冒充 `node-2`） | 拒绝（`PASS_REJECT:cross_node`） |
| 空 Token | 拒绝（`PASS_REJECT:empty_token`） |

**工程避坑记录**：`hyper 1.13` / `hyper-util 0.1.22` 在启用 HTTP/2 keepalive 时必须在 `AutoBuilder::http2()` 显式提供 `.timer(TokioTimer::new())`，否则连接接受后会在运行时 panic。另 `rustls 0.23.49` 提示 `ring::default_provider()` 与 `builder_with_protocol_versions()` 已弃用（仅编译告警），阶段 1 可评估迁移至推荐 API 或 `aws-lc-rs`（注意二进制体积差异）。

### 2.3 弱网大快照干扰与断连重连

在隔离 `ip netns` 中通过 `tc netem delay 20ms`（双向共 40 ms RTT）+ `veth-ag` 出口 `tc tbf rate 1mbit burst 32kbit latency 200ms` 构造上行（Agent → Hub）1 Mbit/s 弱网瓶颈：

| 场景 | 入队快照 / 丢弃 | 入队字节（非 Hub 实收） | RSS 峰值 | 单核 CPU% | 控制 RTT p50 / p95 / p99 / max |
| --- | ---: | ---: | ---: | ---: | ---: |
| 基线（无快照） | 0 / 0 | 0 | 5392 KB | 0.00% | 40.25 / 80.35 / 80.46 / 80.46 ms |
| 128 KiB @ 1 Hz | 9 / 0 | 1,179,648 | 5800 KB | 0.12% | **1085.22** / 1726.89 / 1926.17 / 1926.17 ms |
| 512 KiB @ 2 Hz | 7 / 10 | 3,670,016 | **9028 KB** | 0.25% | **4109.38** / 5309.45 / 5708.96 / 5708.96 ms |

> 说明：原型中 `flow_sent` / `flow_bytes_sent` 统计的是 Agent 侧 `try_send` 成功入队计数（Hub 返回的 `FlowStreamAck` 未单独打印），因此 8 s / 1 Mbit/s（物理上限约 1 MB）下入队字节大于链路可送达字节。阶段 1/2 原型将显式记录 Hub 实收确认字节。

- **断连与重连**：链路 `veth-ag down` 中断 1200 ms 后恢复，Agent 重试间隔 200 ms，第 7 次尝试重连成功；含 `sudo`/启动开销、1200 ms 中断与 2000 ms 活跃运行总墙钟耗时 3570 ms（握手耗时 225.26 ms）。
- **限流与拆分连接判断依据**：
  - 同一 HTTP/2 TCP 连接上（RFC 9113 §5.2），即使应用层 `FlowStream` 使用容量为 2 的有界通道并丢弃了 10/17 帧，1 Mbit/s 弱网下 512 KiB@2 Hz 仍将 `ControlStream` p50 延迟从 **40.25 ms 拉高至 4109.38 ms（102 倍）**，p99 达 **5708.96 ms**，并使 RSS 从 5.4 MB 升至 **9.0 MB**。
  - **结论**：默认保持单连接以降低弱机和常规 LAN 资源占用，但必须满足：（1）`FlowStream` 启用压缩与按链路预算限频/限大小（弱网默认 `<= 0.5 Hz` 或 `<= 64 KiB`）；（2）显式 `TCP_NODELAY` 与较小 HTTP/2 stream/conn send window；（3）当节点链路 `< 2 Mbit/s` 且持续订阅实时连接明细时，**将 `FlowStream` 拆分为独立 TCP/TLS 连接**（阶段 2/3 复测验证）。

## 3. 未覆盖项与后续验证

1. 真实 Arch Linux 弱性能虚拟机上的 30 分钟连续低频观测（RSS 中位数/峰值、单核 CPU% 与全部线程 wakeup 统计 via `perf`/`/proc/<pid>/task/*/status`）。
2. 真实浏览器（Chromium）直接发起 WebSocket 与 HTTP/2 请求的端到端测试（本次已用 Node 原生 TLS HTTP/1.1 Upgrade 与 `curl --http1.1` / `--http2` 覆盖服务端分流行为；浏览器原型在 Issue #5 独立验证）。
3. 生产级 keepalive 20 s / 45 s 下跨公网 NAT 半开连接的实际检测耗时（本次弱网实验使用 2 s / 4 s 缩短验证周期）。
4. `aws-lc-sys` 间接依赖剔除评估（本次 `Cargo.lock` 因上层默认特性仍编入了 `aws-lc-sys`，虽 Agent 仅 3.1 MiB，阶段 1 需核对是否可进一步精简构建依赖）。
