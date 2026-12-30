# 通信协议与 API 参考

本页严格对照 `crates/pilotd-proto/proto/pilotd/v1/pilotd.proto`、`crates/pilotd-hub/src/api/mod.rs` 与 `crates/pilotd-hub/src/api/dto.rs`。

## 1. Agent ↔ Hub gRPC（`pilotd.v1.PilotdService`）

所有 Agent 均使用 HTTP/2（直连 h2c、经 HTTPS 代理或本机 UDS）主动连接 `pilotd-hub`。协议提供四条监控 RPC 流，另有可选的防火墙、软件包和系统服务管理流、用户与登录、硬件资产、磁盘、监听端口、进程、DHCP 和 dae 查询流，以及独立的 SSH 终端流和 Zellij Shell 流。

```protobuf
service PilotdService {
  rpc ControlStream(stream AgentControl) returns (stream HubControl);
  rpc TelemetryStream(stream TelemetryFrame) returns (stream MetricAck);
  rpc FlowStream(stream FlowSnapshot) returns (FlowStreamAck);
  rpc CpuDetailStream(stream CpuDetailSnapshot) returns (CpuDetailStreamAck);
  rpc UsersStream(stream UsersResponse) returns (stream UsersRequest);
  rpc HardwareAssetsStream(stream HardwareAssetsResponse) returns (stream HardwareAssetsRequest);
  rpc PackagesStream(stream PackagesResponse) returns (stream PackagesRequest);
  rpc DaeStream(stream DaeResponse) returns (stream DaeRequest);
  rpc PortsStream(stream PortsResponse) returns (stream PortsRequest);
  rpc DiskStream(stream DiskResponse) returns (stream DiskRequest);
  rpc ProcessStream(stream ProcessResponse) returns (stream ProcessRequest);
  rpc DhcpStream(stream DhcpResponse) returns (stream DhcpRequest);
  rpc TerminalStream(stream SshFrame) returns (stream SshFrame);
  rpc ShellStream(stream ShellFrame) returns (stream ShellFrame);
  rpc SystemdStream(stream SystemdResponse) returns (stream SystemdRequest);
}
```

### 认证与握手

- 先建立 `ControlStream` 并发送 `HelloReq`（含 `node_id`、16 字节随机进程 `session_id`、`protocol_version`、模块能力清单 `capabilities`、本地配置版本、序号范围与在途窗口）。
- Hub 校验节点 Token（`Bearer plt_...`）与节点绑定关系后回复 `HelloAck`（返回 `conn_id`、已持久化 `acked_seq`、协商窗口与 `server_time_ms`）。
- 后续数据流在 Metadata 中携带 `x-conn-id`，每条 RPC 独立验证节点 ID 与 Token。

### 核心消息概览

| 流 | 上行（Agent → Hub） | 下行（Hub → Agent） |
| :--- | :--- | :--- |
| `ControlStream` | `HelloReq`、`ConfigAck`、`NodeStatusReport`、`ControlPing`、`LeaseAck` | `HelloAck`、`ConfigPush`、`BoostLeaseUpdate`、`BoostLeaseRelease`、`ControlPong`、`ErrorNotice` |
| `TelemetryStream` | `TelemetryFrame`（常规批次 `batch`、闭区间 `gap` 或实时帧 `realtime`） | `MetricAck`（常规批次和缺口的累计已提交 `acked_seq`，实时帧不确认） |
| `FlowStream` | `FlowSnapshot`（含 `FlowEntry`、`TcpStateCount`、`ClientActiveFlows`、截断/覆盖标记） | `FlowStreamAck`（仅流结束时返回总量统计） |
| `CpuDetailStream` | `CpuDetailSnapshot`（租约、采集时间及逐核 CPU、SoftIRQ、IOwait、NET_RX/NET_TX） | `CpuDetailStreamAck`（仅流结束时返回接收统计） |
| `UsersStream` | `UsersResponse`（单个视图或错误码） | `UsersRequest`（请求 ID 和视图） |
| `DaeStream` | `DaeResponse`（有界快照或错误码） | `DaeRequest`（请求 ID 与视图） |
| `PortsStream` | `PortsResponse`（实时端口快照或错误码） | `PortsRequest`（仅请求 ID） |
| `HardwareAssetsStream` | `HardwareAssetsResponse`（当前设备清单或错误码） | `HardwareAssetsRequest`（仅请求 ID） |
| `DiskStream` | `DiskResponse`（当前磁盘快照或错误码） | `DiskRequest`（仅请求 ID） |
| `ProcessStream` | `ProcessResponse`（请求 ID、结果 JSON 或错误码） | `ProcessRequest`（限定作用域的按需请求） |
| `DhcpStream` | `DhcpResponse`（当前 IPv4 租约快照或错误码） | `DhcpRequest`（仅请求 ID） |
| `PackagesStream` | `PackagesResponse`（请求 ID、有界结果或错误码） | `PackagesRequest`（请求 ID、会话标识和类型化操作） |
| `ShellStream` | `ShellFrame`（本地 PTY 就绪、输出、状态） | `ShellFrame`（打开、输入、窗口大小、结束），单帧最多 16 KiB |
| `TerminalStream` | `SshFrame`（本机 SSH 服务响应） | `SshFrame`（Hub SSH 客户端字节，每帧最多 16 KiB） |
| `SystemdStream` | `SystemdResponse`（服务列表、操作结果或 journal 记录） | `SystemdRequest`（请求 ID、操作、单元名及游标） |

