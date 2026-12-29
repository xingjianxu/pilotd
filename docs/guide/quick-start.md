# 首次配置与启动

从[安装 Arch 软件包](./installation.md)到看到第一台机器的指标，只需启动一个 Hub，再为每个 Agent 分别签发 Token。

| 你的场景 | 从这里开始 |
| --- | --- |
| 一台机器同时运行 Hub 和 Agent | [启动 Hub](#hub) → [签发 Token](#token) → [同机接入](#uds) |
| Hub 与 Agent 分开部署 | [启动 Hub](#hub) → [签发 Token](#token) → [远程接入](#tls) |
| 已有 Hub，再加一台机器 | 跳到[签发 Token](#token)，每台机器使用不同的节点 ID |

从源码体验请看[开发环境启动](./development.md#dev-start)。以下操作使用安装包提供的配置和 systemd 服务。

## 1. 在中心主机启动 Hub {#hub}

::: warning 先限制管理面的访问范围
安装包默认监听 `0.0.0.0:8080`，Web 登录密码固定为 **`1`**。登录者可以签发 Token，并在 Agent 授权范围内管理系统服务和 [Arch 软件包](./packages.md)。启动前请用防火墙或 ACL 限制来源，避免直接暴露到公网。需要分开控制 Web 与 Agent 的访问时，参阅[反向代理与管理面隔离](./deployment.md#反向代理与管理面隔离)。
:::

### 选择监听地址

运行 `sudoedit /etc/pilotd/hub.toml`，修改现有 `[server]` 中的 `listen`，保留其他字段。

- **只在本机打开浏览器，Agent 也在本机**，设为 `listen = "127.0.0.1:8080"`。
- **从其他机器访问**，设为 Hub 的管理网地址，例如 `listen = "192.168.1.10:8080"`。请换成实际的本机地址，并确保管理电脑和远程 Agent 能访问该端口。

Hub 只提供明文 HTTP，直连限可信网络。需要 HTTPS 时，请按[反向代理指南](./certificates.md)设置入口并限制后端直连。旧版配置中的 `tls_cert`、`tls_key` 必须移除。

### 校验并启动

```bash
sudo -u pilotd-hub pilotd-hub --check-config && sudo systemctl enable --now pilotd-hub
systemctl is-active pilotd-hub
```

看到 `config ok` 和 `active` 后，打开 `http://127.0.0.1:8080` 或实际的管理网地址，例如 `http://192.168.1.10:8080`。若校验或访问失败，查看[Hub 排错步骤](./troubleshooting.md#hub)。

## 2. 在 Web 控制台签发节点 Token {#token}

1. 输入密码 `1` 登录。在 **多节点总览** 打开 **节点 Token**，也可以直接打开 Hub 的 `/tokens` 页面。
2. 输入唯一的节点 ID。默认使用 Agent 所在主机的主机名，可在该机运行 `cat /proc/sys/kernel/hostname` 查看。也可自定义 ID，例如 `router-main`。
3. 填写「有效期秒数」，或显式勾选「永不过期」，然后点击 **签发 Token**。每台 Agent 都需要自己的 Token，包括同机节点。
4. 点击 **复制 Token**，通过安全渠道交给对应主机的管理员。隐藏明文或离开页面后无法再次查看。

在 **Agent 所在主机** 首次创建凭据文件，粘贴一行 Token 后保存。已有文件时直接用 `sudoedit` 编辑，避免清空现有凭据。

```bash
sudo test -e /etc/pilotd/agent.token || sudo install -m 0640 -o root -g pilotd-agent /dev/null /etc/pilotd/agent.token
sudoedit /etc/pilotd/agent.token
```

## 3. 在采集主机选择一种接入方式 {#agent}

运行 `sudoedit /etc/pilotd/agent.toml`。用下面**一种**配置替换原有的 `[node]` 和 `[hub]` 两节，保留其余配置。如果按主机名签发了 Token，省略 `node_id` 这一行即可。若使用自定义 ID，把 `router-main` 改成签发 Token 时填写的节点 ID。

### 同机接入 · Unix 套接字 {#uds}

Hub 与 Agent 在同一台机器时，沿用安装包默认套接字路径。无需给 Agent 复制证书。

```toml
[node]
node_id = "router-main"
state_dir = "/var/lib/pilotd/agent"

[hub]
transport = "uds"
uds_path = "/run/pilotd/hub.sock"
token_file = "/etc/pilotd/agent.token"
```

保存后直接[启动 Agent](#start-agent)。

### 远程接入 {#tls}

在可信的隔离网络中，Agent 可直接连接 Hub 的 HTTP 端口。将 IP 换成实际监听地址。跨公网时使用[代理的 HTTPS 地址](./certificates.md#agent)，避免传输明文 Token。

```toml
[node]
node_id = "router-main"
state_dir = "/var/lib/pilotd/agent"

[hub]
transport = "http"
url = "http://192.168.1.10:8080"
token_file = "/etc/pilotd/agent.token"
```

## 4. 检查授权并启动 Agent {#start-agent}

Arch 包默认提供网络、eBPF 和跨用户进程监测权限。默认允许 Hub 用户启停系统服务并查看日志。先核对 [Agent 本机策略](../reference/agent-config.md)中的 `[policy]`、`[process]` 和 `[systemd]`。例如，只需监控而不允许启停服务时，把原有的 `control_allowlist` 改为 `[]`。

```bash
sudo -u pilotd-agent pilotd-agent --check-config && sudo systemctl enable --now pilotd-agent
systemctl is-active pilotd-agent
```

## 5. 确认节点在线并有数据 {#verify}

在[Web 控制台](./web-console.md)选择 **多节点总览**，确认节点 ID 正确且状态为在线。点击节点名称，观察 CPU、内存或网卡指标是否更新。

也可以在 Agent 主机查看本地状态。

```bash
sudo cat /var/lib/pilotd/agent/status.json
```

确认 `connected` 为 `true`，等待上报后 `acked_seq` 大于零。若服务显示 `active` 但节点离线，按[连接与认证排错](./troubleshooting.md#agent)检查。添加下一台主机时，从[签发新 Token](#token)开始。
