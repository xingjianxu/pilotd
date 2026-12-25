# `pilotd-hub` 配置与 CLI 参考

本页参数严格对照 `crates/pilotd-hub/src/main.rs` 与 `crates/pilotd-hub/src/config.rs`。所有配置节均启用 `#[serde(deny_unknown_fields)]`，存在未知字段时启动与 `--check-config` 均会拒绝。

## 命令行参数

```text
pilotd-hub [--version | --version-json] [--config <path>] [--check-config [--syntax-only]]
```

| 参数 | 说明 |
| :--- | :--- |
| `--version` | 输出人类可读版本、Git SHA、脏状态与构建时间 |
| `--version-json` | 以 JSON 格式输出构建版本信息 |
| `--config <path>` | 指定 TOML 配置文件路径（默认 `/etc/pilotd/hub.toml`） |
| `--check-config` | 校验配置文件与 TLS 证书/私钥可加载性后退出 |
| `--syntax-only` | 仅配合 `--check-config` 使用，跳过证书文件存在性检查 |
| `-h`, `--help` | 打印用法说明 |

## `[server]`

| 字段 | 类型 | 默认值 | 校验约束与说明 |
| :--- | :--- | :--- | :--- |
| `listen` | string | `"0.0.0.0:8443"` | 须为合法 `SocketAddr`；默认覆盖所有 IPv4 接口，详见 [安全模型](/SECURITY) |
| `uds_path` | string \| none | 无 | 可选本机 Unix Domain Socket 路径（示例 `/run/pilotd/hub.sock`） |
| `uds_mode` | string | `"0660"` | 八进制权限字符串，范围 `0000..=0777` |
| `tls_cert` | path | 空（必填） | **不可为空**；禁止降级明文 HTTP |
| `tls_key` | path | 空（必填） | **不可为空**；非 `--syntax-only` 时文件必须存在且可读 |
| `http2_keepalive_secs` | u64 | `20` | 必须 `> 0`，HTTP/2 保活探测间隔（秒） |
| `http2_keepalive_timeout_secs` | u64 | `45` | 必须 `> 0`，HTTP/2 保活超时（秒） |

## `[storage]`

| 字段 | 类型 | 默认值 | 校验约束与说明 |
| :--- | :--- | :--- | :--- |
| `data_dir` | path | `"/var/lib/pilotd/hub"` | 不可为空 |
| `db_path` | path \| none | 无 | 未设置时默认为 `<data_dir>/pilotd.db` |
| `sqlite_synchronous` | string | `"NORMAL"` | 仅允许 `"NORMAL"` 或 `"FULL"` |
| `commit_interval_ms` | u64 | `1000` | SQLite 定期批写提交间隔（毫秒） |

## `[auth]`

| 字段 | 类型 | 默认值 | 校验约束与说明 |
| :--- | :--- | :--- | :--- |
| `session_ttl_secs` | u64 | `28800` | 必须 `> 0`，Web 会话有效期（默认 8 小时） |
| `login_rate_limit_per_min` | u32 | `10` | 必须 `> 0`，单 IP 每分钟登录请求上限 |
| `trusted_origins` | string[] | `[]` | `/api/v1/ws` 握手除 `https://<Host>` 外额外允许的 `Origin` 列表 |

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
listen = "0.0.0.0:8443"
uds_path = "/run/pilotd/hub.sock"
uds_mode = "0660"
tls_cert = "/etc/pilotd/certs/server.pem"
tls_key = "/etc/pilotd/certs/server.key"
http2_keepalive_secs = 20
http2_keepalive_timeout_secs = 45

[storage]
data_dir = "/var/lib/pilotd/hub"
db_path = "/var/lib/pilotd/hub/pilotd.db"
sqlite_synchronous = "NORMAL"

[auth]
session_ttl_secs = 28800
login_rate_limit_per_min = 10
trusted_origins = []

[runtime]
status_file = "/run/pilotd/hub-status.json"
pid_file = "/run/pilotd/hub.pid"
```
