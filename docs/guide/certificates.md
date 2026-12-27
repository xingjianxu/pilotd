# 为内网生成证书

已有可用的服务器证书、私钥和相应的 CA 证书时，可以直接[安装证书并启动 Hub](./quick-start.md#hub)。本页适用于首次搭建、没有现成证书的内网。

示例使用 OpenSSL 创建一个独立的私有证书颁发机构（CA），再为 Hub 签发服务器证书。请在可信的管理机上操作，替换示例 IP。浏览器或 Agent 通过哪个地址连接，证书的主题备用名称（SAN）就要包含哪个地址。

## 生成 CA 和服务器证书

在新的空目录中一次执行下面的 Bash 命令。只在本机访问时可将 `hub_ip` 改成 `127.0.0.1` 并只保留一个 IP 条目。使用域名时，在 `subjectAltName` 行末添加例如 `,DNS:hub.example.internal`。

```bash
(
  set -eu
  umask 077
  hub_ip=192.168.1.10
  mkdir pilotd-pki
  cd pilotd-pki

  openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:prime256v1 -noenc \
    -keyout ca.key -out ca.pem -days 3650 -subj "/CN=pilotd local CA" \
    -addext "basicConstraints=critical,CA:TRUE,pathlen:0" \
    -addext "keyUsage=critical,keyCertSign,cRLSign"

  openssl req -new -newkey ec -pkeyopt ec_paramgen_curve:prime256v1 -noenc \
    -keyout server.key -out server.csr -subj "/CN=$hub_ip"

  cat > server.ext <<EXT
basicConstraints=critical,CA:FALSE
keyUsage=critical,digitalSignature
extendedKeyUsage=serverAuth
subjectAltName=IP:$hub_ip,IP:127.0.0.1,DNS:localhost
EXT

  openssl x509 -req -in server.csr -CA ca.pem -CAkey ca.key -CAcreateserial \
    -out server.pem -days 365 -sha256 -extfile server.ext
  openssl verify -CAfile ca.pem -purpose sslserver -verify_ip "$hub_ip" server.pem
  openssl x509 -in ca.pem -noout -fingerprint -sha256
)
```

应看到 `server.pem: OK` 和 CA 的 SHA-256 指纹。若目录已存在，命令会停止，避免覆盖旧密钥。更换 Hub 地址时，可沿用原 CA 重新签发匹配新地址的服务器证书。

## 将文件交给对应主机 {#distribute}

| `pilotd-pki/` 中的文件 | 去向 |
| --- | --- |
| `ca.key` | CA 私钥未加密，限制访问并离线保管，续签时使用 |
| `server.pem`、`server.key` | 通过安全渠道仅交给 Hub，按[首次配置](./quick-start.md#hub)安装 |
| `ca.pem` | 给管理电脑和每台[远程 Agent](./quick-start.md#tls)，通过可信渠道核对指纹后使用 |

在接收端执行 `openssl x509 -in ca.pem -noout -fingerprint -sha256`，对照生成时的指纹。管理电脑需将核实后的 `ca.pem` 导入浏览器使用的受信任 CA 存储。请注意，信任该 CA 会使客户端接受它签发的其他有效证书。

Hub 启动后，在持有 `ca.pem` 的管理电脑上验证 HTTPS。把地址换成实际监听地址，预期返回的 `status` 为 `ok`。

```bash
curl --fail --cacert ca.pem https://192.168.1.10:8443/healthz
```

服务器证书有效期为 365 天。到期前用 `openssl x509 -in server.pem -noout -dates` 检查日期，更新证书并[校验、重启 Hub](./troubleshooting.md#services)。
