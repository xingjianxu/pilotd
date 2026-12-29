# `pilotd-hub` 配置与 CLI 参考

本页参数严格对照 `crates/pilotd-hub/src/main.rs` 与 `crates/pilotd-hub/src/config.rs`。所有配置节均启用 `#[serde(deny_unknown_fields)]`，存在未知字段时启动与 `--check-config` 均会拒绝。

## 命令行参数

```text
pilotd-hub [--version | --version-json] [--config <path>]
           [--check-config [--syntax-only] | --storage-info | --prepare-storage | --restore-storage-backup]
```

| 参数 | 说明 |
| :--- | :--- |
| `--version` | 输出人类可读版本、Git SHA、脏状态与构建时间 |
| `--version-json` | 以 JSON 格式输出构建版本信息 |
| `--config <path>` | 指定 TOML 配置文件路径（默认 `/etc/pilotd/hub.toml`） |
| `--check-config` | 校验配置文件后退出 |
| `--syntax-only` | 兼容参数，与 `--check-config` 一起使用时结果相同 |
| `--storage-info` | 只读输出当前数据库是否已采用序列字典，以及迁移备份的位置和状态 |
| `--prepare-storage` | 在离线部署期间初始化或迁移数据库，完成后退出 |
| `--restore-storage-backup` | 将已停止的数据库恢复为升级前的快照，供匹配的旧 Hub 版本使用 |
| `-h`, `--help` | 打印用法说明 |

## `[server]`