双方协商 `supports_dhcp` 后，Agent 在当前连接上开启 `DhcpStream`。Hub 按节点最多同时查询一次，全局最多 16 次，每次超时 8 秒。旧版本不协商此能力，其他监控流照常运行。

仅当 `HelloReq` 与 `HelloAck` 均设置 `supports_systemd` 时开启服务流，沿用当前节点、Token 及 `x-conn-id` 校验。基础操作为 List、Start、Stop、Logs、Follow 和 Cancel。双方协商 `supports_system_logs` 后增加 SystemLogs 和 SystemFollow，使用 `system_filter` 并保持 `unit` 为空。按请求 ID 关联响应，连接切换即丢弃旧请求，严禁补传。Logs 返回游标之前的记录，Follow 返回之后的记录，均不含游标本身。空游标读取最新一页。每页按时间升序，最多 200 条，内容受 256 KiB 预算限制。

编码约定：IPv4/IPv6/MAC/WireGuard 公钥采用紧凑原始 `bytes`（4/16/6/32 字节）；丢包率使用百万分比整数 `loss_ppm`；温度使用毫摄氏度 `temp_millicelsius`；真实零值设置 `DATA_QUALITY_OK` 与显式零值，无数据设置 `DATA_QUALITY_NO_DATA` 且省略数值字段。

### 逐核 CPU 明细

逐核明细通过客户端流式 RPC `CpuDetailStream` 发送。先协商独立的 `sys` 明细能力，由实时 Web 订阅中的 `module_id: "sys"` 和 `include_details: true` 申请租约。CPU 快照使用与普通数据流相同的 Token、节点和 `x-conn-id` 绑定，携带采集时间及租约标识。有效订阅期间可通过详情曲线接口读取逐核缓存，释放末订阅时清空。能力不匹配时，实时和历史接口仍提供整机指标。

逐核快照不参与 `MetricAck`、补传、历史接口或持久化。支持新协议的 Hub 对旧 Agent 上报的普通批次先过滤逐核样本，再按连续序号提交，空批次仍推进累计确认。设计约束见 [架构设计](/ARCHITECTURE)第 4 节。

## 2. Web ↔ Hub REST API

除 `/healthz` 与 `/api/v1/auth/login` 外，所有 `/api/v1/*` 接口均校验 `pilotd_session` Cookie；所有写操作（`POST` / `PUT` / `DELETE`）同时校验 `X-CSRF-Token` 请求头。

