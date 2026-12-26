# 生产部署与 Arch 打包

`pilotd` 面向 Arch Linux 提供 `makepkg` 拆分包（`pkgbase=pilotd`），以及声明式的 `sysusers.d`、`tmpfiles.d` 与 `systemd` 单元文件。

## Arch Linux `pacman` 拆分包

| 子包 | 安装内容 | 适用节点 |
| :--- | :--- | :--- |
| `pilotd-hub` | `/usr/bin/pilotd-hub`（内嵌 Web 前端）、`/etc/pilotd/hub.toml`、systemd 单元、`sysusers.d`、`tmpfiles.d`、`SECURITY.md` | 中心节点 / 主软路由 |
| `pilotd-agent` | `/usr/bin/pilotd-agent`、`/etc/pilotd/agent.toml`、systemd 单元、`sysusers.d`、`tmpfiles.d`、可选权限 drop-in 示例 | 所有被监控主机与软路由 |

两个子包各自拥有独立的 `sysusers.d` 与 `tmpfiles.d` 配置，可单独安装或同机共存，互不冲突。`/etc/pilotd/hub.toml` 与 `/etc/pilotd/agent.toml` 均列入 `backup`，升级时保留本地修改；卸载不会删除 `/var/lib/pilotd/` 中的持久化数据与凭据。

### 本地构建安装包

以非 root 用户执行：

```bash
./scripts/build-pacman.sh
```

脚本行为：
- 宿主机具备 `makepkg` 时直接原生构建（构建依赖：`base-devel rust nodejs pnpm protobuf`）。
- 宿主机缺少 `makepkg`（例如 NixOS 开发机）时自动回退至容器构建（优先 `podman`，其次 `docker`），缓存隔离在 `/data/pilotd/dev/cache/pacman` 与命名卷 `pilotd-arch-cargo`、`pilotd-arch-pnpm`。
- 产物原子发布至 `/data/pilotd/dev/packages/archlinux/`，包含两个 `.pkg.tar.zst` 包、`SHA256SUMS` 与 `manifest.json`（含 `git_sha`），默认仅保留当前版本。

常用参数：

| 参数 | 说明 |
| :--- | :--- |
| `--out-dir <dir>` | 覆盖输出目录（默认 `$PILOTD_PKG_OUT_DIR` 或 `/data/pilotd/dev/packages/archlinux`） |
| `--stage-dir <dir>` | 指定源码归档与暂存 `PKGBUILD` 目录 |
| `--ref <git-ref>` | 指定要打包的 Git 提交（默认 `HEAD`） |
| `--source-only` | 仅生成源码归档、真实 `sha256sums` 的 `PKGBUILD` 与 `build.env` |
| `--container` / `--engine <podman\|docker>` / `--image <ref>` | 显式选择容器引擎与镜像 |
| `--pkgver <ver>` / `--pkgrel <rel>` | 覆盖版本号或修订号，默认从目标提交的 `Cargo.toml` 和 `PKGBUILD` 读取 |
| `--keep-old` | 保留输出目录中已有的旧版本包 |
| `--no-check` / `--syncdeps` | 透传 `--nocheck` 或原生模式的 `--syncdeps` |

校验构建产物完整性：

```bash
cd /data/pilotd/dev/packages/archlinux
sha256sum -c SHA256SUMS
cat manifest.json
```

## 系统账户与目录权限隔离

由 `deploy/sysusers.d/pilotd.conf` 与 `deploy/tmpfiles.d/pilotd.conf` 声明式创建：

| 路径 / 对象 | 属主与权限 | 用途 |
| :--- | :--- | :--- |
| `pilotd-hub` / `pilotd-agent` | 系统用户与同名组 | 服务独立运行身份 |
| `pilotd-ipc` | 专用组 | 同机 UDS 访问隔离，两服务均加入该组 |
| `/var/lib/pilotd/hub` | `0750 pilotd-hub:pilotd-hub` | Hub SQLite 数据库与运行状态 |
| `/var/lib/pilotd/agent` | `0750 pilotd-agent:pilotd-agent` | Agent `effective-config.json` 离线快照 |
| `/run/pilotd` | `2750 pilotd-hub:pilotd-ipc` | 运行时目录（setgid 继承组） |
| `/run/pilotd/hub.sock` | `0660` | 本机 gRPC Unix Domain Socket（仍校验节点 Token） |

