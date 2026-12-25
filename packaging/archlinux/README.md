# Arch Linux pacman 安装包

`pilotd` 提供基于 `makepkg` 的拆分包（`pkgbase=pilotd`），生成两个独立子包，便于按节点角色部署：

| 子包 | 内容 | 适用节点 |
| --- | --- | --- |
| `pilotd-hub` | `/usr/bin/pilotd-hub`（内嵌 Web 前端）、`/etc/pilotd/hub.toml`、systemd 单元、`sysusers.d`/`tmpfiles.d`、安全说明 | 中心节点 / 主软路由 |
| `pilotd-agent` | `/usr/bin/pilotd-agent`、`/etc/pilotd/agent.toml`、systemd 单元、`sysusers.d`/`tmpfiles.d`、可选权限 drop-in 示例 | 所有被监控节点（含弱机与远端 VPS） |

两个子包分别声明各自的 `sysusers.d` 与 `tmpfiles.d` 文件，可单独安装任意一个或同时安装，互不冲突。

## 构建依赖

在 Arch Linux 主机或容器上安装：

```bash
sudo pacman -S --needed base-devel rust nodejs pnpm protobuf
```

说明：当前默认包构建基础监控成员 `pilotd-hub` 与 `pilotd-agent`（不含可选 eBPF 字节码构建）。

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

常用参数：

- `--out-dir <dir>`：指定输出目录（默认 `$PILOTD_PKG_OUT_DIR` 或 `/data/pilotd/dev/packages/archlinux`）
- `--stage-dir <dir>`：指定源码归档与暂存 `PKGBUILD` 目录（默认 `/data/pilotd/dev/tmp/<task>/build/pacman/stage`）
- `--pkgver <ver>` / `--pkgrel <rel>`：覆盖版本号或修订号（默认读取 `Cargo.toml` 的 `[workspace.package].version`）
- `--ref <git-ref>`：指定要归档打包的 Git 提交（默认 `HEAD`）
- `--source-only`：仅在隔离暂存目录生成源码归档、真实 `sha256sums` 的 `PKGBUILD`、`build.env` 及配套文件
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

1. 准备 TLS 证书与私钥（默认 `/etc/pilotd/certs/server.pem` 与 `/etc/pilotd/certs/server.key`，缺失或不可读时拒绝启动）。
2. 检查 `/etc/pilotd/hub.toml`。注意默认监听 `0.0.0.0:8443` 且固定 Web 登录密码为 `1`，请务必阅读 `/usr/share/doc/pilotd-hub/SECURITY.md` 并通过防火墙、ACL 或反向代理限制访问来源。
3. 校验配置并启动：
   ```bash
   sudo pilotd-hub --check-config --config /etc/pilotd/hub.toml
   sudo systemctl enable --now pilotd-hub.service
   ```

### `pilotd-agent`

1. 编辑 `/etc/pilotd/agent.toml`（设置 `node_id` 及 Hub 连接方式：本机 UDS 或远端 TLS）。
2. 写入节点 Token 到 `/etc/pilotd/agent.token`（建议权限 `0640 root:pilotd-agent`）。
3. 默认 `basic` 模式不授予额外 Capabilities；如需增强能力，可参考 `/usr/share/doc/pilotd-agent/systemd/` 下的示例复制到 `/etc/systemd/system/pilotd-agent.service.d/`。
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
