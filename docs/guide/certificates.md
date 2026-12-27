# 通过反向代理提供 HTTPS

Hub 默认在 `0.0.0.0:8080` 同时接收 HTTP、WebSocket 和明文 HTTP/2（h2c）。在可信隔离网络中可[直接使用 HTTP](./quick-start.md#hub)。需要加密时，由管理员部署反向代理，代理负责证书、私钥和续期。

## 配置 Hub 与代理

以下示例让代理与 Hub 同机运行。在现有 `/etc/pilotd/hub.toml` 对应节修改这两项，保留 UDS、存储和其他设置。

```toml
[server]
listen = "127.0.0.1:8080"

[auth]
public_https = true
```

`public_https` 控制浏览器会话 Cookie 的 `Secure` 属性和 WebSocket 同源检查。Hub 始终监听 HTTP，忽略客户端提供的 `X-Forwarded-Proto`。启用此项后请从 HTTPS 入口登录。代理应保留原始 Host（含非默认端口）和 Origin，转发 WebSocket Upgrade，并允许 gRPC 双向长连接。

::: warning 先限制入口来源
Web 密码固定为 `1`。以下示例仅演示协议转发，使用前请通过防火墙或 VPN 限制可信来源。若需向公网开放 Agent 接入，按[路径隔离管理面](./deployment.md#反向代理与管理面隔离)，仅向授权节点放行 gRPC。代理与 Hub 之间仍是明文，请限制后端直连。
:::

例如在 Caddyfile 中将域名换为实际入口，按自己的证书策略配置 Caddy。将 gRPC 路径转到 h2c，其他请求通过 HTTP/1.1 转发。

```text
hub.example.com {
    reverse_proxy /pilotd.v1.PilotdService/* h2c://127.0.0.1:8080
    reverse_proxy 127.0.0.1:8080
}
```

## Agent 经 HTTPS 连接 {#agent}

修改远端 Agent 的 `[hub]` 节，保留原节点 ID 和 Token。Agent 默认校验系统信任根和 URL 中的主机名。使用私有 CA 时通过可信渠道核对并安装 CA 公共证书，在 `ca_cert` 指定可读路径。证书私钥仅由代理保管。

```toml
[hub]
transport = "tls"
url = "https://hub.example.com"
token_file = "/etc/pilotd/agent.token"
# ca_cert = "/etc/pilotd/hub-ca.pem"
# server_name = "hub.example.com"
```

## 从内置 TLS 版本升级 {#upgrade}

1. 确认新的监听地址与访问控制。需要保留原有 HTTPS 地址时，让代理接管原域名、端口和证书，另选 HTTP 回源端口。安排维护窗口，避免代理与旧 Hub 抢占端口。
2. 在 Hub 的 `[server]` 删除 `tls_cert` 和 `tls_key` 并修改 `listen`。保留旧字段会导致配置校验失败。若浏览器经 HTTPS 访问，按上文设置 `public_https`。
3. 原 HTTPS 入口不变时，Agent 可继续使用 `tls`。改为可信网直连时，先升级 Agent，再显式改为 `transport = "http"`、`url = "http://管理网地址:8080"`，移除 `ca_cert` 与 `server_name`。TLS 失败不会自动改走明文。同机 UDS 配置保持不变。
4. 分别用 `pilotd-hub --check-config`、`pilotd-agent --check-config` 校验，以对应服务账号执行。重启相关服务，检查代理和节点状态。若同一主机名从 HTTPS 改为 HTTP，请清除旧站点的 Secure Cookie 后重新登录。

## 验证连接 {#distribute}

在 Hub 主机检查回源，再从管理机检查代理。使用私有 CA 时给第二条命令加上 `--cacert /path/to/ca.pem`。

```bash
curl --fail http://127.0.0.1:8080/healthz
curl --fail https://hub.example.com/healthz
```

登录代理入口后检查浏览器的 WebSocket 请求使用 `wss://` 且握手返回 `101`。按[节点检查步骤](./quick-start.md#verify)确认 Agent 已连接、确认序号增长。健康检查只覆盖 Web 请求。
