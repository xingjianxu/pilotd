# 安装与更新

pilotd 在 [GitHub Release](https://github.com/xingjianxu/pilotd/releases/latest) 提供 Arch Linux x86_64 安装包。**Hub** 提供 Web 控制台并保存监控数据。**Agent** 采集所在主机的指标，主动连接 Hub。要看 Hub 所在主机的 CPU 和内存，也要在这台机器上安装 Agent。

已经安装好软件包？直接进入[首次配置与启动](./quick-start.md)。

## 在每台机器上选择一条命令

准备好 `curl`、`bash` 和 `pacman`。以下命令按普通用户使用 `sudo` 编写。[安装脚本](../../scripts/install.sh) 下载最新发布的包，按同一 Release 的 `SHA256SUMS` 校验后执行 `pacman -U --noconfirm`。执行前请确认信任脚本和发布来源。

::: code-group
```bash [同机安装 Hub 和 Agent]
curl -fsSL https://raw.githubusercontent.com/xingjianxu/pilotd/master/scripts/install.sh | bash -s -- all
```

```bash [仅 Hub]
curl -fsSL https://raw.githubusercontent.com/xingjianxu/pilotd/master/scripts/install.sh | bash -s -- hub
```

```bash [仅 Agent]
curl -fsSL https://raw.githubusercontent.com/xingjianxu/pilotd/master/scripts/install.sh | bash -s -- agent
```
:::

省略参数等同于 `all`。例如，要监控三台机器并在第一台运行控制台，在第一台选 `all`，另两台各选 `agent`。

## 检查安装结果

```bash
pacman -Q | grep -E '^pilotd-(hub|agent) '
```

核对组件和版本。首次安装会创建服务账户、配置文件和 systemd 单元，服务需要手动配置并启动。

| 已安装的组件 | 配置文件 | 接下来做什么 |
| --- | --- | --- |
| Hub 或两者 | `/etc/pilotd/hub.toml` | [配置并启动 Hub](./quick-start.md#hub) |
| 仅 Agent | `/etc/pilotd/agent.toml` | 请 Hub 管理员[签发节点 Token](./quick-start.md#token)，再[配置远程连接](./quick-start.md#tls) |

## 更新已运行的服务 {#update}

1. 在每台主机上重新执行对应的安装命令。只更新 Agent 时保留末尾的 `agent`。
2. 检查 `/etc/pilotd/` 中的 `.pacnew`，将需要的新设置合入现有文件。保留节点 ID、Token 和证书，复核本机授权。旧版内置 TLS 用户请先按[升级步骤](./certificates.md#upgrade)迁移 Hub 与远端 Agent。无需重新初始化。
3. 只执行已安装组件对应的命令。配置校验成功后再重启。

```bash
sudo -u pilotd-hub pilotd-hub --check-config && sudo systemctl restart pilotd-hub
sudo -u pilotd-agent pilotd-agent --check-config && sudo systemctl restart pilotd-agent
```

在[多节点总览](./quick-start.md#verify)确认节点恢复在线。遇到异常可查看[服务日志](./troubleshooting.md)。从源码构建安装包请看[生产部署与 Arch 打包](./deployment.md)。