仅提供明文 HTTP。旧配置中的 `tls_cert`、`tls_key` 会触发未知字段错误，请先[迁移至代理](../guide/certificates.md#upgrade)。

| 字段 | 类型 | 默认值 | 校验约束与说明 |
| :--- | :--- | :--- | :--- |
| `listen` | string | `"0.0.0.0:8080"` | 须为合法 `SocketAddr`；默认覆盖所有 IPv4 接口，详见 [安全模型](/SECURITY) |
| `uds_path` | string \| none | 无 | 可选本机 Unix Domain Socket 路径（示例 `/run/pilotd/hub.sock`） |
| `uds_mode` | string | `"0660"` | 八进制权限字符串，范围 `0000..=0777` |
| `http2_keepalive_secs` | u64 | `20` | 必须 `> 0`，HTTP/2 保活探测间隔（秒） |
| `http2_keepalive_timeout_secs` | u64 | `45` | 必须 `> 0`，HTTP/2 保活超时（秒） |

## `[storage]`

| 字段 | 类型 | 默认值 | 校验约束与说明 |
| :--- | :--- | :--- | :--- |
| `data_dir` | path | `"/var/lib/pilotd/hub"` | 不可为空 |
| `db_path` | path \| none | 无 | 未设置时默认为 `<data_dir>/pilotd.db` |
| `sqlite_synchronous` | string | `"NORMAL"` | 仅允许 `"NORMAL"` 或 `"FULL"` |
| `commit_interval_ms` | u64 | `5000` | SQLite 定期批写提交间隔（毫秒），上限 `10000`，低于 `10` 时按 `10` 生效 |

数据库首次升级为整数序列字典时，停止同一数据库的所有写入服务。Hub 检查可用空间，保存一致性备份 `<db_path>.pre-metric-series`，在同一文件系统的临时库中迁移、逐字段比对并检查完整性，再原子替换并用 WAL 打开。若迁移失败，中止新 Hub 启动并核对旧库可用性。需要切回旧版本时，在新版本尚未收到写入的离线窗口恢复备份，再启动匹配的旧程序。新库已有写入时，保留已迁移的数据库及可读取该结构的程序处理故障。

### 批写与保留周期

批写按配置的间隔提交，达到全局字节阈值、每节点协商窗口的 75% 或首批补传等待 1 秒时提前提交。累计 ACK 在写事务成功后发送，WAL 和同步模式保持配置值。

省略下列保留期字段时采用默认值，已有配置文件可继续使用。

| 字段 | 类型 | 默认值 | 说明 |
| :--- | :--- | :--- | :--- |
| `retention_10s_hours` | u64 | `24` | 30 秒层保留小时数，沿用旧配置键和表名以兼容已有数据库 |
| `retention_5m_days` | u64 | `30` | 5 分钟层保留天数 |
| `retention_1h_days` | u64 | `365` | 1 小时层保留天数 |

三层保留期须为正，换算成毫秒后可表示为有符号 64 位整数并严格递增。Hub 启动时校验，修改后重启生效。管理页面只读展示生效值。历史查询按生效值选层并隐藏已超过保留期的数据。迟到修正窗口取 24 小时与 30 秒层保留期的较小值，已清理的下层数据决定可重算的最早时间。延长保留期会增加后续保留的历史范围。缩短保留期后后台分批清理，并为跨保留边界或待重算的上层桶保留完整下层数据。终端和域名小时归档保持 30 天。

## `[auth]`

| 字段 | 类型 | 默认值 | 校验约束与说明 |
| :--- | :--- | :--- | :--- |
| `session_ttl_secs` | u64 | `28800` | 必须 `> 0`，Web 会话有效期（默认 8 小时） |
| `login_rate_limit_per_min` | u32 | `10` | 必须 `> 0`。按 Hub 看到的连接来源 IP 统计 60 秒内的失败次数，达到上限时拒绝后续登录，成功登录清零。经反向代理接入的用户可能共用同一来源 IP |
| `public_https` | bool | `false` | 浏览器通过 HTTPS 代理访问时设为 `true`，启用 Secure Cookie 并按 HTTPS 校验同源。Hub 仍监听 HTTP |
| `trusted_origins` | string[] | `[]` | 监控和终端 WebSocket 握手除与入口协议和 Host 匹配的来源外额外允许的 `Origin` 列表 |
| `shell_nodes` | string[] | 省略时允许所有本机已启用的节点 | 限制 Web 登录用户能打开 [Shell](../guide/shell.md) 的节点 ID，`[]` 禁用全部，仅限可信网络 |
| `terminals` | 按节点 ID 索引的表 | 空 | [远程终端](../guide/remote-terminal.md) 的 `user` 和 `host_key_sha256`。账号限 1–32 位小写字母、数字、下划线、连字符，以小写字母或下划线开头，拒绝 root 和 pilotd 服务账号 |

## `[ws]`

| 字段 | 类型 | 默认值 | 校验约束与说明 |
| :--- | :--- | :--- | :--- |
| `max_client_pending_bytes` | usize | `1048576`（1 MiB） | 必须 `>= 65536` |
| `slow_client_write_timeout_ms` | u64 | `5000` | 必须 `>= 50` |
| `global_memory_budget_bytes` | usize | `33554432`（32 MiB） | 必须 `>= 1048576` |
| `lease_ttl_ms` | u32 | `15000` | 必须在 `500..=max_lease_ttl_ms` |
| `lease_renew_interval_ms` | u64 | `10000` | 必须 `>= 100` 且 `< lease_ttl_ms` |
| `max_lease_ttl_ms` | u32 | `60000` | 单条 `BoostLease` 最大允许有效期（毫秒） |

## `[runtime]`

| 字段 | 类型 | 默认值 | 校验约束与说明 |
| :--- | :--- | :--- | :--- |
| `status_file` | path \| none | 无 | 可选运行状态 JSON 文件路径（示例 `/run/pilotd/hub-status.json`） |
| `pid_file` | path \| none | 无 | 可选 PID 文件路径（示例 `/run/pilotd/hub.pid`） |

## 完整示例（`/etc/pilotd/hub.toml`）

```toml
[server]
listen = "0.0.0.0:8080"
uds_path = "/run/pilotd/hub.sock"
uds_mode = "0660"
http2_keepalive_secs = 20
http2_keepalive_timeout_secs = 45

[storage]
data_dir = "/var/lib/pilotd/hub"
db_path = "/var/lib/pilotd/hub/pilotd.db"
sqlite_synchronous = "NORMAL"

[auth]
session_ttl_secs = 28800
login_rate_limit_per_min = 10
public_https = false
trusted_origins = []

[runtime]
status_file = "/run/pilotd/hub-status.json"
pid_file = "/run/pilotd/hub.pid"
```
