# 生产部署与 Arch 打包

`pilotd` 面向 Arch Linux 提供 `makepkg` 拆分包（`pkgbase=pilotd`），以及声明式的 `sysusers.d`、`tmpfiles.d` 与 `systemd` 单元文件。

首次使用请从[安装与更新](./installation.md)开始。已安装软件包的用户可以直接[启动 Hub 并接入 Agent](./quick-start.md)。

## Arch Linux `pacman` 拆分包

| 子包 | 安装内容 | 适用节点 |
| :--- | :--- | :--- |
| `pilotd-hub` | `/usr/bin/pilotd-hub`（内嵌 Web 前端）、`/etc/pilotd/hub.toml`、systemd 单元、`sysusers.d`、`tmpfiles.d`、`SECURITY.md` | 中心节点 / 主软路由 |
| `pilotd-agent` | Agent、可选 Shell 和软件包服务的二进制与 systemd 单元、`/etc/pilotd/agent.toml`、`sysusers.d`、`tmpfiles.d`、eBPF 字节码和监测权限 drop-in | 所有被监控主机与软路由 |

两个子包各自拥有独立的 `sysusers.d` 与 `tmpfiles.d` 配置，可单独安装或同机共存，互不冲突。`/etc/pilotd/hub.toml` 与 `/etc/pilotd/agent.toml` 均列入 `backup`，升级时保留本地修改；卸载不会删除 `/var/lib/pilotd/` 中的持久化数据与凭据。

### 本地构建安装包

构建宿主机需要 nightly Rust、rust-src 和 bpf-linker。脚本从目标提交的源码编译 eBPF 字节码并校验，与 Agent 一起打包。以非 root 用户执行：

```bash
./scripts/build-pacman.sh
```

脚本行为：
- 宿主机具备 `makepkg` 时直接原生构建，需要 `base-devel`、`rust`、`nodejs`、`pnpm`、`protobuf` 以及当前 Arch 环境中与 pacman 匹配的 libalpm。
- 宿主机缺少 `makepkg`（例如 NixOS 开发机）时自动回退至容器构建（优先 `podman`，其次 `docker`），缓存隔离在 `/data/pilotd/dev/cache/pacman` 与命名卷 `pilotd-arch-cargo`、`pilotd-arch-pnpm`。
- 产物写入 `/data/pilotd/dev/packages/archlinux/`，包含两个 `.pkg.tar.zst` 包、`SHA256SUMS` 与 `manifest.json`（含 `git_sha`），默认仅保留当前版本。
- 使用标准输出目录且已配置 `runtime/etc/agent-vms.ssh-config` 时，完整打包会更新软路由和 LAN 开发来宾，即使未指定 `--publish`。独立试构建请使用 `--out-dir` 指向隔离目录。

常用参数：

| 参数 | 说明 |
| :--- | :--- |
| `--out-dir <dir>` | 覆盖输出目录（默认 `$PILOTD_PKG_OUT_DIR` 或 `/data/pilotd/dev/packages/archlinux`） |
| `--stage-dir <dir>` | 将暂存文件写到指定目录，只替换同名文件。默认使用独立临时目录，`--source-only` 会保留它并输出路径 |
| `--ref <git-ref>` | 指定要打包的 Git 提交（默认 `HEAD`） |
| `--source-only` | 仅生成源码归档、eBPF 对象、真实 `sha256sums` 的 `PKGBUILD` 与 `build.env` |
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

### 发布到 GitHub Release

每次交付任务（含文档）都要在 PR 中递增 `packaging/archlinux/PKGBUILD` 的 `pkgrel`。升级 `pkgver` 时可从 1 开始。PR 检查会将版本与基线对比。合并后，维护者在已配置两台开发 VM 的宿主机上，使用有仓库写权限的 `gh` 账号，从默认分支最新提交执行以下命令。

```bash
./scripts/build-pacman.sh --publish
```

