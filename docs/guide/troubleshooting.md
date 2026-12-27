# 服务管理与排错

首次安装请先完成[配置与启动](./quick-start.md)。如果网页打不开，从 Hub 查起。如果网页能打开但节点离线，直接[检查 Agent](#agent)。

## 查看状态和重启服务 {#services}

在对应主机上执行。修改配置、证书或 Token 后，先用实际服务账户检查，再重启对应服务。

::: code-group
```bash [Hub]
systemctl status pilotd-hub --no-pager
sudo journalctl -u pilotd-hub -b -n 50 --no-pager
sudo -u pilotd-hub pilotd-hub --check-config && sudo systemctl restart pilotd-hub
```

```bash [Agent]
systemctl status pilotd-agent --no-pager
sudo journalctl -u pilotd-agent -b -n 50 --no-pager
sudo -u pilotd-agent pilotd-agent --check-config && sudo systemctl restart pilotd-agent
```
:::

临时停止用 `sudo systemctl stop pilotd-agent`，恢复用 `sudo systemctl start pilotd-agent`。Hub 同理。停止 Hub 会中断所有节点的连接。分享日志前请隐去内部地址、节点标识及凭据。

## Hub 无法启动或网页打不开 {#hub}

1. **配置校验失败**。检查 `/etc/pilotd/hub.toml` 中是否有重复的配置节或未知字段。核对 `tls_cert`、`tls_key` 指向的文件是否配对且允许 `pilotd-hub` 读取。缺少证书时请[准备证书](./certificates.md)，Hub 不会回退到 HTTP。
2. **连接被拒绝或超时**。检查 `listen` 的 IP 是否属于 Hub 主机。绑定 `127.0.0.1` 时只有本机能访问。确认防火墙允许需要连接的来源，使用 `https://` 和实际端口。
3. **浏览器不信任证书**。确认电脑时间、证书有效期和 SAN。使用私有 CA 时核对 CA 指纹并导入信任。用[带 CA 校验的健康检查](./certificates.md#distribute)验证服务。返回 `degraded` 时检查 Hub 日志、磁盘空间和数据库目录权限。

## Agent 在运行但节点离线 {#agent}

`--check-config` 通过只说明本地配置通过检查。查看 `sudo cat /var/lib/pilotd/agent/status.json`，对照当前服务进程和节点 ID，结合日志逐项检查。

| 现象 | 排查和处理 |
| --- | --- |
| 同机套接字不存在或无权访问 | 确认 Hub 已启动，两端 `uds_path` 相同。运行 `sudo ls -l /run/pilotd/hub.sock`，检查组为 `pilotd-ipc`、权限为 `0660`，核对两端 systemd 单元的附加组。 |
| 远端连不上 | 确认 `transport = "tls"`，从 Agent 主机检查 Hub 地址和端口。使用代理时确认支持 [HTTP/2 gRPC 双向流](./deployment.md#反向代理与管理面隔离)。 |
| 远端证书验证失败 | 检查 `ca_cert` 是正确的 CA 公共证书，允许服务账户读取，`server_name` 和证书 SAN 匹配。用下方命令验证示例地址。 |
| 认证失败或 Token 丢失 | 核对 `node_id` 与签发时一致，检查 Token 是否过期或被吊销。明文无法找回，可在「节点 Token」中轮换或重新签发，用 `sudoedit /etc/pilotd/agent.token` 更新后重启 Agent。 |
| 在线但个别指标缺失 | 查看[Agent 自身诊断](./agent-diagnostics.md)和模块状态，核对[本机策略](../reference/agent-config.md)、内核能力与数据源。 |

在远程 Agent 上替换示例地址后执行以下命令。它只检查 HTTPS 可达性和证书，不会验证节点 Token。

```bash
sudo -u pilotd-agent curl --fail --cacert /etc/pilotd/hub-ca.pem https://192.168.1.10:8443/healthz
sudo -u pilotd-agent test -r /etc/pilotd/agent.token && echo 'Token 文件可读'
```

修复后[重启对应服务](#services)，回到[多节点总览确认上报](./quick-start.md#verify)。
