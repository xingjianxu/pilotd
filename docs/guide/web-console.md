# Web 监控台使用指南

`pilotd-hub` 将前端静态产物（React + TypeScript + `@bixlab/mtone` + `uPlot`，含 Brotli 与 Gzip 预压缩）通过 `rust-embed` 内嵌于单个二进制中，无需单独运行 Node.js 或 Nginx 静态服务。

## 登录与顶部状态栏

- **登录**：访问 Hub HTTPS 地址后输入固定密码 `1` 登录（会话通过 `Secure`、`HttpOnly`、`SameSite=Strict` Cookie 维持，所有写操作携带 `X-CSRF-Token`）。
- **顶栏导航**：
  - **多节点总览**：全局节点健康对比。
  - **节点配置**：各节点期望配置与实际生效配置管理。
  - **节点 Token**：独立 Token 签发、轮换与吊销。
- **状态指示**：右侧实时显示 WebSocket 连接状态（`WS 已连接` / `WS 重连中` / `WS 连接中` / `WS 离线`）、SQLite 存储体积与已提交批次数（异常时显示 `存储异常`）、浅色/深色主题切换与登出按钮。

## 多节点总览与节点详情

### 多节点对比总览（Overview）

展示所有已知节点的在线状态、数据年龄、CPU、SoftIRQ 时间占比、内存、主网卡速率、Conntrack 使用率、主动探测 RTT 及活跃 `BoostLease` 状态。点击节点即可进入详情页。

### 节点详情页（Node Detail）

支持在顶栏下拉框切换节点，以及在 **实时模式** 与 **历史模式** 间切换，包含 5 个子标签页：

| 子标签页 | 展示内容 | 订阅行为 |
| :--- | :--- | :--- |
| `metrics`（基础与网络图表） | `uPlot` 联动时序图（CPU、SoftIRQ、IOwait、`NET_RX`/`NET_TX` 次数、网卡速率/PPS、探测延迟等），共享时间游标与自适应容器宽度 | 实时模式下申请 `sys`、`net_if` `1000 ms` 提频租约，选择分核心后为 `sys` 请求明细 |
| `flows`（实时连接明细） | 按需拉取的 Conntrack 实时快照、TCP 状态分布、NAT 映射与过滤范围/截断状态 | 仅在未暂停且获本地策略允许时申请 `conntrack`（`include_details=true`，`1000 ms`） |
| `clients`（LAN 终端排行） | 实时及 30 天终端上下行流量、策略归属与观测覆盖状态（支持切换历史模式） | 实时模式下申请 `lan_clients` `2000 ms` 租约；历史模式零租约 |
| `domains`（域名归属分析） | 按观测点与方向展示 Top-N 估算域名、`other`、`unknown` 及归属覆盖率（支持切换 30 天历史） | 仅当节点 `domain_attr` 状态为 `ok`/`degraded` 且非历史模式时申请 `3000 ms` 租约 |
| `topology`（网络拓扑） | 接口列表（含 PPPoE 在线时长与 VLAN）、路由表、邻居表与 WireGuard Peer 状态 | 进入详情页拉取 `/api/v1/nodes/{node_id}/topology` 并接收实时拓扑推送 |

#### 逐核 CPU 模式

实时 CPU 图默认显示整机。选择 **分核心** 后，Hub 才为当前节点申请 CPU 明细，图表按可用核心显示 CPU、SoftIRQ、IOwait 和软中断速率。切回 **整机**、切换节点或页面、将浏览器切到后台及断开连接时释放明细需求，末订阅结束后清空 Hub 的逐核缓存。历史模式仅显示整机 CPU，隐藏分核心选择器。节点能力不匹配时，页面显示逐核明细不可用，整机图表仍可使用。

::: tip 暂停冻结与按需提频
- 切到浏览器后台（`document.hidden`）、切离当前标签页或进入 **历史模式** 时，前端自动释放提频租约并停止明细流订阅。
- 在 **实时连接流** 标签页点击暂停后，界面冻结现有表格快照供本地筛选，同时不再向 Hub 发送 `conntrack` 明细租约；基础图表仍可继续提频。
- Hub 端合并多浏览器订阅者的最短周期需求，慢客户端持续超限时自动断开并释放租约，避免队列膨胀。
:::

## 节点配置下发

在 **节点配置** 页面可编辑并推送各模块的期望配置（`enabled`、`interval_ms`、`topology_every_n`、`details_allowed`、`probe_targets`）。下发后页面并排显示：

- **期望配置与版本号**：Hub 记录的单调递增配置版本。
- **实际生效值与回执状态**：Agent 校验本地 `[policy]` 与 `[limits]` 后返回 `applied`、`clamped`、`rejected_policy`、`rejected_stale` 或 `rejected_invalid` 及具体原因。
- **缓冲与缺口统计**：Agent 上报的缓冲积压、淘汰批次、Hub 累计接收统计与 `SequenceGap` 区间。

## 存储容量与保留期

**节点配置** 页展示每分钟采样的主库、WAL、磁盘剩余、SQLite 空闲页面和写入速率。写入速率按整个 Hub 进程的 Linux `write_bytes` 增量除以实际采样时间计算。1 小时和 24 小时净增长使用主库和 WAL 的合计尺寸，采样覆盖不足时显示数据不足。

各层表、索引、活跃序列及 checkpoint 状态由后台最多每 15 分钟更新一次。稳态容量包含指标表、索引和序列字典，根据各层桶密度、保留期、每桶占用及近 24 小时的活跃序列估算。已结束的待处理桶计入重算积压，页面同时展示 Hub 实例启动以来的清理量和写入错误。

节点配置页只读显示三层趋势当前生效的保留期。通过 [Hub 配置](/reference/hub-config)修改，重启后生效。

## 节点 Token 生命周期管理

在 **节点 Token** 页面可执行：

- **签发**：为指定 `node_id` 生成高熵随机 Token（前缀 `plt_`），明文仅展示一次。
- **轮换**：签发新 Token 并支持短期并存宽限窗口（便于无中断滚动切换 Agent）。
- **吊销**：立即失效并主动关闭该 Token 绑定的全部存量 gRPC 流（`ControlStream`、`TelemetryStream`、`FlowStream`、`CpuDetailStream`），不影响其他节点。