脚本先检查提交和版本，再构建并核验两台 VM 的 Agent。通过后，将同一批 Hub、Agent 安装包、`SHA256SUMS` 和 `manifest.json` 上传到 `xingjianxu/pilotd`，标记为 Latest。脚本会核对 `v<pkgver>-<pkgrel>` 标签的提交并从安装脚本使用的公开下载地址逐一比对四个文件。普通构建不会上传。

若 VM 更新失败，修复连接后用 `./scripts/deploy-dev-agents.sh` 重试。若发布或下载核验失败，保留已验证的本地文件，先检查 GitHub 上是否留有草稿，再执行以下命令。Latest 已是该版本时，脚本只复验，不会覆盖已发布的文件或标签。

```bash
./scripts/release-pacman.sh --latest
```

可用 `./scripts/release-pacman.sh --dry-run` 离线预览。单独发布工具也支持 `--package-dir <dir>` 和 `--tag <新标签>`。任务交付时应使用标准目录和版本标签。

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

Hub 默认清空 Capabilities。Arch Agent 以专用账号运行，通过 `/usr/lib/systemd/system/pilotd-agent.service.d/10-monitoring.conf` 默认获得网络、BPF 和跨用户进程监测权限。两者都启用 `NoNewPrivileges=yes`。Agent 保留 systemd-journal 组和原有 Polkit 服务管理授权。启动前限制 Hub 网络访问并检查[权限风险](../SECURITY.md)。

Arch 包安装或升级时尝试加载 `nf_conntrack_netlink`，开机时由 modules-load 加载。配置节点身份、Hub 连接和 Token 后启动服务。检查 `systemctl show pilotd-agent -p AmbientCapabilities` 和 `/var/lib/pilotd/agent/status.json` 中的模块状态。升级保留已修改的配置，检查 `.pacnew`、旧的本机 drop-in 和探测目标。没有流量时不会生成域名条目。

如需退回基础权限，用 `systemctl edit pilotd-agent` 在排序较后的本机 drop-in 中清空两行，再重启服务。若要保留部分权限，先清空再写入所需能力。同步关闭不需要的[采集策略](../reference/agent-config.md)。

```ini
[Service]
AmbientCapabilities=
CapabilityBoundingSet=
```

## 远端 Agent 接入

可信管理网支持[明文 HTTP/2 直连](./quick-start.md#tls)。跨公网请配置 [HTTPS 反向代理](./certificates.md)，让 Agent 使用 `transport = "tls"` 和代理的 `https://` 地址。Agent 仅需出站连接。

## 反向代理与管理面隔离

若需面向公网接收远端 Agent 上报，同时限制 Web 管理面访问范围，请参考 [安全模型与暴露边界](/SECURITY)：

1. 反向代理必须支持 **HTTP/2 gRPC 双向流** 与 **WebSocket Upgrade**，并配置合理长连接超时（大于 HTTP/2 keepalive 探测周期 `20 s` / 超时 `45 s`）。
2. 按路径拆分访问控制：
   - `/pilotd.v1.PilotdService/`：允许远端 Agent 来源访问（仍由每条 RPC 的节点 Token 鉴权）。
   - `/`、`/api/v1/`：仅放行可信管理网段或 VPN 来源。
3. 使用主机防火墙阻止绕过代理直连 Hub 监听端口。
4. HTTPS 入口设置 `auth.public_https = true` 并透传原始 Host 和 Origin。若外部 Origin 与后端收到的 Host 不匹配，请在 `hub.toml` 的 `[auth].trusted_origins` 中显式列出受信来源，否则 `/api/v1/ws` 握手会因 Origin 不匹配返回 `403`。

## 版本与许可证说明

- 当前仓库尚未包含 `LICENSE` 文件，`PKGBUILD` 使用 `license=('LicenseRef-unknown')`。正式对外分发前需先确定并补充仓库许可证。
- 开发与部署均遵循**单当前版本保留**策略，更新成功后仅保留当前版本二进制与安装包，历史发布目录不堆积（不影响 Git 历史、配置、凭据与数据库）。
