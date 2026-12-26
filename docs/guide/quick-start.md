# 快速开始

你可以选择在隔离的开发环境中一键体验完整链路，或在 Arch Linux 主机上安装 `pacman` 拆分包进行部署。

::: warning 安全提示
按架构设计第 5 节，`pilotd-hub` 默认绑定 `0.0.0.0:8443`（开发脚本默认 `127.0.0.1:18443`），Web 单用户登录密码固定为 **`1`**，不强制改密且不提示改密。部署到多主机网络前务必阅读 [安全模型与暴露边界](/SECURITY)，并使用防火墙、ACL 或反向代理限制访问来源。
:::

## 路径 A：开发环境一键启动

开发环境全部数据隔离在 `/data/pilotd/dev/runtime/` 下，包含本机 `pilotd-hub` 与通过 UDS 接入的 `pilotd-agent`。

### 1. 构建并串行部署

```bash
./scripts/deploy-dev.sh
```

该脚本自动完成：
- 检查 `protoc` 与构建环境，调用 `./scripts/build.sh --release`（含 Web 前端构建与内嵌）。
- 通过 `deploy.lock` 互斥锁防止并发替换。
- 执行防回退校验、配置预检、原子替换二进制并在失败时自动回滚。
- 仅保留当前运行版本，自动清理被替换的旧二进制。

### 2. 查询状态、版本与健康检查

```bash
./scripts/dev-ctl.sh status
./scripts/dev-ctl.sh version
./scripts/dev-ctl.sh health
```

默认服务监听 `https://127.0.0.1:18443`（自签证书），使用浏览器访问并输入固定密码 `1` 即可查看多节点总览。如服务异常，查看日志：

```bash
tail -n 100 /data/pilotd/dev/runtime/logs/hub.log
tail -n 100 /data/pilotd/dev/runtime/logs/agent.log
```

## 路径 B：Arch Linux 主机首次安装

### 1. 安装拆分包

从本地构建产物目录 `/data/pilotd/dev/packages/archlinux/`（构建方式见 [生产部署与 Arch 打包](/guide/deployment)）拷贝并安装：

```bash
# 仅中心端
sudo pacman -U pilotd-hub-0.1.0-1-x86_64.pkg.tar.zst

# 采集端（可与 Hub 同机安装）
sudo pacman -U pilotd-agent-0.1.0-1-x86_64.pkg.tar.zst
```

### 2. 准备 Hub TLS 证书并启动

`pilotd-hub` 强制启用 TLS 1.3，证书或私钥缺失/不可读时拒绝启动，绝不回退至明文 HTTP：

```bash
sudo install -d -m 0750 -o root -g pilotd-hub /etc/pilotd/certs
# 将有效证书与私钥部署至以下默认路径（或修改 /etc/pilotd/hub.toml）
sudo chmod 0640 /etc/pilotd/certs/server.pem /etc/pilotd/certs/server.key
sudo chown root:pilotd-hub /etc/pilotd/certs/server.pem /etc/pilotd/certs/server.key

sudo pilotd-hub --check-config --config /etc/pilotd/hub.toml
sudo systemctl enable --now pilotd-hub.service
```

### 3. 登录 Web 控制台并签发节点 Token

1. 浏览器访问 `https://<hub-host>:8443`，输入密码 `1` 登录。
2. 在左侧选择器中选择 **多节点总览**，点击下方的 **节点 Token**，为目标节点（例如 `router-main`）签发独立 Token。
3. **立即复制明文 Token**（形如 `plt_...`）——明文仅在签发或轮换响应中返回一次，SQLite 仅保存 SHA-256 摘要。

### 4. 配置并启动 Agent

将 Token 写入受限文件：

```bash
sudo install -m 0640 -o root -g pilotd-agent /dev/null /etc/pilotd/agent.token
# 填入刚才签发的 plt_... Token（无多余空格）
sudoedit /etc/pilotd/agent.token
```

编辑 `/etc/pilotd/agent.toml`（本机同驻优先使用 UDS，远端节点改为 `transport = "tls"` 并配置 `url`、`ca_cert`、`server_name`）：

```toml
[node]
node_id = "router-main"
state_dir = "/var/lib/pilotd/agent"

[hub]
transport = "uds"
uds_path = "/run/pilotd/hub.sock"
token_file = "/etc/pilotd/agent.token"
```

校验配置并启动服务：

```bash
sudo pilotd-agent --check-config --config /etc/pilotd/agent.toml
sudo systemctl enable --now pilotd-agent.service
```

### 5. 验证接入

```bash
curl -k https://127.0.0.1:8443/healthz
```

返回 JSON 中 `status` 应为 `"ok"`，Web 监控台 **多节点总览** 中可见 `router-main` 节点进入在线状态并持续上报 `sys` 与 `net_if` 指标。
