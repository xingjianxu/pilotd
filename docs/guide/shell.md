# Shell 与 Zellij

进入「节点详情 → Shell」后，浏览器自动连接节点本机预设的普通用户。首次进入创建名为 `pilotd` 的 Zellij 会话，再次进入回到同一个会话。使用 Zellij 的原生快捷键管理标签页、分屏和滚动。此入口无需 SSH。需要自行输入 SSH 口令时使用独立的[远程终端](./remote-terminal.md)。

Shell 和远程终端都从 Hub 加载内嵌的 Maple Mono NF CN，浏览器和节点无需安装字体。连接后先加载等宽字符和 Zellij 图标，显示汉字时再加载汉字字形。字体下载失败时仍可使用系统字体操作终端，部分图标可能缺失。

::: danger 启用前限制管理面访问
Web 密码固定为 `1`。**所有能登录 Hub 的人均可使用已授权节点的 Shell，看到他人留下的屏幕，操作仍在运行的程序，并结束整个会话。** 仅在可信管理网络、验证证书的 HTTPS 入口使用。请通过防火墙或代理限制 Web 来源，并限制直连。参见[安全说明](../SECURITY.md)。
:::

## 节点配置

1. 安装 `pilotd-agent` 包及可选依赖 `zellij`。准备独立普通账号，确保主目录存在且可写，登录 Shell 在 `/etc/shells` 中。选择 UID 1000–65533 的低权限用户，禁止 root、pilotd 服务账号、nologin 和 false。不要授予读取 pilotd 凭据、管理服务或免密码提权的权限。
2. 运行 `systemctl edit pilotd-shell.service`，将下面的示例用户换成本机账号。随包提供的占位用户被拒绝。服务只接受本机配置，Web 和 Hub 无法选择用户。

   ```ini
   [Service]
   User=operator
   ```

3. 检查配置并启用按需启动的本地套接字。Agent 的 `[policy]` 下 `allow_shell` 默认为 `true`。从旧版升级时，若配置中仍有 `allow_shell = false`，需要删除该行或改为 `true`。Agent 连接 Hub 时检查套接字，变更套接字后请重启 Agent。

   ```sh
   pilotd-agent --check-config
   systemctl daemon-reload
   systemctl enable --now pilotd-shell.socket
   systemctl restart pilotd-agent
   ```

## Hub 配置

省略 `auth.shell_nodes` 时，所有在本机启用 Shell 的节点默认可用。无需配置 SSH 端口、账号、密钥或额外网络监听端口。若只允许部分节点，在 `hub.toml` 的现有认证节中列出完整 ID。**显式设置 `shell_nodes = []` 会禁用全部节点**，旧版配置中的空列表继续生效。修改后运行 `pilotd-hub --check-config` 并重启 Hub。

```toml
[auth]
shell_nodes = ["router-main", "lan-server"]
```

## 保留与结束

- 切页、切换节点、刷新、断网、登出、Token 吊销和 15 分钟无输入都会断开浏览器。节点上的 Zellij 会话和后台程序继续运行。Hub 或 Agent 重启后，重新进入 Shell 即可恢复。
- 点击「断开连接」保留会话。点击「重新连接」恢复访问。每节点只允许一个 Web 客户端，每分钟最多五次连接。连接失败后不会自动重试或重放输入。
- 「结束会话」需要二次确认，将关闭 `pilotd` 的全部窗格并删除对应的恢复记录。下次进入时创建新会话。用户自行退出或重命名 Zellij 会话后，页面仍只按固定名称附加。
- 节点重启或本机 Shell 服务停止后，原进程已结束。分离时服务会尝试使用 Zellij 的 `save-session` 保存布局（已验证 0.46.1）。有可用布局时可恢复窗格和工作目录，没有可用布局时从主目录重新开始，命令由用户确认后再执行。具体行为见 [Zellij 会话恢复](https://zellij.dev/documentation/session-resurrection.html)。专用配置关闭了屏幕内容序列化和内置 Web 服务。
- 停用单个节点时，设置 `policy.allow_shell = false` 并重启 Agent。也可在 Hub 明确列出仍允许的节点并重启 Hub。需要同时终止本机程序时，先确认工作已保存，再停止 `pilotd-shell.service` 并禁用、停止 `pilotd-shell.socket`。更换预设用户前结束原会话，妥善处理专用缓存目录 `/var/cache/pilotd-shell`，避免转交原用户的布局和命令。

## 故障排查

打开页面无权限时检查节点 ID、两端版本、在线状态和本地策略。连接失败时检查 `systemctl status pilotd-shell.socket pilotd-shell.service`、本机用户以及 `zellij --version`。套接字默认位于 `/run/pilotd-shell.sock`，权限为 `root:pilotd-agent 0660`。不要为排障扩大套接字权限或记录 WebSocket 帧。
