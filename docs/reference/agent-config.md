# `pilotd-agent` 配置与 CLI 参考

本页参数严格对照 `crates/pilotd-agent/src/main.rs` 与 `crates/pilotd-agent/src/config.rs`。所有配置节均启用 `#[serde(deny_unknown_fields)]`，存在未知字段时启动与 `--check-config` 均会拒绝。

## `[packages]` 本机软件包策略

[Arch 软件包管理](../guide/packages.md)使用独立套接字。新装和升级时缺省值相同，Hub 不能远程放宽策略。

| 字段 | 类型 | 默认 | 作用 |
| --- | --- | --- | --- |
| `allow_query` | bool | `true` | 允许浏览、搜索与检查更新，关闭后拒绝全部包管理操作 |
| `allow_manage` | bool | `true` | 允许安装、升级、卸载与任务控制，主机变更需要网页确认 |
| `allow_aur` | bool | `true` | 允许查询 AUR、匹配外部包名并在具备管理权限时审阅、构建和安装 |

## 命令行参数

```text
pilotd-agent [--version | --version-json] [--config <path>] [--check-config [--syntax-only]]
```

| 参数 | 说明 |
| :--- | :--- |
| `--version` | 输出人类可读版本、Git SHA、脏状态与构建时间 |
| `--version-json` | 以 JSON 格式输出构建版本信息 |
| `--config <path>` | 指定 TOML 配置文件路径（默认 `/etc/pilotd/agent.toml`） |
| `--check-config` | 校验配置文件、白名单规则及 `ca_cert` / `token_file` 存在性后退出 |
| `--syntax-only` | 仅配合 `--check-config` 使用，跳过 `ca_cert` / `token_file` 存在性检查 |
| `-h`, `--help` | 打印用法说明 |

运行时说明：`pilotd-agent` 默认使用 Tokio `current-thread` 单线程异步运行时（阻塞采集进入有界阻塞池），以压低弱机常驻内存开销。

## `[node]`（可选）

省略整节或仅省略 `node_id` 时，Agent 在加载配置时读取本机主机名。签发 Token 时须使用相同的节点 ID。若主机名可能变更、与其他节点重名或无法读取，请显式配置唯一且固定的 `node_id`。

| 字段 | 类型 | 默认值 | 说明 |
| :--- | :--- | :--- | :--- |
| `node_id` | string | 当前主机名 | 节点唯一标识，显式填写时不可为空白 |
| `state_dir` | path | `"/var/lib/pilotd/agent"` | 保存离线配置快照 `effective-config.json`（权限 `0600`） |

## `[hub]`（必填）

| 字段 | 类型 | 默认值 | 校验约束与说明 |
| :--- | :--- | :--- | :--- |
| `transport` | string | 必填 | 本机 `"uds"`、明文直连 `"http"` 或 HTTPS 代理 `"tls"` |
| `uds_path` | path \| none | 无 | `transport = "uds"` 时必填 |
| `url` | string \| none | 无 | 远程必填。`http` 对应 `http://主机[:端口]`，`tls` 对应 `https://主机[:端口]`，不支持路径前缀 |
| `ca_cert` | path \| none | 无 | HTTPS 代理可指定信任根，默认使用系统根证书。HTTP 直连时移除此项和 `server_name`。非 `--syntax-only` 时须存在 |
| `server_name` | string \| none | 无 | 可选 TLS 证书校验域名 |
| `token_file` | path \| none | 无 | 节点 Token 文件路径；非 `--syntax-only` 时须存在 |
| `http2_keepalive_secs` | u64 | `20` | HTTP/2 保活探测间隔（秒） |
| `http2_keepalive_timeout_secs` | u64 | `45` | HTTP/2 保活超时（秒） |

## `[policy]`（本机授权）

监测开关默认允许，省略配置节、保留空节或仅配置部分字段均适用。`[hub]` 为必填，省略 `[node]` 时使用主机名和默认状态目录。Hub 不能覆盖本机限制。

