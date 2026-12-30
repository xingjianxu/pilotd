# pilotd

面向 Arch Linux 软路由与多节点 Linux 主机的轻量级分布式性能监控系统，由中心汇总节点 `pilotd-hub`（单端口 HTTP/2 gRPC + REST + WebSocket + 内嵌 Web 前端）与轻量采集节点 `pilotd-agent`（零监听端口、零外部进程派生）组成。

常规监控默认每 30 秒采集一次。打开 Web 实时监控后，所需模块默认每秒更新，历史记录仍按常规周期生成。两种周期均可在 [Agent 配置](docs/reference/agent-config.md#collector)或节点配置页面按模块设置。

- **在线文档**：[https://xingjianxu.github.io/pilotd/](https://xingjianxu.github.io/pilotd/)
- **系统架构基线**：[docs/ARCHITECTURE.md](docs/ARCHITECTURE.md)
- **安全模型与暴露边界**：[docs/SECURITY.md](docs/SECURITY.md)

## 一行安装或更新（Arch Linux）

在装有 `curl` 的 Arch Linux 主机上运行以下命令，默认从 [最新 GitHub Release](https://github.com/xingjianxu/pilotd/releases/latest) 下载并安装或更新 Hub 和 Agent。

```bash
curl -fsSL https://xingjianxu.github.io/pilotd/install.sh | bash -s --
```

只安装或更新一个组件时，在命令末尾加 `agent`（采集端）或 `hub`（中心端），例如将末尾改为 `bash -s -- agent`。省略参数或加 `all` 会同时处理两者。

[安装脚本](scripts/install.sh) 校验 SHA-256 后调用 `pacman -U --noconfirm`（非 root 用户需 `sudo`）。更新已有服务请看[更新步骤](https://xingjianxu.github.io/pilotd/guide/installation#update)。

## 首次配置与启动

1. 在中心主机[配置并启动 Hub](https://xingjianxu.github.io/pilotd/guide/quick-start#hub)。Web 密码固定为 `1`，请先限制管理面访问来源。
2. 在控制台为每台机器[签发节点 Token](https://xingjianxu.github.io/pilotd/guide/quick-start#token)。
3. 根据位置选择[同机套接字](https://xingjianxu.github.io/pilotd/guide/quick-start#uds)或[远程接入](https://xingjianxu.github.io/pilotd/guide/quick-start#tls)，启动 Agent 后在多节点总览确认指标更新。

遇到问题请看[服务管理与排错](https://xingjianxu.github.io/pilotd/guide/troubleshooting)。

## 核心特性

- 弱机常规监控下 `pilotd-agent` 采用 Tokio `current-thread` 运行时，目标 RSS 10 MB 量级，Arch 安装包通过 systemd 授予监测所需权限。
- 所有指标直接读取 `/proc`、`/sys`、Netlink、systemd D-Bus、Socket 与可选 Aya eBPF，禁止周期性 `fork` 外部命令。
- [软件包管理](docs/guide/packages.md)支持 Arch Linux 的 pacman 和 AUR。Arch Agent 新装和升级后默认允许所有 Hub 登录者修改系统软件，请先限制管理入口或在本机关闭写权限。
- 在节点的[硬件资产](docs/guide/web-console.md#硬件资产)页按需查看 CPU、整机与主板、内存条、PCI、USB、网卡驱动和固件版本。序列号、UUID 和 MAC 需在 Agent 本机单独授权。
- 在[防火墙](docs/guide/firewall.md)页查看 nftables 规则、命中趋势、拦截排行和 NAT 映射。本机授权后可试应用托管规则、转发和 IP 黑白名单，超时未确认自动回滚。
- Agent [自动发现本机 dae](docs/guide/dae.md)，提供进程概览。原生 API 可读时可查看出站组、节点健康、流量趋势与选路变化。另行授权后，可从内网设备或域名查看当前代理连接、DNS 和数据路径诊断。
- 在节点的[监听端口](docs/guide/web-console.md#监听端口)页查看 TCP 监听、UDP 绑定及最近变化，按进程或服务跳转管理。端口快照只在实时页面使用。
- 在节点详情的 DHCP 页面只读查看和搜索 dnsmasq IPv4 租约。Agent 默认[自动查找租约文件](docs/reference/agent-config.md#在-hub-查看-ipv4-租约)。
- 默认监控所有系统服务，支持启停和查看 journal。可在 [Agent 配置](docs/reference/agent-config.md) 用通配符排除服务，日志正文不另存。
- gRPC 控制、指标、连接、逐核及服务管理流分离，有界断网缓冲与累计 ACK 幂等补传。
- 本机同驻通过 `/run/pilotd/hub.sock` UDS 与远端 HTTP/2 节点共享统一数据模型。Hub 默认只监听 HTTP（`0.0.0.0:8080`），需要 HTTPS 时请配置[反向代理](docs/guide/certificates.md)。
- 单二进制通过 `rust-embed` 内嵌预压缩 React + `@bixlab/mtone` + `uPlot` 前端静态产物。
- 提供 `pilotd-hub` 与 `pilotd-agent` 拆分 Arch Linux `pacman` 安装包。

## 常用命令

```bash
# 全仓构建、检查与文档构建
./scripts/build.sh --release
./scripts/build-docs.sh
./scripts/check.sh

# 本地开发环境部署与控制
./scripts/deploy-dev.sh
./scripts/dev-ctl.sh status

# 构建 Arch Linux pacman 安装包（无 makepkg 时自动回退容器构建）
./scripts/build-pacman.sh
```

完整开发与目录隔离规范见 [AGENTS.md](AGENTS.md)。

## dae 端到端测试

运行 `./scripts/check.sh` 后，执行 `PILOTD_TEST_DAE=1 ./scripts/test-e2e.sh`。测试使用独立的回环 API、Agent 与 Hub，无需在宿主机安装 dae。可将 `PILOTD_TEST_DAE_OLD_AGENT` 指向旧 Agent 核对兼容性。另设 `PILOTD_PLAYWRIGHT_CORE` 和 `PILOTD_CHROMIUM` 可验证页面、设备和域名入口及切页停止读取。

## DHCP 端到端测试

运行 `./scripts/check.sh` 后，在允许创建用户、挂载和网络命名空间的 Linux 开发机上运行 `PILOTD_TEST_DHCP=1 ./scripts/test-e2e.sh`。需安装 dnsmasq、iproute2、util-linux（含 setpriv）和 BusyBox udhcpc，可用 `PILOTD_UDHCPC` 指定客户端路径。测试在独立网络中通过虚拟网卡实际分配地址，用临时 Hub 与 Agent 验证自动发现、显式路径、授权和租约内容。可按下节设置浏览器变量，核验页面搜索、刷新和切页行为。

## 系统服务端到端测试

在当前提交运行 `./scripts/check.sh` 后，设置 `PILOTD_TEST_SYSTEMD_IMAGE` 为本地含 systemd 的 Arch Linux Podman 镜像，再运行 `./scripts/test-e2e.sh`。测试使用隔离的 Hub、无网络容器及模拟服务。镜像安装了 Polkit 时还会使用普通用户验证随包安装的规则。浏览器验证另需将 `PILOTD_PLAYWRIGHT_CORE` 指向 playwright-core 包目录，`PILOTD_CHROMIUM` 指向 Chromium 可执行文件。

## 仓库目录

- `crates/`：Rust Workspace（`pilotd-proto`、`pilotd-ebpf-common`、`pilotd-ebpf`、`pilotd-agent`、`pilotd-hub`、`pilotd-packages`）
- `web/`：React + TypeScript + Vite 内嵌监控台前端
- `docs/`：VitePress 文档站点源码及架构/安全文档
- `deploy/`：Linux `systemd`、`sysusers.d`、`tmpfiles.d` 与示例配置模板
- `packaging/archlinux/`：Arch Linux `makepkg` 拆分包定义
- `scripts/`：构建、检查、测试、打包与开发部署脚本
- `tests/`：跨组件端到端测试与固定测试样例

## 进程查看与隔离测试

在 [Agent 本机启用进程查看](docs/reference/agent-config.md#进程查看) 后，可在「节点详情 → 进程管理」查看列表、进程树和短时曲线。进程信息仅按需读取，不保存历史。隔离测试使用 `PILOTD_TEST_PROCESS=1 ./scripts/test-e2e.sh`，需允许创建用户与 PID 命名空间。可设置 `PILOTD_TEST_OLD_AGENT` 验证旧节点兼容。