## systemd 权限与可选 Drop-in

默认 `pilotd-hub.service` 与 `pilotd-agent.service` 均清空 `AmbientCapabilities` 与 `CapabilityBoundingSet`，并启用 `NoNewPrivileges=yes`。Arch 包通过 Polkit 允许 Agent 启停系统服务，通过 `systemd-journal` 附加组读取日志。启动前请限制 Hub 网络访问，并按 [Agent 配置](../reference/agent-config.md) 排除敏感服务。

当软路由节点需要开启增强观测时，将随包安装的 drop-in 示例复制到 `/etc/systemd/system/pilotd-agent.service.d/`：

```bash
sudo install -d /etc/systemd/system/pilotd-agent.service.d

# router 档位：WireGuard/ctnetlink 读取与可选原始 ICMP 探测
sudo cp /usr/share/doc/pilotd-agent/systemd/router.conf.example \
  /etc/systemd/system/pilotd-agent.service.d/router.conf

# router-ebpf 档位：额外授予 CAP_BPF CAP_PERFMON
sudo cp /usr/share/doc/pilotd-agent/systemd/router-ebpf.conf.example \
  /etc/systemd/system/pilotd-agent.service.d/router-ebpf.conf

sudo systemctl daemon-reload
sudo systemctl restart pilotd-agent.service
```

注意：`router-ebpf.conf.example` 内容为：

```ini
[Service]
AmbientCapabilities=CAP_NET_ADMIN CAP_NET_RAW CAP_BPF CAP_PERFMON
CapabilityBoundingSet=CAP_NET_ADMIN CAP_NET_RAW CAP_BPF CAP_PERFMON
```

授予 Capabilities 后，仍须在 `/etc/pilotd/agent.toml` 的 `[policy]` 中显式启用对应开关，否则模块仍保持 `unauthorized`。

## 远端 Agent TLS 1.3 接入

远端主机或跨公网 VPS 上的 `pilotd-agent` 使用 TLS 1.3 连接 Hub：

```toml
[node]
node_id = "vps-edge-01"
state_dir = "/var/lib/pilotd/agent"

[hub]
transport = "tls"
url = "https://hub.example.internal:8443"
ca_cert = "/etc/pilotd/certs/ca.pem"
server_name = "hub.example.internal"
token_file = "/etc/pilotd/agent.token"
http2_keepalive_secs = 20
http2_keepalive_timeout_secs = 45
```

- `url` 必须以 `https://` 开头，拒绝明文 `http://`。
- 如需自定义信任根，设置 `ca_cert` 并在 `server_name` 中匹配证书 SAN/CN。
- 无需在远端 Agent 上放行任何入站端口，仅需允许出站访问 Hub 端口。

## 反向代理与管理面隔离

若需面向公网接收远端 Agent 上报，同时限制 Web 管理面访问范围，请参考 [安全模型与暴露边界](/SECURITY)：

1. 反向代理必须支持 **HTTP/2 gRPC 双向流** 与 **WebSocket Upgrade**，并配置合理长连接超时（大于 HTTP/2 keepalive 探测周期 `20 s` / 超时 `45 s`）。
2. 按路径拆分访问控制：
   - `/pilotd.v1.PilotdService/`：允许远端 Agent 来源访问（仍由每条 RPC 的节点 Token 鉴权）。
   - `/`、`/api/v1/`：仅放行可信管理网段或 VPN 来源。
3. 使用主机防火墙阻止绕过代理直连 Hub 监听端口。
4. 若通过反向代理改变了浏览器可见 `Origin`，请在 `hub.toml` 的 `[auth].trusted_origins` 中显式列出受信来源，否则 `/api/v1/ws` 握手会因 Origin 不匹配返回 `403`。

## 版本与许可证说明

- 当前仓库尚未包含 `LICENSE` 文件，`PKGBUILD` 使用 `license=('LicenseRef-unknown')`。正式对外分发前需先确定并补充仓库许可证。
- 开发与部署均遵循**单当前版本保留**策略，更新成功后仅保留当前版本二进制与安装包，历史发布目录不堆积（不影响 Git 历史、配置、凭据与数据库）。