**升级前请核对现有配置和 `.pacnew`。** 旧模板写入的 `false` 仍会禁用相应监测。删除该行或改为 `true`，检查配置并重启 Agent 即可恢复默认值。请限制 Hub 登录来源。

| 字段 | 类型 | 默认值 | 说明 |
| :--- | :--- | :--- | :--- |
| `allow_ebpf_tc` | bool | `true` | 允许 eBPF TC 流量计量与 `lan_clients` 归属 |
| `allow_ebpf_cgroup` | bool | `true` | 允许 `cgroup_skb` 本机服务流量计量 |
| `allow_firewall` | bool | `true` | 允许查看[防火墙](../guide/firewall)规则集和计数，关闭同时拒绝管理操作 |
| `allow_firewall_logs` | bool | `false` | 允许汇总内核拦截日志，另需 `systemd.system_logs_enabled` |
| `firewall_log_prefixes` | 字符串数组 | `["pilotd-drop", "pilotd-reject"]` | 最多 16 个明确标识拦截的前缀，每个最多 127 字节，无控制字符，空列表关闭排行 |
| `allow_firewall_management` | bool | `false` | 允许所有登录者试应用和确认专用表 `inet pilotd` 的变更。需要查询权限和持久可写的状态目录 |
| `allow_conntrack_details` | bool | `true` | 允许在有订阅期间读取 Conntrack 连接明细与 NAT 映射 |
| `allow_domain_tracking` | bool | `true` | 允许 DNS/TLS SNI 域名归属估算 |
| `allow_users_query` | bool | `true` | 在可信管理网络中按需查看[用户与登录](../guide/web-console.md#用户与登录)，修改后重启 Agent。读取 journal 还受系统日志开关、白名单和排除规则限制 |
| `allow_shell` | bool | `true` | 允许接通[本机 Zellij 服务](../guide/shell.md)，Agent 连接 Hub 时检查套接字，显式设为 `false` 可禁用 |
| `shell_socket` | 绝对路径 | `/run/pilotd-shell.sock` | 仅对接本机受限的 pilotd-shell Unix 套接字 |
| `terminal_ssh_port` | 1–65535 | 未设置，关闭 | 仅允许对接本机回环 SSH 服务，需配合 [Hub 指纹与账号设置](../guide/remote-terminal.md) |
| `allow_ports_query` | bool | `true` | 允许按需查看[监听端口](../guide/web-console.md#监听端口)。设为 `false` 并重启 Agent 可关闭。进程归属还需 `process.allow_list` 与 `process.allow_fd_summary` 同时开启。被 `systemd.exclude` 排除的归属不显示，端口本身仍可见 |
| `allow_hardware_query` | bool | `true` | 允许登录用户按需查看[硬件资产](../guide/web-console.md#硬件资产)。本机设置为 `false` 后拒绝整个查询 |
| `allow_hardware_identifiers` | bool | `false` | 硬件查询开启时设置为 `true`，所有已登录用户均可查看完整序列号、系统 UUID 和当前网卡 MAC。修改后重启 Agent。此项仅控制硬件资产接口 |
| `allow_disk_query` | bool | `true` | 允许登录用户按需查看本地磁盘、分区、挂载点和已挂载的 Btrfs 子卷。设为 `false` 并重启 Agent 可关闭 |
| `allow_lan_peers` | bool | `true` | 允许上报[内网设备对端统计](../guide/ebpf-and-routing.md#终端与对端通信)，还需允许 TC 并启用 `ebpf_net` 和 `lan_clients` |
| `allow_dhcp_leases` | bool | `true` | 允许读取本地 DHCP 租约文件关联终端主机名 |
| `allow_dhcp_query` | bool | `true` | 允许 Hub 按需查询 dnsmasq 的 IPv4 租约 |
| `dhcp_lease_file` | path \| none | 自动查找 | 两项租约授权共用的本地 dnsmasq 租约文件路径 |
| `probe_targets` | string[] | `[]` | Arch 模板为 `["icmp://127.0.0.1"]`，显式空数组不探测。主动探测允许规则白名单（`icmp://`、`tcp://`、`dns://`） |

### 在 Hub 查看 IPv4 租约

查询默认允许。省略 `[policy]` 中的 `dhcp_lease_file` 时，Agent 每次读取都按以下顺序查找，使用第一份可读的文件。空文件也有效，不会合并其他文件中的记录。

1. `/var/lib/misc/dnsmasq.leases`
2. `/var/lib/dnsmasq/dnsmasq.leases`
3. `/var/lib/dnsmasq.leases`
4. `/var/lib/dnsmasq/leases`
5. `/var/db/dnsmasq.leases`
6. `/run/dnsmasq/dnsmasq.leases`
7. `/run/dnsmasq.leases`

使用自定义路径或多个 dnsmasq 实例时，设置 `dhcp_lease_file` 并重启 Agent。指定路径后只读取该文件，即使文件不存在也不会改用其他来源。请确认 `pilotd-agent` 运行账户能遍历目录并读取文件。设置 `allow_dhcp_query = false` 可禁止页面查询，终端流量关联由独立的 `allow_dhcp_leases` 控制。

读取结果来自租约文件的快照。Agent 按本机时钟排除已到期的租约，保留无限租期的条目。单次最多显示 4096 条，文件和响应分别限制为 4 MiB 和 3 MiB。页面会提示损坏记录和未完整显示的结果。首版展示具有以太网 MAC 地址的 IPv4 分配。

### 档位自动推导（`profile_name()`）

默认策略对应 `router-ebpf`。该档位只影响采集策略和周期，Arch 系统服务的默认能力由[监测权限配置](../guide/deployment.md)提供。

- `router-ebpf`：`allow_ebpf_tc`、`allow_ebpf_cgroup` 或 `allow_domain_tracking` 任一为 `true`。
- `router`：未启用 eBPF，但 `allow_conntrack_details = true` 或 `probe_targets` 非空。
- `basic`：其余场景。

### Hub 下发配置策略校验矩阵（`validate_module_policy()`）

| 模块 ID | 拒绝条件 |
| :--- | :--- |
| `sys`、`net_if` | 请求 `details_allowed = true` 时拒绝 |
| `conntrack` | `details_allowed = true` 且 `allow_conntrack_details = false` 时拒绝 |
| `ebpf_net` | `enabled = true` 且 `allow_ebpf_tc` 与 `allow_ebpf_cgroup` 均为 `false` 时拒绝；不支持明细 |
| `lan_clients` | `enabled = true` 且 `allow_ebpf_tc = false` 时拒绝；不支持明细 |
| `domain_attr` | `enabled = true` 且 `allow_domain_tracking = false` 时拒绝；不支持明细 |
| `probe` | `enabled = true` 且 `probe_targets` 为空时拒绝；不支持明细 |
| `dae` | 默认自动发现，本机明确关闭时拒绝启用。拒绝 `details_allowed = true`。配置只控制历史采集。 |
| 其他未知模块 | 请求启用或请求明细一律拒绝 |

`sys` 的逐核 CPU 能力通过实时明细租约控制。启用 `sys` 时常规采集持续提供整机统计。生效的 `sys` 明细租约开启逐核采集，最短采集周期和最长租约仍受本地 `[limits]` 约束。Conntrack 的本地授权只管连接明细。

## `[dae]` 透明代理监测

| 字段 | 类型 | 默认值 | 约束 |
| --- | --- | --- | --- |
| `enabled` | bool | 省略，自动发现 | 默认识别回环原生 API，自动采集。明确设为 `false` 禁止发现和读取，`true` 直接使用指定端点 |
| `address` | string | `"127.0.0.1:9527"` | 仅接受回环 IP 与非零端口，IPv6 如 `"[::1]:9527"`。不接受域名、URL 或远端主机 |
| `token_file` | path | 无 | dae 原生 API 密钥的绝对路径。最多 4 KiB，须为普通文件，文件本身不能是软链接。省略时请求不携带认证头 |
| `allow_details` | bool | `false` | 自动或显式启用时，额外允许查询连接、DNS、路由规则与 eBPF 诊断 |

本机配置变更后重启 Agent。详见[启用步骤与数据边界](../guide/dae)。历史采集采用 `collector.modules.dae.interval_ms`，最短 10 秒，最长 1 小时。若本机采集间隔下限大于 1 小时，自动模式仅保留按需查询。实时页面使用独立快照，不使用 `realtime_interval_ms`。

## `[limits]`

| 字段 | 类型 | 默认值 | 约束 |
| :--- | :--- | :--- | :--- |
| `min_interval_ms` | u64 | `1000` | 必须 `> 0`，钳制静态配置与实时监控租约最小周期 |
| `max_boost_ttl_secs` | u64 | `60` | 必须 `> 0`，钳制单条实时监控租约最大有效期 |
| `max_flow_entries` | u32 | `2000` | 必须 `> 0`，单次连接快照最大展示条数 |

## `[probe]`

| 字段 | 类型 | 默认值 | 约束 |
| :--- | :--- | :--- | :--- |
| `max_concurrency` | usize | `4` | `1..=32` |
| `timeout_ms` | u64 | `1000` | `50..=10000` |
| `count_per_cycle` | u32 | `3` | `1..=20` |
| `max_targets` | usize | `16` | `1..=64` |

## `[ebpf]`

| 字段 | 类型 | 默认值 | 约束与说明 |
| :--- | :--- | :--- | :--- |
| `obj_path` | path \| none | 无 | 启用 eBPF 的 Agent 默认读取 `/usr/lib/pilotd/pilotd-ebpf.o` |
| `auto_detect` | bool | 省略整个节时开启，手工配置节时关闭 | Arch 模板显式开启。[自动选择规则](../guide/ebpf-and-routing.md) |
| `tc_lan_ifaces` | string[] | `[]` | LAN 侧 TC 挂载接口列表 |
| `tc_wan_ifaces` | string[] | `[]` | WAN 侧 TC 挂载接口列表 |
| `cgroup_paths` | string[] | `[]` | 需计量的 cgroup v2 路径列表 |
| `max_map_entries` | u32 | `4096` | 必须 `> 0`（来自 `pilotd_ebpf_common::MAX_FLOW_KEYS`） |
| `max_map_bytes` | u64 | `16777216`（16 MiB） | 必须 `>= 65536`，按 `possible_cpus` 核算 Map 上限 |
| `software_offload_active` | bool \| none | 无 | 显式标注是否存在软件卸载影响策略标记可见性 |

## `[collector]`

| 字段 | 类型 | 默认值 | 说明 |
| :--- | :--- | :--- | :--- |
| `enable_all_by_default` | bool | `true` | 对有效快照中未记录的模块请求启用，仍须通过本机策略和能力检查 |
| `default_interval_ms` | u32 | `30000` | 常规监控周期，决定历史采集频率 |
| `realtime_interval_ms` | u32 | `1000` | 实时监控周期，仅在存在订阅时使用 |
| `modules.<模块 ID>.interval_ms` | u32 | 继承常规监控周期 | 覆盖单个模块的常规监控周期 |
| `modules.<模块 ID>.realtime_interval_ms` | u32 | 继承实时监控周期 | 覆盖单个模块的实时监控周期 |
| `systemd_units` | string[] | `["*.service"]` | 周期采集状态与重启次数的系统服务，支持通配符。设为 `[]` 仅关闭周期采集 |
| `dbus_socket` | path \| none | `"/run/dbus/system_bus_socket"` | 可选 D-Bus 套接字路径 |
| `proc_root` | path \| none | `"/proc"` | 可选 procfs 根路径（测试隔离用） |
| `sys_root` | path \| none | `"/sys"` | 可选 sysfs 根路径（测试隔离用） |
| `use_netlink` | bool \| none | `true` | 是否使用原生 Netlink 采集 |

周期以毫秒表示，必须为正数。可用的模块 ID 见[采集模块](../guide/overview.md#采集模块与非阻断降级)。例如，保留全局默认值，将主动探测的常规监控周期改为 60 秒，实时监控周期改为 5 秒。

```toml
[collector]
default_interval_ms = 30000
realtime_interval_ms = 1000

[collector.modules.probe]
interval_ms = 60000
realtime_interval_ms = 5000
```

已从 Hub 下发并保存的模块配置优先于本机默认值。升级不会覆盖已有周期。实际周期至少为 `limits.min_interval_ms` 和模块最短周期中的较大值。域名归属最短 3 秒，Conntrack 基础统计最短 5 秒，获准的连接明细最短 1 秒。实时订阅不会降低已有采集频率。

历史采集时间不随订阅变化。实时监控额外发起的探测不计入历史统计。常规周期短于 30 秒时，近期历史将多次采集结果合并进 30 秒时间桶。SQLite 的事务提交间隔独立配置。

## `[transport]`

| 字段 | 类型 | 默认值 | 约束 |
| :--- | :--- | :--- | :--- |
| `flush_window_ms` | u64 | `300` | `>= 10` |
| `max_samples_per_batch` | usize | `16` | `>= 1`，仅用于常规监控。实时监控额外样本按字节上限合批 |
| `max_batch_bytes` | usize | `32768`（32 KiB） | `>= 1024` |
| `ring_buffer_bytes` | usize | `4194304`（4 MiB） | `>= 65536` |
| `max_buffered_batches` | usize | `4096` | `>= 1` |
| `max_in_flight_batches` | u32 | `32` | `>= 1` |
| `max_in_flight_bytes` | u64 | `1048576`（1 MiB） | `>= max_batch_bytes` |
| `backfill_max_batches_per_sec` | u32 | `20` | `>= 1` |
| `reconnect_backoff_min_ms` | u64 | `1000` | `>= 50` |
| `reconnect_backoff_max_ms` | u64 | `30000` | `>= reconnect_backoff_min_ms` |

## `[runtime]`

| 字段 | 类型 | 默认值 | 说明 |
| :--- | :--- | :--- | :--- |
| `status_file` | path \| none | 无 | 可选运行状态 JSON 文件路径 |
| `pid_file` | path \| none | 无 | 可选 PID 文件路径 |

## `[systemd]` 系统服务权限

默认监控全部系统级 `.service`，允许登录 Hub 的用户启停单个服务和查看 journal。使用固定密码的 Hub 仅应在可信管理网络开放。要隐藏指定服务，在 Agent 的 `/etc/pilotd/agent.toml` 中修改已有的配置段，例如

```toml
[systemd]
exclude = ["sshd.service", "worker@*.service", "backup-?.service"]
```

`exclude` 默认为 `[]`，优先级最高。匹配的服务停止周期采集，从 Hub 服务列表隐藏，直接请求启停或读取日志也会被拒绝。排除不会停止服务进程或清除已有历史数据。移除规则即可恢复。注意其他服务启停仍可能通过 systemd 依赖关系间接影响这些服务。

| 配置项 | 默认值 | 作用 |
| --- | --- | --- |
| `collector.systemd_units` | `["*.service"]` | 控制 sys 周期采集。自动发现已安装和已加载的服务，别名和空模板不单独采集 |
| `systemd.exclude` | `[]` | 同时排除采集、列表、启停和日志 |
| `systemd.control_allowlist` | `["*.service"]` | 允许启停的服务，设为 `[]` 禁止全部启停 |
| `systemd.log_allowlist` | `["*.service"]` | 允许查看和跟随日志的服务，设为 `[]` 禁止全部日志访问 |
| `systemd.system_logs_enabled` | `true` | 允许查看和跟随精选系统日志，设为 `false` 保留单服务日志入口 |

升级后默认开放精选系统日志。可归属到系统服务的记录和系统管理器代服务发出的记录均受 `exclude` 和 `log_allowlist` 限制。非空白名单不限制内核等非服务来源。需要关闭整个系统日志入口时，将 `system_logs_enabled = false` 写在已有的 `[systemd]` 段内。

规则按完整服务名区分大小写。`*` 匹配零个或多个字符，`?` 匹配一个字符，例如 `worker@*.service` 匹配所有该模板的实例。也可用 `nginx*` 匹配名称前缀。通配符只用于本机配置。Hub 不能下发权限，操作时必须指定具体的主单元名。空模板和别名没有启停或日志入口。

**升级注意**。旧配置中明确列出的名称和空数组继续生效。省略的白名单会开放对应操作。检查 `.pacnew` 和现有配置，按需排除 Agent 自身、网络及敏感服务。修改后执行

```bash
sudo pilotd-agent --check-config --config /etc/pilotd/agent.toml
sudo systemctl restart pilotd-agent.service
```

Arch 包将 Agent 加入 `systemd-journal` 附加组，并配套安装系统总线和 Polkit 规则。手工部署时，先创建专用账号，将 `deploy/dbus-1/pilotd-agent.conf` 安装到 `/usr/share/dbus-1/system.d/`，重新加载系统总线策略，限定账号只能调用所需的 systemd 方法。再安装 Polkit，将 `deploy/polkit/60-pilotd-agent.rules` 安装到 `/usr/share/polkit-1/rules.d/`。两份规则必须配套使用。修改单元后执行 `sudo systemctl daemon-reload`。本机系统策略仍可拒绝操作。例如，可编辑随包提供的 `50-pilotd-agent.rules.example`，将其放入 `/etc/polkit-1/rules.d/50-pilotd-agent.rules`，以更早执行的规则限制服务账号可启停的服务。

## 进程查看

整机列表、全表 I/O、自身诊断和两类精查默认允许。要关闭其中几项，修改 Agent 本机 `[process]` 段，检查配置并重启。示例关闭全表 I/O 和两类精查。

```toml
[process]
allow_list = true
allow_io_table = false
allow_agent_diagnostics = true
allow_memory_inspect = false
allow_fd_summary = false
min_interval_ms = 1000
max_rows = 2000
```

`min_interval_ms` 为本机最短刷新间隔，范围 1000 到 10000 毫秒。扫描 CPU 时间较长时，Agent 会自动调低刷新频率。弱机可改为 5000。每次最多返回 `max_rows` 行，允许 1 到 2000，实际行数还受 512 KiB 帧限制。允许 `allow_io_table` 时，用户选择读写列才按需读取可访问的进程 I/O 计数。权限不足时列值为空。跨用户读取由 Arch 服务的默认能力提供。

`allow_agent_diagnostics` 默认开启，允许实时查看 Agent 自身，不依赖 `allow_list`。若 `systemd.exclude` 排除 Agent 则拒绝查询。详见[自身诊断](../guide/agent-diagnostics.md)。

启用 `allow_list` 后可以查看可读取的单进程资源和线程。内存精查和文件描述符分类分别需要 `allow_memory_inspect` 和 `allow_fd_summary`，两项默认允许。精查仅响应显式点击，每节点对同类读取执行 30 秒冷却。诊断数据在普通与实时刷新档均不保存。文件描述符只返回计数和类别。参见[深入查看进程](../guide/process-details.md)。

### 进程操作授权

| 配置项 | 默认值 | 作用 |
| --- | --- | --- |
| `allow_actions` | `false` | 为当前 Agent 开放指定进程实例的信号操作，同时要求 `allow_list = true` |
| `allowed_target_uids` | `[]` | 非 root 的数字 UID 白名单，目标仍须与 Agent 同 UID |
| `allowed_signals` | `[]` | 可选 `TERM`、`KILL`、`STOP`、`CONT` |

Agent 复核 Linux 权限与服务归属。无 `pidfd` 的节点继续提供只读进程查看。配置示例、操作条件及影响见[进程操作](../guide/process-actions.md)。
