# 安全模型与管理面暴露风险说明

依据 [架构设计](ARCHITECTURE.md) 第 5 节，本说明记录 `pilotd-hub` 的认证边界与默认监听风险。

## Arch Agent 监测权限

安装和升级会为 Agent 服务配置 `CAP_NET_ADMIN`、`CAP_NET_RAW`、`CAP_BPF`、`CAP_PERFMON`、`CAP_SYS_PTRACE` 和 `CAP_DAC_READ_SEARCH`。前四项支持网络统计、探测和 eBPF。后两项让 Agent 读取其他账号的进程 I/O、内存与文件描述符统计，也能绕过普通文件读取权限。服务限制了调试和跨进程内存操作相关系统调用，但这些能力仍具有高权限。保护 Agent 程序、配置、字节码及所有管理入口，只在可信节点部署。Linux 权限独立于应用开关，要撤销系统权限请按[部署说明](guide/deployment.md)覆盖能力集。

默认可见的域名和终端地址可能暴露访问习惯。内核只向本机有界缓冲区复制符合条件的 DNS 应答和 TLS ClientHello，Agent 只上报域名统计及证据类型。禁用 `policy.allow_domain_tracking` 可关闭提取。探测默认限于回环地址，不授权外部目标。

## 防火墙授权

[防火墙页面](guide/firewall.md)默认允许查看本机规则、注释、集合成员与计数，可能暴露网络拓扑。日志排行和管理分别默认关闭。启用管理前，务必限制 Hub 入口，保护 Agent 状态目录并保留独立控制台。所有 Web 登录者均能影响此节点的管理通路、转发和服务可达性。管理只操作 `inet pilotd`，与本机其他规则可能相互影响。自动回滚需要 Agent 能运行、拥有内核权限并能识别未被外部修改的托管表。

## dae 本机 API

[dae 监测](guide/dae.md)默认关闭。只在本机配置回环地址和受限的密钥文件。Agent 只请求固定的 GET 路径，不跟随重定向，不向 Hub 提供原生请求转发。请保护密钥和监听端口，关闭 dae 的配置写入仍不限制它的全部运行时操作。不要向不可信的本地进程开放匿名 API。

启用后所有已登录者都能看到组和节点名称，历史包含节点 ID、出站名称和切换前后的节点信息。避免在名称中包含凭据。打开 `allow_details` 还会暴露实时源地址、对端、访问域名、DNS 结果和策略。关闭后停止新读取，已有的历史按保留策略清理。连接、DNS 与诊断快照不进入历史、补传或浏览器持久存储。

## 固定密码 `1` 与 `0.0.0.0` 监听风险

- `pilotd-hub` 默认绑定 `0.0.0.0:8080`（全部 IPv4 接口），并在单端口上同时提供 HTTP Web/REST、WebSocket 与 Agent gRPC。
- 按设计要求，Web 管理面为单用户模式，登录密码固定为 `1`，不强制改密且不显示改密提醒。
- **暴露风险**：任何可访问 Hub Web 监听地址且知晓固定密码 `1` 的来源均可查看监控数据、变更采集配置，以及签发、轮换或吊销节点 Token。代理 TLS 与按 IP 登录限速均**不能**阻止知晓密码的访问者登录。
- **缓解措施**：
  - 使用主机防火墙或网络 ACL 将管理端口限制在可信网段或管理主机。
  - 当需要面向公网接入远端 Agent 时，可将 Hub 置于支持 HTTP/2 gRPC 双向流与 WebSocket Upgrade 的反向代理后，按路径分别限制 `/pilotd.v1.PilotdService/` 与 Web 管理路径的访问来源，并阻止绕过代理的直连。

## 软件包管理权限

