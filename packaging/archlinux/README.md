# Arch Linux pacman 安装包

`pilotd` 提供基于 `makepkg` 的拆分包（`pkgbase=pilotd`），生成两个独立子包，便于按节点角色部署：

| 子包 | 内容 | 适用节点 |
| --- | --- | --- |
| `pilotd-hub` | `/usr/bin/pilotd-hub`（内嵌 Web 前端）、`/etc/pilotd/hub.toml`、systemd 单元、`sysusers.d`/`tmpfiles.d`、安全说明 | 中心节点 / 主软路由 |
| `pilotd-agent` | `/usr/bin/pilotd-agent`、`/etc/pilotd/agent.toml`、systemd 单元、`sysusers.d`/`tmpfiles.d`、eBPF 对象和监测权限 drop-in | 所有被监控节点（含弱机与远端 VPS） |

两个子包分别声明各自的 `sysusers.d` 与 `tmpfiles.d` 文件，可单独安装任意一个或同时安装，互不冲突。

## 软件包管理

Agent 包提供 `pilotd-packages`、配套 systemd 服务、套接字和 Agent 的 `20-packages.conf`。构建时需要与 pacman 匹配的 libalpm。安装或升级后重启 Agent，套接字按需激活服务。系统默认允许所有 Hub 登录者管理 pacman 和 AUR 包。启动前务必限制 Hub 访问，并检查 [本机软件包策略](../../docs/guide/packages.md) 和 `.pacnew`。需要禁用管理时设置 `[packages]` 下的 `allow_manage = false`。

## 构建依赖

在 Arch Linux 主机或容器上安装：

```bash
sudo pacman -S --needed base-devel rust nodejs pnpm protobuf
```

宿主机还需要 nightly Rust、rust-src 和 bpf-linker。脚本将目标提交的 eBPF 对象和校验和一起暂存，容器内无需 nightly。

## 构建方式

### 1. 直接构建（Arch Linux 宿主机或自动容器回退）

以非 root 用户执行：

```bash
./scripts/build-pacman.sh
```

脚本默认按以下方式执行：

- 宿主机存在 `makepkg` 时直接本地构建（非 root）。
- 宿主机缺少 `makepkg`（如 NixOS 开发机）时自动回退到容器构建（优先 `podman`，其次 `docker`），使用本地或拉取的 `archlinux` 镜像，并将缓存隔离在 `/data/pilotd/dev/cache/pacman` 及命名卷 `pilotd-arch-cargo`、`pilotd-arch-pnpm`（避免宿主机遗留 subuid 文件）。
- 构建产物默认原子发布到持久化目录 `/data/pilotd/dev/packages/archlinux/`，包含 `pilotd-hub-<ver>-<rel>-<arch>.pkg.tar.zst`、`pilotd-agent-<ver>-<rel>-<arch>.pkg.tar.zst`、`SHA256SUMS` 与 `manifest.json`，并默认仅保留当前版本（自动清理被替换的旧包）。

在共享开发环境中，标准输出目录的完整打包会读取 `runtime/etc/agent-vms.ssh-config`，通过其中的 `pilotd-router` 和 `pilotd-lan` SSH 别名更新两台已配置的来宾。来宾应预先安装 Agent、启用 systemd 服务并信任宿主机的 SSH 密钥。打包会核对包的校验和、连接状态及运行的 Git 提交。仅生成源包或使用隔离输出目录时，构建独立进行。

若来宾暂时不可用，保留打包结果，修复后运行 `./scripts/deploy-dev-agents.sh` 重试。脚本检查两台来宾的当前提交，已更新的来宾只需重新核验，较旧或无祖先关系的包会被拒绝。