| 方法与路径 | 鉴权 | 说明与关键查询参数 |
| :--- | :--- | :--- |
| `GET /healthz` | 无 | 返回服务版本、Git SHA、HTTP 协议与存储健康快照 |
| `POST /api/v1/auth/login` | 无（限速） | 请求体 `{ "password": "1" }`，成功设置会话 Cookie 并返回 `csrf_token` |
| `GET /api/v1/auth/session` | 会话 | 返回当前有效会话及 `csrf_token` |
| `POST /api/v1/auth/logout` | 会话 + CSRF | 注销会话并关闭关联 WebSocket 连接 |
| `GET /api/v1/overview` | 会话 | 获取全部节点最新状态快照与存储摘要 |
| `GET /api/v1/nodes/configs` | 会话 | 列出所有节点期望/生效配置、能力、缓冲与缺口统计，`capacity` 返回生效历史保留期及后台缓存的 SQLite 容量、增长、进程写入和 checkpoint 采样 |
| `GET /api/v1/nodes/{node_id}/config` | 会话 | 读取指定节点配置详情 |
| `PUT /api/v1/nodes/{node_id}/config` | 会话 + CSRF | 下发 `UpdateNodeConfigRequestDto`（`modules` 列表） |
| `GET /api/v1/nodes/{node_id}/users/{view}` | 会话 | 单次读取本地账户、在线会话、登录历史或认证失败，禁止缓存 |
| `GET /api/v1/nodes/{node_id}/shell` | 会话 | 返回固定会话名 `session`，Hub 未授权返回 403，离线或未启用返回 503 |
| `GET /api/v1/nodes/{node_id}/terminal` | 会话 | 返回固定 SSH 账号，Hub 未配置时返回 403，节点离线或无能力时返回 503 |
| `GET /api/v1/nodes/{node_id}/hardware-assets` | 会话 | 查询节点硬件资产和固件版本，禁止缓存 |
| `GET /api/v1/nodes/{node_id}/disks` | 会话 | 只读查询 Agent 主机磁盘及 Btrfs 子卷，禁止缓存 |
| `POST /api/v1/nodes/{node_id}/processes` | 会话 + CSRF | `{"scope":"list","io":false}` 查询当前可见进程和覆盖状态。指定实例后可读取资源、线程、内存、描述符统计 |
| `GET /api/v1/nodes/{node_id}/firewall` | 会话 | 读取 nftables、日志排行与已授权的托管状态，禁止缓存 |
| `POST /api/v1/nodes/{node_id}/firewall` | 会话 + CSRF | 预览、试应用、确认或回滚托管表 |
| `GET /api/v1/nodes/{node_id}/dae/{view}` | 会话 | 读取一次 dae 快照，禁止缓存 |
| `GET /api/v1/nodes/{node_id}/monitors/dae/catalog` | 会话 | 枚举指定区间可查询的节点与出站维度 |
| `GET /api/v1/nodes/{node_id}/dae/selections` | 会话 | 读取观测到的选路变化，最新在前 |
| `GET /api/v1/nodes/{node_id}/ports` | 会话 | 查询本机 TCP 监听和 UDP 绑定，禁止缓存 |
| `GET /api/v1/nodes/{node_id}/dhcp` | 会话 | 只读查询当前 dnsmasq IPv4 租约，禁止缓存 |
| `GET /api/v1/nodes/{node_id}/systemd/services` | 会话 | 返回 `services`，包含运行状态、开机启动状态与两项授权 |
| `POST /api/v1/nodes/{node_id}/systemd/actions` | 会话 + CSRF | 请求体 `{ "unit": "nginx.service", "action": "start" }`，仅允许 start、stop。结果未知时重新查状态 |
| `GET /api/v1/nodes/{node_id}/systemd/system-logs` | 会话 | 可选 `category`、`max_priority`、`cursor`，只读精选系统日志，禁止缓存 |
| `GET /api/v1/nodes/{node_id}/systemd/logs` | 会话 | 必填 `unit`，可选 `cursor`，返回 `entries` 和 `has_more`，禁止缓存 |
| `GET /api/v1/nodes/{node_id}/metrics` | 会话 | 参数：`metric_id`（必填）、`labels_json`、`start_ms`、`end_ms` |
| `GET /api/v1/nodes/{node_id}/history` | 会话 | 参数：`metric_ids`（逗号分隔，最多 `16` 个）、`labels_json`、`start_ms`、`end_ms`（跨度上限 `366` 天）、`max_points`（默认 `300`，上限 `2000`） |
| `GET /api/v1/nodes/{node_id}/series` | 会话 | 节点详情实时曲线。默认 `cpu=total`。有有效逐核订阅时，`cpu=cores` 取首个可用核心，`cpu=cpu0` 等选择相应核心。可用 `iface` 选择接口。传 `memory=true` 附带[内存序列](#内存序列) |
| `GET /api/v1/nodes/{node_id}/topology` | 会话 | 接口、路由、邻居与 WireGuard Peer 快照 |
| `GET /api/v1/nodes/{node_id}/probes` | 会话 | 主动探测目标汇总（RTT、抖动、`loss_ppm`、DNS 耗时） |
| `GET /api/v1/nodes/{node_id}/conntrack` | 会话 | 常规监控下的 Conntrack 容量、使用率与每 CPU 异常统计 |
| `GET /api/v1/nodes/{node_id}/traffic_summary` | 会话 | TC 与 `cgroup_skb` 观测摘要 |
| `GET /api/v1/network/names` | 会话 | `ips` 传入逗号分隔的地址，最多 8 个。只反查公网单播地址，最多并发 8 个，等待 2 秒。Hub 内存最多缓存 4096 项，成功 1 小时、失败 1 分钟。缺项或空值时显示 IP |
| `GET /api/v1/nodes/{node_id}/lan_clients/peers` | 会话 | [设备、接口、对端和曲线](../guide/ebpf-and-routing.md#终端与对端通信)，历史追加 `/history` |
| `GET /api/v1/nodes/{node_id}/lan_clients` | 会话 | 实时 LAN 终端流量排行 |
| `GET /api/v1/nodes/{node_id}/lan_clients/history` | 会话 | 30 天终端小时归档；参数：`start_ms`、`end_ms`、`scope`、`limit` |
| `GET /api/v1/nodes/{node_id}/domains` | 会话 | 实时域名归属排行；参数：`obs`、`direction` |
| `GET /api/v1/nodes/{node_id}/domains/history` | 会话 | 30 天域名小时归档；参数：`start_ms`、`end_ms`、`obs`、`direction`、`limit` |
| `GET /api/v1/tokens` | 会话 | 列出 Token 元数据（不含明文）；可选参数：`node_id` |
| `POST /api/v1/tokens` | 会话 + CSRF | 签发新节点 Token（明文仅本次响应返回一次） |
| `POST /api/v1/tokens/{token_id}/rotate` | 会话 + CSRF | 轮换 Token 并支持短期宽限期共存 |
| `POST /api/v1/tokens/{token_id}/revoke` | 会话 + CSRF | 吊销 Token 并关闭关联的存量 gRPC 流 |
| `DELETE /api/v1/tokens/{token_id}` | 会话 + CSRF | 同 `revoke` 吊销语义 |

### 内存序列

`sys` 读取一次 `/proc/meminfo`，以字节上报 Gauge。历史接口查询 `metric_ids=sys.mem.breakdown_bytes`，通过 `labels_json` 中的 `layer` 区分各层。参考 [Munin memory](https://gallery.munin-monitoring.org/plugins/munin/memory/) 和 [Linux 内核字段说明](https://docs.kernel.org/filesystems/proc.html)。

| `layer` | 计算口径 |
| --- | --- |
| `apps` | `MemTotal` 减去以下已知物理分层的合计 |
| `page_tables`、`per_cpu`、`swap_cache` | `PageTables`、`Percpu`、`SwapCached` |
| `slab`、`shmem` | `Slab`、`Shmem` |
| `cached` | `Cached - Shmem`，避免重复计入共享内存 |
| `buffers`、`free` | `Buffers`、`MemFree` |

另有无标签的 `sys.mem.committed_bytes`、`sys.mem.mapped_bytes`、`sys.mem.active_bytes`、`sys.mem.inactive_bytes`，对应 `Committed_AS`、`Mapped`、`Active`、`Inactive`。沿用 `sys.mem.total_bytes`、`sys.mem.available_bytes`、`sys.mem.used_bytes`、`sys.swap.total_bytes` 和 `sys.swap.used_bytes`。缺少可选字段时该层无数据，未分类容量留在 `apps`。缺少空闲值或分层计算下溢时整个物理栈无数据。Swap 用量为 `SwapTotal - SwapFree`，独立于物理栈。

实时 `/series?memory=true` 的 `memory` 字段以总量采样的 `timestamps_ms` 为时间轴，`intervals_ms` 为采样周期，`provisional` 表示该时刻存在尚未确认的样本。`values` 按层名或无标签指标的完整 ID 返回等长数组，缺失值为 `null`。省略参数时响应不含 `memory`。

### 系统日志

`category` 为空时返回全部精选事件，也可使用 `alert`（全部警告及以上）、`host`、`login`、`oom` 或 `service`。`max_priority` 限制级别数值上限（0–7）。每条记录包含 `cursor`、`timestamp_ms`、`priority`、`source`、`category` 和最多 4 KiB 的 `message`。

每次最多检查 4096 条候选记录。返回 `entries` 和 `has_more`。向前翻页传入上一页的 `scan_cursor`，即使空页也能前进。跟随从最新一页的 `newest_cursor` 开始。切换条件应清空游标。过期返回 HTTP 410，旧 Agent 返回 501，本机关闭或权限不足返回 403。

### 用户与登录

Hello 双方协商 `supports_users`，Hub 按节点当前连接和请求 ID 匹配响应。只接受 `accounts`、`sessions`、`history` 和 `failures` 四种 `view`。每节点最多一个在途查询，全局最多 16 个，超时 8 秒。旧节点返回 `unsupported`，本机关闭返回 `denied`。数据源不可用时区分 `permission_denied`、`not_found`、`unsupported` 和 `failed`。

响应含 `collected_at_secs`、`view`、`source`、`warnings`、`truncated`。仅填充当前视图的 `accounts`、`sessions`（含历史）或 `failures` 数组。时间戳为 Unix 秒，缺失的最后登录、退出和空闲秒数为 null。每次最多 1024 行，协议响应最多 512 KiB。会话枚举最多检查 256 项，二进制登录文件和 journal 分别最多扫描最近 4096 条候选。前端筛选和统计只覆盖返回结果。

### nftables 防火墙

双方通过 `supports_firewall` 协商 `FirewallStream`。按当前连接和请求 ID 匹配，Hub 在该流上全局最多 16 个在途请求，单节点 1 个，超时 8 秒。Agent 限制规则集读取突发 6 次，之后每秒恢复一次。请求 JSON 最多 32 KiB，响应最多 768 KiB，均为 `no-store`。GET 返回 `collected_at_secs`、`ruleset`、`logs` 和 `management`。计数使用十进制字符串。没有管理授权时 `management` 为空。日志失败仅在 `logs.error` 标明原因。

POST 使用 `action` 选择操作。不能下发原始命令、配置文件或路径。具体字段含义、作用范围、失败恢复及权限见[防火墙操作指南](../guide/firewall)。

| 动作 | 附加字段 | 结果 |
| --- | --- | --- |
| `preview` | `config` 包含 `rules`、`forwards`、`allowlist`、`denylist` 四个数组。仅当 `management.missing` 为真时，可附加 `recreate: true` 显式重建 | 校验并返回预览、规范化配置、一次性 `ticket` 和 `expires_at` |
| `restore` | 无 | 对上版备份执行预览 |
| `apply` | 预览返回的 `ticket` | 进入待确认状态，返回新的 `ticket`、`confirm_by` 和 `management` |
| `confirm` 或 `rollback` | 试应用返回的 `ticket` | 返回实际管理状态 `management` |

Hub 生成绑定 Web 会话和节点连接的 `actor`。凭据和配置不得写入请求日志。未授权、冲突及繁忙分别返回 403、409 和 429。连接切换或超时后写入结果可能未知，先重新读取节点状态。

### dae 透明代理

双方协商 `supports_dae`，按节点连接、请求 ID 和视图校验。只接受 `overview`、`connections`、`dns` 和 `diagnostics`。Hub 合并同视图并发查询。Agent 的原生请求仅发往本机固定端点，单轮网络超时 1.5 秒，上游单响应最多 2 MiB。传回 Hub 的快照 JSON 最多 512 KiB。概览最多显示 256 个节点和 128 个组。连接按 TCP 和 UDP 各取最多 100 条，DNS 缓存和记录各 100 条。诊断手动刷新间隔至少 15 秒。

响应包含 `view`、`collected_at_ms`、`truncated`、`errors` 及同名视图数据。某一来源失败时 `errors` 仅包含分区和错误码。自动模式尚未发现服务时返回 `not_found`，需要密钥时可返回 `permission_denied`。如仅能读取进程状态，`overview.process` 包含 PID、运行时长、内存、线程数和 API 状态，`runtime` 为空且不生成历史指标。其他整体失败可返回 `disabled`、`denied`、`unsupported`、`offline`、`unavailable`、`busy`、`timeout`、`too_large` 或 `invalid_response`。详见[本机授权和统计口径](../guide/dae)。

历史目录与切换查询均接收 `start_ms`、`end_ms`。用目录中的 `labels_json` 精确查询 `/history` 的 `dae.node.latency_ms`、`dae.node.availability` 或 `dae.outbound.upload_bytes_rate`、`dae.outbound.download_bytes_rate`。可用率用 `ratio_num / ratio_den`，分母为零时留空。切换查询按左闭右开区间返回 `events` 和 `truncated`，最多 500 条，每条包含观测时间、组、协议及变化前后的节点。

### 监听端口

双方在 Hello 中协商 `supports_ports`。每节点合并并发请求，全局最多 64 个等待中的 HTTP 查询和 16 个在途读取，8 秒超时。Agent 每秒最多扫描一次，端口与进程归属各限 200 毫秒，最多检查 8192 个套接字、8192 个 procfs 目录项和 32768 个描述符。最多返回 2000 个端点、4096 项进程归属，协议响应不超过 512 KiB。未协商返回 `unsupported`，本机关闭返回 `denied`，过频返回 `busy`。

`session` 与进程接口共用连接标识，`collected_at_secs` 为采集时间。`endpoints` 含 `protocol`（`tcp` 或 `udp`）、`address`、`port`、`ifindex`（0 表示未指定接口）和 `owners`。各归属含 `pid`、十进制字符串 `start_ticks`、`name`、`user` 和可为空的 `unit`。不会返回命令行、文件路径或套接字 inode。

`partial` 或 `truncated` 表示端口读取不完整或数量受限。仅归属受限时分别用 `owners_restricted` 和 `owners_partial` 表示本机策略关闭和部分可读。快照只供实时查询，不写入监控历史或断网队列。

### 进程快照

Hello 双方协商 `supports_process` 后，Agent 在当前控制连接上开通独立查询流。请求 ID 只在当前流内匹配。Hub 合并并发同类请求，Agent 在最小间隔内共享一次采样。快照包含 `session`（当前连接的公开标识）、`sampled_at_ms`、`rows`、`min_interval_ms`、`scanned`、`incomplete`（扫描不完整）、`truncated`（返回截断）。`pid` 和字符串 `start_ticks` 连同节点和连接标识用于区分进程实例。可选的 `io` 仅当本机允许时生效。未获得速率或权限时对应值为 null。错误以 `error` 返回，如 `unsupported`、`offline`、`denied`、`busy`、`timeout`。不产生普通指标、补传或历史。

指定实例时，POST 传入 `session`、整数 `pid`、字符串 `start_ticks` 和作用域 `detail`、`threads`、`memory` 或 `fds`。前三个字段取自列表响应。结果包含当前 `session`、`pid`、`start_ticks`、采样时间、本机生效周期、可确认的服务单元（`unit`）、日志授权（`can_view_logs`）以及该作用域的 `data`。实例或连接变化返回 `stale_target`，精查冷却返回 `cooldown`。Hub 校验返回身份并仅转发相应的字段。进程资源、线程数据由基线计算速率，重连接入后重新预热。

### 进程操作

在同一进程端点使用实时快照返回的 `session`、`pid` 和十进制字符串 `start_ticks`。Hub 将请求绑定到当前节点连接及登录会话。以下作用域要求本机显式开启进程控制。

| `scope` | 附加请求字段 | 响应 |
| --- | --- | --- |
| `permissions` | 无 | `signals` 和目标当前的 `state` |
| `prepare` | `signal` | 目标摘要、`ticket` 和 `expires_in_ms` |
| `commit` | `signal`、`ticket` | `status: sent` |
| `observe` | `signal`、`ticket` | `sent`、`exited`、`stopped` 或 `continued` |
| `cancel` | `signal`、`ticket` | `status: cancelled` |

`signal` 只接受 `TERM`、`KILL`、`STOP`、`CONT`。同一确认最多提交一次，确认或观察句柄最多保留 10 秒。目标不一致返回 409，目标受保护返回 403，过期或已提交的确认返回 410。结果未知时返回 504 和 `result_unknown`，请重新查询当前状态。

### 软件包管理

协商 `supports_packages` 后使用独立流，结果最多 2 MiB。下表路径相对于 `/api/v1/nodes/{node_id}/packages`，均要求登录，POST 还需 CSRF。响应禁止缓存。

| 方法与路径 | 请求 |
| --- | --- |
| GET 根路径、GET `/search` | `q`、`source`、`reason`、`sort`、从零开始的 `page`，每页 50 条 |
| GET `/detail` | `name` 和 `source`，已安装使用 `local` |
| POST `/updates` | 开始检查更新 |
| POST `/prepare` | JSON 字段 `action`、`name`、`source`、`recursive`。安装用 `install` 和仓库名或 `aur`，卸载用 `remove` 和 `local`，全系统升级用 `upgrade`、空包名和 `repo`。仅卸载可递归 |
| GET `/tasks`、GET `/tasks/{id}` | 当前任务和最近 16 条内存记录，或指定任务 |
| POST `/build`、POST `/commit` | 分别提交 `review` 和 `ready` 阶段的 `id`、`ticket`，仅原会话和节点连接可用 |
| POST `/tasks/{id}/cancel` | 提交前申请取消 |

未授权返回 403，确认失效或已经提交返回 409，忙时返回 429。写请求返回任务状态，完成结果以查询为准。超时或重连后先核对任务，不自动重放。参见[操作说明](../guide/packages.md)。

### 硬件资产

双方协商 `supports_hardware_assets` 后按当前连接和请求 ID 查询。Hub 合并同节点并发读取，最多同时处理 16 个在途资产查询和 64 个等待中的 HTTP 资产请求，超时 8 秒。Agent 最快每秒扫描一次，单次最多返回 256 个内存槽、1024 个 PCI 功能、512 个 USB 设备和 256 个网卡接口，协议响应上限 512 KiB。未协商返回 `unsupported`，本机关闭返回 `denied`，过频返回 `busy`，离线返回 `offline`。

响应的 `collected_at_secs` 为采集时间。整机摘要在 `system`，其余清单为 `memory`、`pci`、`usb`、`nics`。缺失文本为空字符串，未知数值或安装状态为 null。`identifiers_allowed` 为 false 时，序列号、UUID 和 MAC 均为空。`warnings` 按来源报告权限不足、不可用、读取不完整和截断，达到上限时 `truncated` 为 true。仅支持只读在线快照。

### 磁盘快照

`HelloReq` 和 `HelloAck` 均启用 `supports_disk` 时，Agent 开启与当前控制连接绑定的 `DiskStream`。Hub 按请求 ID 匹配响应，单节点最多一个在途磁盘请求，全局最多 16 个，超时 8 秒。未协商时返回 `unsupported`，本机策略关闭时返回 `denied`。其他查询错误沿用 DHCP 的离线、连接、权限、繁忙、超时和失败错误码。

响应包含 `collected_at_secs`（Unix 秒）、`devices`（通过 `parents` 关联的内核设备名）、`filesystems`（成员设备、挂载点及总量、已用和可用字节）、`subvolumes`（通过 `filesystem_id` 关联文件系统，含子卷 ID、路径、挂载点及配额统计）。缺失的字节数为 `null`。只有 `quota_status=ok` 返回引用量和独占量。其他值为 `disabled`、`simple`、`inconsistent`、`unavailable` 和 `permission_denied`。部分读取失败标记 `partial`，达到列表上限（每组 2048 条）或编码上限（1 MiB）等限制时标记 `truncated`。

### DHCP 租约快照

返回 `collected_at_secs`（Agent 采集时间）、`leases`、`truncated`（结果不完整）和 `malformed_lines`（跳过的坏行数）。每条租约包含 `ip`、`mac`、`hostname`、`client_id` 和 `expires_at_secs`。时间均为 Unix 秒，过期时间为 0 表示无限租期。主机名和客户端 ID 未提供时返回空字符串。

正常空结果为 HTTP 200 和空数组。错误码包括 `denied`（未授权）、`permission_denied`（缺少文件权限）、`unconfigured`（未配置文件）、`not_found`（文件或节点不存在）、`unsupported`（不支持）、`offline`（离线）、`unavailable`（连接不可用）、`busy`（繁忙）、`timeout`（超时）和 `failed`（读取或响应校验失败）。

### 终端 WebSocket

`GET /api/v1/nodes/{node_id}/terminal/ws` 校验 Cookie 和 Origin 后升级。10 秒内发送 `TerminalLoginDto` 文本帧（会话 CSRF、SSH 口令、行列数）。Hub 检查 CSRF 后建立 SSH 连接，核对主机密钥后才尝试账号认证。收到 `ready` 后，输入输出使用二进制帧。客户端输入每帧最多 16 KiB，窗口变更发送 `TerminalResizeDto` 文本帧。每处理完一帧输出返回文本 `ack`，最多积压八帧，确认停滞 10 秒则关闭。终止前尽可能返回固定状态码，如 `auth`、`host_key`、`busy` 或 `closed`。禁止缓存或记录帧内容。

### Shell WebSocket

`GET /api/v1/nodes/{node_id}/shell/ws` 使用相同的 Cookie、Origin、CSRF、超时和流量限制。首帧 `ShellLoginDto` 仅含 `csrf_token`、`cols`、`rows`。收到 `ready:<用户名>` 后按终端协议收发输入、输出、窗口变化和确认。断开只分离客户端。用户二次确认后发送文本 `end`，成功返回 `ended`，失败返回 `end_failed`。缺少 Zellij 返回 `missing`，账号不允许返回 `account`。详见 [Shell 与 Zellij](../guide/shell.md)。

### 监控周期与历史粒度

节点配置的 `interval_ms` 表示常规监控周期，`realtime_interval_ms` 表示实时监控周期，单位为毫秒。旧配置省略实时周期或传入 0 时继承 Agent 本机设置。常规监控默认 30 秒，实时监控默认 1 秒，均受本机限制。

Hub 在 `HelloAck` 中声明 `supports_realtime_metrics`。Agent 通过 `TelemetryFrame.realtime` 发送实时监控的额外样本和对端窗口。Hub 只更新内存，不分配确认序号。旧版 Hub 仅接收常规监控数据。常规批次中的 `MetricBatch.history_only` 表示实时样本和对端窗口已单独发送，避免重复计量。

近期历史返回 `source_tier = "30s"`，展示粒度至少 30000 毫秒。旧的 10 秒记录在查询时合并，原有保留期继续生效。

## 3. WebSocket 实时订阅（`GET /api/v1/ws`）

握手时必须同时通过：
1. 有效 `pilotd_session` Cookie；否则返回 `401`。
2. `Origin` 请求头须匹配 `http://<Host>`（`auth.public_https = true` 时为 `https://<Host>`） 或 `auth.trusted_origins`；缺失或不匹配返回 `403`。

### 客户端消息（`WsClientMessage`）

```json
{
  "type": "subscribe",
  "node_ids": ["router-main"],
  "modules": ["sys", "net_if"],
  "requests": [
    {
      "node_id": "router-main",
      "module_id": "conntrack",
      "interval_ms": 1000,
      "include_details": true
    }
  ],
  "view": "detail"
}
```

服务日志独立使用 `{"type":"journal_follow","node_id":"router-main","unit":"nginx.service","cursor":""}` 跟随，系统日志使用 `{"type":"system_journal_follow","node_id":"router-main","subscription_id":1,"category":"","max_priority":null,"cursor":""}`。每次跟随使用新的无符号 32 位订阅编号。每条连接同时跟随一个日志目标，后者替换前者。发送 `{"type":"journal_cancel"}` 取消。游标失效时重新查询。

也支持心跳消息：`{ "type": "ping", "id": "req-1" }`。

### 服务端消息（`WsServerMessage`）

| `type` | 载荷与语义 |
| :--- | :--- |
| `snapshot` | `snapshot`（`OverviewSnapshotDto`），建连或重连时的初始全量快照 |
| `delta` | `server_time_ms`、`node`、`points`、`storage`，实时增量指标 |
| `flow_snapshot` | `snapshot`（`FlowSnapshotDto`），仅保留最新一帧，过时帧直接替换 |
| `flow_cleared` | `node_id`，最后一个订阅释放或授权撤销时清空前端明细视图 |
| `topology` | `topology`（`NodeTopologyDto`），最新拓扑快照 |
| `lease_status` | `node_id`、`leases`（`ActiveLeaseDto[]`），当前生效的实时监控租约 |
| `system_journal` | `node_id`、`subscription_id`、`entries` 和 `error`，仅发送给请求方 |
| `journal` | `node_id`、`unit`、`entries` 和 `error`，仅发送给请求方 |
| `pong` | `id`、`server_time_ms`，心跳应答 |
| `error` | `message`，订阅参数或权限错误提示 |

### Agent 自身诊断

同一进程查询接口接受 `{"scope":"agent"}`，只查询本次连接的 Agent。可选 `threads:true` 展开线程，或单独传 `inspect:true` 请求已授权的内存与 FD 分类精查。两者互斥，均不接受 PID 和整表 I/O 选项。返回采样时间、开销与连接标识。普通诊断同时包含资源、模块和传输状态，精查仅返回允许的分项及可用性。拒绝授权返回 `denied`，精查 30 秒内重复请求返回 `busy`。

## 节点监控窗口

已登录的 Web 会话通过 `GET /api/v1/nodes/{node_id}/monitors/{monitor}` 查询实时缓存。`monitor` 可取 `disk-io`、`psi`、`hardware`。返回最近 180 个采样时刻，最多 192 条序列。各序列的 `values` 与 `timestamps_ms` 对齐，缺失值为 `null`。时间轴包含同次 sys 采集的内存采样，设备消失后旧读数不会延用。`provisional` 表示包含待提交样本，`truncated` 表示截断。该查询不创建租约。历史沿用节点 `history` 接口。

历史设备列表通过同一路径下的 `/catalog?start_ms=…&end_ms=…` 读取序列字典，返回同一窗口结构，时间轴和值数组为空。磁盘列表取 `in_flight` 的标签，历史指标查询带所选设备的原始 `labels_json`，只读取这块盘的时间桶。硬件健康列表包含传感器及属性的各组标签，选定传感器后分别查询其读数、阈值和告警。