Arch 包通过本机 systemd 套接字按需启动独立的 root 服务。新装和升级均默认允许所有 Hub 登录者查询和修改系统软件。持有 Agent 账号或能访问该套接字的本机用户也在信任边界内。**能访问固定密码管理面的人可通过软件包取得节点 root 权限。** Web 会话、CSRF 和绑定原连接的一次性确认用于防止误操作和重放。请先限制网络访问，按需设置 [本机权限](guide/packages.md#设置本机权限)。

开启 AUR 会向第三方发送查询词和外部包名。社区配方及下载内容均可能不可信。普通用户在临时容器中构建时可访问网络。构建隔离不能保证产物、安装脚本及系统钩子安全。请审阅全部依赖，核对变更范围，无法确定时取消操作。Hub 不持久化任务、配方与确认票据，节点 journal 和 pacman 日志会保留操作信息。

## 凭据与传输边界

- **传输保护**：Hub 只监听 HTTP。明文链路上的会话、节点 Token、SSH 登录口令和 Shell 内容可能被读取或篡改。直连限可信隔离网络。跨公网、远程终端和 Shell 请使用 HTTPS 反向代理，仅允许可信代理访问后端。代理与 Hub 建议同机部署，避免明文回源跨越不可信网络。
- **Web 会话与 CSRF**：登录成功发放 256 位随机 `pilotd_session` Cookie（HTTPS 代理应设 `auth.public_https = true` 以添加 `Secure`，始终设置 `HttpOnly`、`SameSite=Strict`、`Path=/`）与 `csrf_token`；所有 Web 写操作（含登出、Token 签发/轮换/吊销）校验 `X-CSRF-Token`；登出或会话过期立即关闭关联 WebSocket。
- **WebSocket Origin 校验**：`/api/v1/ws` 校验有效会话及 `Origin` 头（须匹配入口协议和 Host，或显式列入 `auth.trusted_origins`），拒绝缺失或非受信来源。
- **节点 Token 生命周期**：每节点独立随机 Token（`plt_...`），明文仅在签发或轮换响应中返回一次；SQLite 仅保存 32 字节 SHA-256 摘要（`node_tokens.token_hash`）。轮换支持短期并存宽限窗口；吊销后立即拒绝新 RPC 并主动关闭该 Token 绑定的存量 `ControlStream`、`TelemetryStream`、`FlowStream`。
- **本机 UDS**：`/run/pilotd/hub.sock` 置于 `2750 pilotd-hub:pilotd-ipc` 目录并以 `0660` 创建，隔离跨用户访问且仍对每条 RPC 校验节点 ID、Token 与 `x-conn-id`。
- **日志脱敏**：服务日志不记录密码、会话 Cookie、`csrf_token`、Token 明文或私钥内容。

## 用户与登录

用户快照默认允许。可在 Agent 设置 `policy.allow_users_query = false` 关闭。所有登录用户默认均可查看本地账户、组、主目录、会话和登录来源。Agent 只使用现有权限，能读到 shadow 时仅提取口令状态和账户到期标记。无需为此授权读取 shadow 或 btmp。journal 解析还需系统日志授权并遵守服务过滤规则，独立的本地二进制记录由用户查询开关控制。Hub 无法指定路径、命令或更改账户。快照不传输口令、散列或日志正文，不写入监控历史、补传队列、应用日志或浏览器持久存储。

## 硬件资产

默认允许登录用户查看型号、总线地址、驱动和固件版本。可在 Agent 本机设置 `policy.allow_hardware_query = false` 关闭。仅在可信管理网络中按需开启 `policy.allow_hardware_identifiers = true`，重启 Agent 后所有登录用户都可直接看到完整的整机、主板、内存条、PCI 和 USB 序列号、系统 UUID 及网卡当前 MAC。此开关不改变网络拓扑等既有接口的 MAC 展示。关闭授权并重启后，后续快照不再含有这些标识。

Agent 仅从固定数据源提取展示字段，不传输原始固件表。Hub 无法指定路径或扩大授权。资产快照不写入运行日志、状态文件、历史库、补传缓冲或浏览器持久存储。反向代理也应避免记录响应正文。

## 磁盘与分区

默认允许所有登录用户查看设备名、型号、挂载路径、Btrfs 子卷路径及空间统计，包括升级前未配置此项的节点。路径可能透露主机目录命名，需要限制时在 Agent 的 `[policy]` 下设置 `allow_disk_query = false` 并重启。Hub 只能发送请求 ID。Agent 不接受外部路径，不遍历目录内容，不挂载设备或修改配额，无需新增 Linux 权限。快照不写入历史库、应用日志或浏览器持久存储。

## DHCP 租约

Agent 默认[自动查找 dnsmasq 租约文件](reference/agent-config.md#在-hub-查看-ipv4-租约)。升级前未指定路径的节点也会生效。除非设置 `allow_dhcp_query = false`，所有已登录用户都能查看租约中的 IP、MAC、主机名和客户端 ID。仅在可信管理网络启用，为 Agent 提供受信任租约文件的只读权限。Hub 无法选择文件路径或写入租约。查询结果不进入日志、历史库或浏览器持久存储。`allow_dhcp_leases` 只控制终端流量关联。

## 系统服务与日志

默认情况下，所有登录用户均可监控、启停在线节点的系统服务并查看日志。升级前检查每台 Agent 的 `[systemd]`，缺省的两个白名单均允许全部服务，显式空数组仍拒绝对应操作。用 `exclude` 排除敏感服务和维持远程访问的服务。获准的启停与日志读取沿用固定密码，无二次验证。能接触管理入口的用户可能中断服务或读到日志中的敏感信息，务必先用网络隔离限制来源。启停可能触发 systemd 依赖关系，停止网络或 Agent 服务可能导致失联。

Agent 只接受类型化请求并独立核验本机排除规则、白名单与服务身份。Arch 包给 Agent 进程读取系统 journal 的权限，并通过 Polkit 给专用账号授予系统服务启停权限。排除规则限制 pilotd 的采集和 Hub 访问，本机进程的系统权限仍然存在。需要进一步缩小授权时，参考[权限配置](reference/agent-config.md)。启停操作在 Hub 记录来源、节点、服务、动作及结果。日志正文只按需转发，禁止写入 pilotd 日志、SQLite、补传队列和浏览器持久存储。精选系统日志默认开放，可能包含用户名、来源地址和进程信息。服务过滤按 journal 中的来源和目标单元执行，其他来源的正文仍可能提及受限服务。可在 Agent 设置 `systemd.system_logs_enabled = false` 单独关闭。上游 journald 仍按主机自身策略保留原始记录。外部代理也应禁用响应正文日志和缓存。

## 进程信息

整机列表和按需 I/O 默认开放，可分别用 `process.allow_list = false` 和 `process.allow_io_table = false` 关闭。登录用户可看到进程名、用户、资源和可识别的服务名。请只在可信管理网络开放。Agent 使用专用账号和服务配置的 procfs 读取权限，不读取环境变量和命令行。按本机 `systemd.exclude` 排除服务，排除非空且无法核实 cgroup 归属时隐藏相应进程。名称本身仍可能含敏感数据。不要在代理记录请求和响应正文。Hub 验证会话、CSRF、节点和当前连接，快照仅用于本次查看。页面历史、SQLite、断网缓冲与 Agent 状态文件均不保存进程列表。

Agent 自身诊断默认独立开放给已登录的管理用户，包含线程名和运行统计。可通过本机 `process.allow_agent_diagnostics = false` 禁用。内存精查与 FD 分类默认允许，可分别用 `process.allow_memory_inspect = false` 和 `process.allow_fd_summary = false` 关闭，不输出 FD 路径、套接字端点或内存映射内容。

进程操作默认关闭。启用后，Agent 要求目标与自身使用同一获准的非 root UID，并拒绝通过 `CAP_KILL` 扩展信号权限。systemd 管理、PID 1、Agent、Hub、关键管理程序和归属无法确认的进程受到保护。Hub 使用独立的会话标记绑定确认，Agent 通过 pidfd 绑定目标实例。可执行文件、UID 和 cgroup 在发送信号前复核。pidfd 解决 PID 重用，目标进程仍有可能并发执行或改变状态。提交审计记录请求编号、来源、节点、PID、启动标识、信号和结果。请避免让反向代理记录进程请求正文，尤其是操作票据。

直接信号限定于 Agent 所在的主机和可见的 cgroup 层级。命名空间根目录无法确认外部服务归属，拒绝直接信号。私有 cgroup 命名空间可能隐藏更外层的管理关系，请勿在这种部署中开启操作。同 UID 由 Agent 在发送前复核。pidfd 绑定进程实例，不能原子冻结目标凭据，Linux 对同一 Unix 会话的 SIGCONT 另有权限例外。

## 持久 Shell

[Shell](guide/shell.md) 在本机指定普通账号并启用 systemd 套接字后默认开放。省略 Hub 的 `auth.shell_nodes` 会允许所有已配置节点，显式设置 `[]` 禁用全部。节点可用 `policy.allow_shell = false` 独立关闭。**所有能用固定密码登录 Web 的人都能以该普通用户操作节点，共享会话内容和运行中的程序。** 该服务不经过 SSH 或 PAM 登录校验。应限制管理入口，选择独立低权限账号，信任 Hub 和本机 Agent，并限制 Unix 套接字权限。监控白名单不限制交互命令。

连接撤销时分离客户端，已经启动的程序继续运行。pilotd 不保存终端正文。节点的 Zellij 缓存可包含工作目录、窗格布局与命令，用户 Shell 也可能写入历史。停用或交接账号前先确认留存内容并结束会话。

## 远程终端

[远程终端](guide/remote-terminal.md) 默认关闭。固定 Web 密码只能进入管理页面，建立终端另需 SSH 认证。Hub 验证 SSH 主机指纹，SSH 服务控制实际账号权限。Agent 仅连接本机配置的回环端口。必须信任 Hub 主机，拥有 Hub 控制权的人可以接触 SSH 口令，并能通过启用的通道访问对应本机服务。应在节点 SSH 服务端独立限制账号、权限和认证方式。

Hub 记录来源 IP、节点、账号、会话开始与结束状态。pilotd 不记录 SSH 口令及终端正文，不把内容送入监控历史、补传或浏览器持久存储。SSH 服务、Shell 历史、审计系统和外部代理有各自的记录策略。不要启用包含帧正文的调试日志。