每次任务交付（含文档）须递增包版本。合并后执行 `./scripts/build-pacman.sh --publish`，两台 VM 验收通过后自动上传本次构建并核验 GitHub Latest。普通构建不上传。详见[发布与恢复步骤](../../docs/guide/deployment.md#发布到-github-release)。

常用参数：

- `--out-dir <dir>`：指定输出目录（默认 `$PILOTD_PKG_OUT_DIR` 或 `/data/pilotd/dev/packages/archlinux`）
- `--stage-dir <dir>` 指定保留暂存文件的目录。可重复使用，只替换本次生成的同名文件。默认在任务构建目录的 `pacman/` 下创建独立临时目录，`--source-only` 会保留该目录并输出路径。
- `--pkgver <ver>` / `--pkgrel <rel>`：覆盖版本号或修订号，默认分别读取 `Cargo.toml` 的工作区版本和 `PKGBUILD` 的 `pkgrel`
- `--ref <git-ref>`：指定打包所用的源码、配方和默认版本号对应的 Git 提交（默认 `HEAD`）
- `--source-only`：仅在隔离暂存目录生成源码归档、eBPF 对象、真实 `sha256sums` 的 `PKGBUILD`、`build.env` 及配套文件
- `--container` / `--engine <podman|docker>` / `--image <ref>`：显式指定容器构建方式与镜像
- `--keep-old`：保留输出目录中的旧版本 `.pkg.tar.*`
- `--no-check`：透传 `--nocheck` 给 `makepkg`
- `--syncdeps`：仅宿主机原生 `makepkg` 模式透传 `--syncdeps`

### 2. 手动暂存并在自定义容器内构建

在开发机暂存源码包和 `PKGBUILD`：

```bash
./scripts/build-pacman.sh --source-only --stage-dir /data/pilotd/dev/tmp/pkg/stage
```

然后在 `archlinux` 容器内以非 root 构建用户运行：

```bash
set -a && source build.env && set +a
makepkg -f
```

## 安装与配置

```bash
# 仅安装采集端
sudo pacman -U pilotd-agent-<ver>-<rel>-x86_64.pkg.tar.zst

# 仅安装或同时安装中心端
sudo pacman -U pilotd-hub-<ver>-<rel>-x86_64.pkg.tar.zst
```

### `pilotd-hub`

1. Hub 只提供 HTTP。需要 HTTPS 时请[配置反向代理](../../docs/guide/certificates.md)，旧版配置请先移除 `tls_cert` 与 `tls_key`。
2. 检查 `/etc/pilotd/hub.toml`。注意默认监听 `0.0.0.0:8080` 且固定 Web 登录密码为 `1`，请务必阅读 `/usr/share/doc/pilotd-hub/SECURITY.md` 并通过防火墙、ACL 或反向代理限制访问来源。
3. 校验配置并启动：
   ```bash
   sudo pilotd-hub --check-config --config /etc/pilotd/hub.toml
   sudo systemctl enable --now pilotd-hub.service
   ```

### `pilotd-agent`

1. 在 `/etc/pilotd/agent.toml` 中选择本机 UDS、可信网 HTTP 直连或 HTTPS 代理 连接 Hub。`node_id` 默认为当前主机名，须与签发 Token 时的节点 ID 一致。
2. 写入节点 Token 到 `/etc/pilotd/agent.token`（建议权限 `0640 root:pilotd-agent`）。
3. Agent 和包内配置均通过 `collector.enable_all_by_default = true` 默认请求运行 `sys`、`net_if`、`conntrack`、`probe`、`ebpf_net`、`lan_clients` 和 `domain_attr`。已有有效快照中的模块设置优先。Hub 显示 Agent 上报的实际状态。
   - 省略监测开关时默认允许，包括用户与登录、进程列表、I/O 与精查。升级前核对 `/etc/pilotd/agent.toml` 和 `.pacnew`，旧配置中的 `false` 继续生效。删除相应禁用行并重启即可恢复默认授权。
   - Conntrack 基础统计取决于内核数据源。连接明细还需要本机授权、系统权限和获准订阅。
   - 模板仅探测本机 `icmp://127.0.0.1`。其他目标须加入 `policy.probe_targets`，空数组会禁用探测。
   - 包含匹配版本的 `/usr/lib/pilotd/pilotd-ebpf.o` 和启用 Aya 的 Agent。默认在启动时选择 LAN、WAN 及 cgroup 观测点，详见[自动观测](../../docs/guide/ebpf-and-routing.md)。可见的 DNS/TLS 证据用于域名归属，无证据的字节归入 unknown。
   - Arch 默认通过 `10-monitoring.conf` 提供网络、BPF 和跨用户进程及文件读取权限。升级同样生效，务必检查[安全影响](../../docs/SECURITY.md)和[收紧权限的方法](../../docs/guide/deployment.md)。
4. 校验配置并启动：
   ```bash
   sudo pilotd-agent --check-config --config /etc/pilotd/agent.toml
   sudo systemctl enable --now pilotd-agent.service
   ```

## 升级与卸载

- `/etc/pilotd/hub.toml` 与 `/etc/pilotd/agent.toml` 均列入 `backup`，升级时保留本地修改。
- 卸载：`sudo pacman -R pilotd-hub` / `sudo pacman -R pilotd-agent`（不会自动删除 `/var/lib/pilotd/` 中的持久化数据与 `/etc/pilotd/` 中的凭据或备份配置）。

## 许可证说明

当前仓库尚未包含 `LICENSE` 文件，`PKGBUILD` 使用 `license=('LicenseRef-unknown')`。正式对外分发前需先确定并补充仓库许可证。

### 系统服务权限

安装或升级会加入 Polkit 规则和 `systemd-journal` 附加组。默认允许所有登录用户监控、启停系统服务和查看日志。请先隔离管理网络，按 [Agent 配置](../../docs/reference/agent-config.md) 在本机排除敏感服务。旧配置中显式设置的空白名单会继续禁止对应操作。

### 只读查询 dnsmasq 租约

在运行 dnsmasq 的节点打开「节点详情 → DHCP」。Agent 默认允许查询，并自动查找 `/var/lib/misc/dnsmasq.leases` 等[常见路径](../../docs/reference/agent-config.md#在-hub-查看-ipv4-租约)。使用自定义路径时，在 `[policy]` 中设置 `dhcp_lease_file` 并重启 Agent。请确认服务账户能读取该文件。需要关闭查询时设置 `allow_dhcp_query = false`。安装包不会安装 dnsmasq 或更改地址分配。
