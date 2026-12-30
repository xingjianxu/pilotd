# `pilotd` 系统架构设计文档

> 文档路径：`docs/ARCHITECTURE.md`<br>
> 版本：v0.5（设计基线）<br>
> 目标平台：Arch Linux（软路由主节点、通用服务器、弱性能虚拟机及跨公网 VPS）

---

## 1. 系统定位与核心设计约束

`pilotd` 是一套面向 Arch Linux 软路由与多节点 Linux 主机的轻量级分布式性能监控 Web 系统，由中心汇总节点 `pilotd-hub` 与分布式采集节点 `pilotd-agent` 组成。

### 核心目标与红线

* **极低资源占用**：弱性能虚拟机处于常规监控时，`pilotd-agent` 常驻内存（RSS）控制在 10 MB 量级，平均 CPU 占用低于 0.5%。
* **零外部进程派生**：所有系统与网络指标均通过 `/proc`、`/sys`、Netlink、systemd D-Bus、Socket、授权的本地文件及 eBPF 直接获取，禁止周期性 `fork` 外部命令行工具（如 `ip`、`ss`、`conntrack`、`ping`）。
* **本地授权**：Hub 只能在 Agent 本地策略范围内配置采集、申请实时监控和订阅明细。默认监控全部系统级服务，允许按单个服务启停和查看日志，默认按需开放精选系统日志，Agent 可独立关闭。本机排除规则优先于独立的启停和日志白名单。禁止 Agent 执行通用远程命令、编辑单元文件或自动修改内核参数。独立的 [SSH 终端](guide/remote-terminal.md) 需双端显式开启，登录与命令权限由本机 SSH 服务控制。[持久 Shell](guide/shell.md) 由本机独立的普通用户服务运行 Zellij，本机管理员指定账号并启用套接字后默认可用，Hub 可限制节点，Agent 可单独禁用且只转发受限套接字。监测开关默认允许，本机可逐项禁用。主动探测只使用本机允许的目标，Arch 包随附监测权限和 eBPF 程序，默认由 Agent 在本机选择观测点，可手工指定或关闭。
* **防火墙** 按需通过 `libnftables` 访问 Netlink。Agent 复用自身的隔离工作进程限制库故障与内存影响，不派生外部命令。规则默认只读，拦截日志排行和托管表变更需本机分别开启。托管事务、备份和回滚由节点独立完成，详见[防火墙](guide/firewall.md)。
* **软件包管理** 仅在本机策略允许时按需操作。Arch 包由独立的套接字服务处理 libalpm 事务和 AUR 隔离构建。Agent 不执行构建命令，Hub 无法指定命令、路径、镜像或执行账号。
* **低写入放大**：高频实时指标与瞬时连接表仅驻留内存。SQLite 批量写入聚合结果、缺口和确认进度，避免频繁刷盘损耗软路由 SSD。
* **逐核 CPU 按需采集**：启用 `sys` 时持续采集整机 CPU。只有实时分核心图表存在有效明细订阅时才读取和计算逐核计数。逐核 CPU 样本禁止进入普通指标流、断网缓冲、补传、持久化或降采样。
* **紧凑且可管理的历史存储**：SQLite 指标层共用整数序列字典。按已结束时间桶降采样，限制索引重复存储，并对保留期、积压、容量及实际写入量持续观测。
* **按职责选取网络数据源**：接口与拓扑保留原生系统接口。Conntrack 提供常规监控的容量、异常统计与按需连接观测。终端、策略及本机服务流量由本地授权的 eBPF 计量。

---

## 2. 命名规范与仓库目录结构

### 2.1 统一命名约定

| 类别 | 规范名称 | 说明 |
| :--- | :--- | :--- |
| **中心端二进制** | `pilotd-hub` | 节点接入（gRPC）、Web 服务（Axum REST + WS）、SQLite 存储、降采样引擎与前端托管 |
| **采集端二进制** | `pilotd-agent` | 节点常驻采集进程，可加载随包安装的纯 Rust Aya eBPF 字节码 |
| **Workspace Crates** | `pilotd-proto`、`pilotd-ebpf-common`、`pilotd-ebpf`、`pilotd-agent`、`pilotd-hub`、`pilotd-packages` | 编译期隔离重型依赖，确保采集端二进制精简 |
| **Protobuf 包名** | `pilotd.v1` | 全系统统一协议与 gRPC Service 命名空间 |
| **systemd 单元** | `pilotd-hub.service`、`pilotd-agent.service` | 独立启停、权限边界与 cgroup 资源限额 |
| **系统用户与组** | `pilotd-hub`、`pilotd-agent` | 通过 `systemd-sysusers` 声明式创建 |
| **配置与运行路径** | `/etc/pilotd/hub.toml`、`/etc/pilotd/agent.toml`<br>`/var/lib/pilotd/hub/`、`/var/lib/pilotd/agent/`、`/run/pilotd/hub.sock` | 本机同驻时优先走 Unix Domain Socket |

### 2.2 仓库目录规划

```text
pilotd/
├── Cargo.toml                         # Rust Workspace 根配置
├── Cargo.lock                         # Rust 依赖锁定
├── rust-toolchain.toml                # Rust 工具链版本
├── .gitignore
├── AGENTS.md                          # 开发与交付约定
├── README.md
├── docs/
│   └── ARCHITECTURE.md
├── crates/                            # Rust Workspace 成员
│   ├── pilotd-proto/
│   │   ├── Cargo.toml
│   │   ├── build.rs                  # 由 Protobuf 生成 Rust 绑定
│   │   ├── proto/pilotd/v1/pilotd.proto
│   │   └── src/lib.rs
│   ├── pilotd-ebpf-common/
│   │   ├── Cargo.toml
│   │   └── src/lib.rs                # no_std 共享结构体，BPF Map 键值使用 #[repr(C)]
│   ├── pilotd-ebpf/
│   │   ├── Cargo.toml
│   │   └── src/main.rs               # Rust aya-ebpf CO-RE 内核态程序
│   ├── pilotd-packages/               # 共享类型和 Arch 专用软件包服务
│   ├── pilotd-agent/
│   │   ├── Cargo.toml
│   │   ├── src/
│   │   │   ├── main.rs               # 进程入口与模块组装
│   │   │   ├── lib.rs
│   │   │   ├── config.rs             # 本地配置、策略限制与配置快照
│   │   │   ├── collector/            # Collector Trait、采集与指标计算
│   │   │   ├── source/               # 采集模块共享的系统数据源
│   │   │   ├── scheduler/            # 常规监控与实时监控调度
│   │   │   └── transport/            # 合批、缓冲与 gRPC 客户端
│   │   └── tests/                    # Agent 集成测试
│   └── pilotd-hub/
│       ├── Cargo.toml
│       ├── migrations/               # SQLite 迁移脚本
│       ├── src/
│       │   ├── main.rs               # 进程入口与 Axum、Tonic 服务组装
│       │   ├── lib.rs
│       │   ├── config.rs             # Hub 本地配置
│       │   ├── grpc/                 # Agent gRPC 接入
│       │   ├── ingest/               # 批次接收、幂等、缺口与确认
│       │   ├── storage/              # SQLite 写入、历史查询与降采样
│       │   ├── node/                 # 节点状态、采集配置与生效连接管理
│       │   ├── realtime/             # 实时缓存、订阅合并与租约
│       │   ├── auth/                 # Web 会话与节点 Token
│       │   └── api/                  # Web REST、WebSocket 与静态资源入口
│       └── tests/                    # Hub 集成测试
├── web/                               # React + TypeScript + Vite 前端工程
│   ├── package.json
│   ├── pnpm-lock.yaml
│   ├── tsconfig.json
│   ├── vite.config.ts
│   ├── index.html
│   └── src/
│       ├── main.tsx
│       ├── App.tsx
│       ├── api/                       # REST 客户端与 WebSocket 连接管理
│       ├── generated/                 # ts-rs 生成的 Web 接口类型
│       ├── components/charts/         # uPlot 与 @bixlab/mtone 视觉桥接层
│       ├── pages/                     # 多节点总览、软路由详情与节点配置
│       ├── hooks/                     # 页面和组件复用的 Hooks
│       └── stores/                    # 前端状态管理
├── deploy/                            # Linux 系统部署资源
│   ├── systemd/                       # Hub 与 Agent 服务单元
│   ├── sysusers.d/                    # 服务用户和组
│   ├── tmpfiles.d/                    # 运行目录及权限
│   └── config/
│       ├── hub.toml.example
│       └── agent.toml.example
├── scripts/                           # 构建、检查与部署辅助入口
└── tests/
    ├── e2e/                           # 跨组件端到端场景
    └── fixtures/                      # 版本化的测试样例数据
```

### 2.3 构建与目录使用

* `crates/pilotd-proto/proto/pilotd/v1/pilotd.proto` 是 Hub 与 Agent 共用的协议定义。该 crate 的 `build.rs` 将 Rust 绑定写到 Cargo 的 `OUT_DIR`，源码通过 `lib.rs` 暴露绑定。
* 常规 Rust 构建使用 Workspace 的 `default-members` 选择 Hub、Agent、协议库和 `pilotd-packages` 共享库。Arch 安装包启用 `pilotd-packages/arch` 特性并编译依赖 libalpm 的独立软件包服务。启用 eBPF 时，专用构建入口先按 BPF 目标编译 `pilotd-ebpf`，Arch 包从同一提交构建启用 Aya 的 Agent 和独立 ELF 文件。`pilotd-ebpf-common` 仅承载两侧共享的数据布局，提供可选流量计量与域名分析。基础监控构建无需 eBPF 工具链。面向常规 Rust 目标的 CI 检查选择默认成员或显式指定 crate，BPF 目标由单独的检查流程验证。Cargo 命令使用 `--workspace` 时仍会选中 eBPF crate。
* 单个 crate 的集成测试放在各自的 `tests/`，跨组件场景放在根目录的 `tests/e2e/`，通过 `scripts/` 中的系统测试入口运行。测试样例数据放在 `tests/fixtures/`，测试实例的配置、数据库和套接字放在独立临时目录。
* 源码、锁文件、迁移脚本、部署模板、测试代码及样例数据纳入 Git。Web 接口类型按第 4.2 节纳入 Git。Rust 生成绑定、编译产物、Web 静态产物、临时测试数据和开发运行数据留在工作树外，目录约定见 [AGENTS.md](../AGENTS.md#开发目录)。

---

## 3. 总体架构与运行拓扑

### 3.1 连接方向与单端口复用

* **Agent 主动外连**：所有被监控节点上的 `pilotd-agent` 主动向 `pilotd-hub` 发起基于 HTTP/2 的 gRPC 长连接，Agent 侧不监听任何网络端口，只需允许到 Hub 的出站连接，无需在 Agent 所在网络配置入站端口映射。
* **本机监控一致化**：当 `pilotd-hub` 本身部署在主软路由上时，仍在本机独立运行一个 `pilotd-agent`，通过 `tonic` 原生支持的 Unix Domain Socket（`/run/pilotd/hub.sock`）连接 Hub。Hub 进程无需申请任何网络采集权限。UDS 通过文件权限限制访问，仍验证节点 Token，本机与远端共享同一套数据模型。
* **Hub 单端口复用（Axum + Tonic）**：默认监听 `0.0.0.0:8080`，仅提供 HTTP。自动识别 HTTP/1.1 或明文 HTTP/2（h2c），按 gRPC 服务路径及媒体类型分流，WebSocket 支持 HTTP/1.1 Upgrade。Web 会话与 Agent Token 分别校验。反向代理为可选部署方式，需验证 gRPC 双向流、WebSocket 升级和长连接超时配置。

### 3.2 控制、历史与实时数据路径

远端 Agent 与 Hub 在同一条 HTTP/2 连接上使用独立逻辑流。它们共享连接级流控和 TCP 带宽，拥塞时会相互影响。设计依据见 [RFC 9113 第 5.2 节](https://www.rfc-editor.org/rfc/rfc9113.html#section-5.2)。

1. **控制与状态流（`ControlStream`）**：优先处理注册、配置及回执、租约更新和释放、健康状态。握手成功后再启动数据流。
2. **指标流（`TelemetryStream`）**：Hub 通过 `supports_realtime_metrics` 声明支持实时监控帧。额外样本通过 `TelemetryFrame.realtime` 发送，无序号、无 ACK、无补传，拥塞时允许丢弃。常规监控样本和已授权的 eBPF 流量增量合批后进入有界内存缓冲，按序发送。缓冲保留期间至少一次投递，Hub 幂等处理。溢出时显式报告缺口，进程重启不恢复内存数据。详见第 6.4、7.1 节。
3. **实时连接流（`FlowStream`）**：仅在本地允许且对应连接明细订阅有效时发送快照和随附的 TCP 状态、终端活跃连接数等按需结果。跳过合批器和断网缓冲。Agent、Hub 和每个 WebSocket 订阅者各自只保留最新待发快照，过时快照直接替换，永不落盘。
4. **逐核 CPU 流（`CpuDetailStream`）**：仅在当前控制连接上的 `sys` 明细租约有效期间发送。发送端只保留最新待发快照。Hub 以节点为单位共享有界短期实时图表缓存，计入全局实时内存预算，最后一个订阅释放时清除。
5. **服务管理流（`SystemdStream`）**：双方握手同意后由 Agent 发起，复用身份和当前连接绑定。独立处理服务枚举、启停、按游标查询及跟随服务日志。双方协商 `supports_system_logs` 后，复用同一流按需查询和跟随精选系统日志。请求和响应不参与监控补传。
6. **DHCP 查询流（`DhcpStream`）** 在当前连接上按请求 ID 返回 dnsmasq 的 IPv4 租约快照。Agent 按本机独立授权读取指定文件，省略路径时在[固定的本机路径](reference/agent-config.md#在-hub-查看-ipv4-租约)中自动查找，无需启用 eBPF。查询不改变采集周期，租约快照不写入指标、历史库或补传队列。

7. **进程查询流（`ProcessStream`）**：双方协商后在当前连接按请求 ID 交换类型化查询和有界快照。仅页面可见且有需求时拉取。Hub 合并并发同类读取，Agent 在最短间隔内复用快照，停止请求即停止扫描，闲置 15 秒释放基线和缓存。单次扫描最多遍历 8192 项或 200 毫秒，返回最多 2000 行和 512 KiB。只在浏览器为选中实例保留最多 5 分钟、300 点的曲线。普通和实时档均不进入指标流、历史或补传。独立的 Agent 自诊断仅访问自身和内存中的调度及传输统计，无需全表授权。精查单独授权，每 30 秒最多一次。
   单实例资源和线程查询复核 PID、启动计数和当前连接，进程退出或复用后拒绝返回旧身份的数据。Agent 每连接最多保留八个目标的计数基线。线程最多读取 128 项，内存和描述符精查由本机独立授权，同类操作跨连接冷却 30 秒，描述符分类最多统计 256 项。Hub 校验响应身份和字段。页面最多并列观察三个进程，曲线只保留在当前页面内存。

   进程操作须由 Agent 本机授权，默认关闭。Hub 核对 Web 会话、CSRF 和节点连接后转发一次性确认。Agent 拒绝跨 UID 与受保护目标，使用 pidfd 固定确认的进程实例。在本机白名单内仅可发送 TERM、KILL、STOP 或 CONT。确认与观察句柄均按连接与 Web 会话隔离，有界缓存且限时释放。操作结果未知时只观察状态。审计独立于监控历史。

8. **远程终端流（`TerminalStream`）** 双方协商 `supports_terminal` 后由 Agent 建立。每条流只承载一个 SSH 会话，Hub 通过独立 WebSocket 接收交互输入，按节点配置校验 SSH 主机指纹和固定账号。Agent 仅在 SSH 握手开始时接通本机指定的回环 SSH 端口，不派生 Shell。队列有界，按序传输，断线不重放。

9. **持久 Shell 流（`ShellStream`）** 双方协商 `supports_shell` 后，每条流服务一个 Zellij 客户端。Hub 校验 Web 会话、Origin、CSRF 和节点授权。节点 systemd 按需启动 `pilotd-shell`，以本机固定账号分配 PTY。所有登录者共享该节点的 `pilotd` 会话，断开时分离，确认结束后删除。禁止下发用户、命令或服务路径。

10. **监听端口查询流（`PortsStream`）** 双方协商 `supports_ports` 后在当前连接按请求 ID 交换快照。Hub 合并并发读取，最后一个请求结束即释放结果。Agent 只保留限频时刻，端口明细不进入遥测、补传、状态文件、日志、SQLite 或浏览器持久存储。

11. **硬件资产查询流（`HardwareAssetsStream`）** 在双方协商 `supports_hardware_assets` 后，使用当前控制连接的身份按请求 ID 读取有界的设备清单。基础信息和设备标识由本机分别授权。并发查询共享一次读取，完成后释放快照。

12. **软件包流（`PackagesStream`）** 双方协商 `supports_packages` 后，按请求 ID 交换有界查询和任务操作。节点串行处理检查和变更，确认绑定原会话及连接。任务不进入遥测、补传或 Hub 历史。切页或隐藏后停止轮询。

13. **dae 透明代理查询流（`DaeStream`）** 双方协商 `supports_dae` 后，Agent 使用当前连接的身份响应固定视图查询。运行概览与本机额外授权的连接、DNS、诊断快照只在内存中传递。组与节点历史另走常规指标流。

14. **防火墙流（`FirewallStream`）** 双方协商 `supports_firewall` 后在当前连接上交换快照及结构化管理请求。Hub 校验会话及写请求的 CSRF。试应用与确认分两步，凭据绑定会话和节点连接。规则快照不进入历史，写请求不重放。NAT 映射复用 `FlowStream`。

每条流独立限制排队字节数。应用层优先调度控制消息，限制连接快照的帧大小和发送频率。若弱网压测发现快照持续影响控制延迟，再评估拆分 TCP 连接。

---

## 4. 通信协议设计

### 4.1 Agent ↔ Hub：gRPC（`tonic` + `pilotd.v1`）

使用 `tonic`（HTTP/2，直连 h2c 或通过 HTTPS 反向代理）与 `prost` 编译 `pilotd.v1` 协议，开启 HTTP/2 Keepalive（如每 20 秒探测、45 秒超时）以快速感知跨公网半开连接。

```protobuf
service PilotdService {
  rpc ControlStream(stream AgentControl) returns (stream HubControl);
  rpc TelemetryStream(stream TelemetryFrame) returns (stream MetricAck);
  rpc FlowStream(stream FlowSnapshot) returns (FlowStreamAck);
  rpc CpuDetailStream(stream CpuDetailSnapshot) returns (CpuDetailStreamAck);
  rpc UsersStream(stream UsersResponse) returns (stream UsersRequest);
  rpc HardwareAssetsStream(stream HardwareAssetsResponse) returns (stream HardwareAssetsRequest);
  rpc PackagesStream(stream PackagesResponse) returns (stream PackagesRequest);
  rpc FirewallStream(stream FirewallResponse) returns (stream FirewallRequest);
  rpc DaeStream(stream DaeResponse) returns (stream DaeRequest);
  rpc PortsStream(stream PortsResponse) returns (stream PortsRequest);
  rpc DiskStream(stream DiskResponse) returns (stream DiskRequest);
  rpc ProcessStream(stream ProcessResponse) returns (stream ProcessRequest);
  rpc DhcpStream(stream DhcpResponse) returns (stream DhcpRequest);
  rpc TerminalStream(stream SshFrame) returns (stream SshFrame);
  rpc ShellStream(stream ShellFrame) returns (stream ShellFrame);
  rpc SystemdStream(stream SystemdResponse) returns (stream SystemdRequest);
}

// 摘录。省略控制、快照和样本等业务消息的定义。
message TelemetryFrame {
  bytes session_id = 1;
  oneof body {
    MetricBatchFrame batch = 2;
    SequenceGap gap = 3;
    MetricBatch realtime = 5;
  }
  reserved 4;
}

message MetricBatchFrame {
  uint64 seq = 1;
  MetricBatch batch = 2;
}

message SequenceGap {
  uint64 first_seq = 1;
  uint64 last_seq = 2; // 闭区间
}

message MetricAck {
  bytes session_id = 1;
  uint64 acked_seq = 2;
}
```

`HelloReq` 携带节点 ID、进程会话 ID、协议版本、能力、配置版本、最近分配的序号、本地保留的序号范围及可用在途窗口。`HelloAck` 返回已提交进度、协商后的窗口及本次连接标识。后续数据流通过 Metadata 绑定该连接标识，每条 RPC 单独验证 Token 与节点身份。快照流只在结束时返回结果，逐核 CPU 快照不参与累计 `MetricAck`。

Agent 声明独立的 `sys` 明细能力，Hub 只向支持该能力的节点发出 `sys` 明细租约。逐核快照携带采集时间和当前租约标识，Hub 同时校验当前连接、有效需求、快照年龄及顺序，丢弃旧租约、旧连接和过期帧。能力或 RPC 不匹配时继续提供整机指标，并报告逐核明细不可用。新 Hub 在实时发布和持久化前过滤旧 Agent 随普通批次发送的逐核样本，包括过滤后为空的批次，按正常事务流程推进序号和 ACK。

`ConfigPush` 使用单调版本号及完整配置。Agent 校验本地策略，原子保存并应用后才返回成功的 `ConfigAck`，失败时保留上一有效版本并回报原因。重复版本幂等应答，旧版本拒绝。`NodeStatusReport` 报告生效版本、模块状态、缓冲占用和丢弃统计。

#### 编码与带宽优化约定

* 高频网络地址字段（IPv4、IPv6、MAC、WireGuard 公钥）统一采用紧凑原始 `bytes`（4 / 16 / 6 / 32 字节），避免字符串序列化带来的体积膨胀。
* 路由表与邻居表每 `topology_every_n` 个采集周期附带在 `NetIfMetrics` 中，其他推送只含接口速率与状态增量。
* 丢包率采用百万分比整数 `loss_ppm`，温度采用毫摄氏度 `temp_millicelsius`，避免浮点精度误差。
* 协议独立表达 Conntrack 容量和异常、按需连接状态及 eBPF 流量。流量样本携带来源、观测点、方向、字节口径、覆盖区间和质量状态。状态报告区分未授权、不支持、权限不足、采集失败和覆盖不完整。快照分别报告显示条目截断、过滤范围与聚合覆盖状态。
* `pilotd.v1` 定义具体的监控及服务管理消息，不提供通用命令 RPC。启停和日志读取各有独立本地白名单。Hub 审计启停元数据，禁止记录日志正文。已删除字段保留原编号。

### 4.2 Web ↔ Hub：Axum REST + 监控及终端 WebSocket

前端与 Hub 之间保持标准的 JSON REST + WebSocket 交互，兼顾浏览器原生兼容性、DevTools 排障体验与单连接双向订阅能力：

* **REST API**：承载登录登出、历史和汇总查询、采集配置、节点 Token 签发与吊销。历史查询接受 `start_ms`、`end_ms`、`max_points`，Hub 按时间跨度、保留期及点数预算选择粒度，必要时再合并时间桶，返回实际粒度、覆盖范围与缺口。限制查询跨度、序列数和返回点数。
* **单路监控 WebSocket**：客户端声明节点、可见模块、明细需求和过滤条件。Hub 按第 6.3 节合并订阅，推送带采集时间和状态的增量。首次订阅或重连先取最新快照，再接收更新。前端按时间去重，图表直接调用 `uPlot.setData`。
* **逐核明细**：仅实时分核心视图请求 `sys` 的 `include_details` 并接收逐核快照。切换为整机或历史、切换节点或页面、浏览器隐藏、断开及租约到期时释放需求和相应本地缓存。历史接口排除已有逐核序列，原有记录按保留规则过期。
* **慢客户端**：每个客户端限制待发字节数，指标按序列合并最新值，连接表只留最新快照。持续超限则断开连接并释放订阅。
* **前后端类型同步**。Hub 的 `api/` 维护 Web DTO，使用 `ts-rs` 生成 TypeScript 类型到 `web/src/generated/`。生成文件纳入 Git，类型变更只通过修改 DTO 和重新生成完成。CI 检查生成结果与版本库是否一致。浏览器使用这些类型通过 REST 和 WebSocket 访问 Hub，无需 gRPC-Web。

---

## 5. 安全、认证与权限模型

| 安全域 | 认证与隔离方案 | 关键实现约束 |
| :--- | :--- | :--- |
| **Agent → Hub** | 每节点独立 Bearer Token | 明文直连限可信网络。经 HTTPS 代理时 Agent 校验证书链与服务名，禁止自动降级。Token 使用高熵随机值，仅签发时显示，Hub 保存 SHA-256 摘要并绑定节点。轮换可短期并存，吊销时拒绝新请求并关闭相关存量流。 |
| **Web → Hub** | 单用户，密码固定为 `1`，直接监听 `0.0.0.0` | 不强制改密，不显示改密提醒。登录限速，成功后设置 `HttpOnly`、`SameSite=Strict` 会话 Cookie。HTTPS 代理入口设置 `auth.public_https = true`，添加 `Secure` 并按 HTTPS 校验 Origin。服务端管理会话有效期，登出或过期时断开关联 WebSocket 并释放租约。 |
| **Agent 系统权限** | 专用非 root 账号，Arch 包默认提供监测能力集 | 本机管理员控制能力集、可用模块、探测目标和资源上限。Hub 无权扩大授权范围。 |

**管理面暴露范围**：`0.0.0.0` 覆盖所有 IPv4 接口。凡能访问 Web 入口的人都可使用固定密码 `1` 查看敏感数据、修改采集配置、签发或吊销节点 Token。TLS 和登录限速无法阻止知晓密码的人登录。建议通过主机防火墙或网络访问控制限定可信来源。同一端口向远端 Agent 放行时，Web 入口也可能对该来源开放。需要分别限制访问时，可在支持协议分流的代理上按路径实施访问控制，并限制绕过代理的直连。

Web 写操作校验会话与 CSRF 令牌。WebSocket 握手校验会话及受信 Origin，处理订阅时验证节点范围和参数上限。日志不记录凭据、原始连接快照或完整 DNS 报文。参考 [OWASP WebSocket 安全指南](https://cheatsheetseries.owasp.org/cheatsheets/WebSocket_Security_Cheat_Sheet.html)。

### 5.1 本地授权与 systemd 权限

在 sys 模块中周期发现已安装和已加载的系统服务。Agent 本机用完整服务名或通配符排除的服务不参与采集，不出现在登录用户的服务列表中，也不允许直接操作。Agent 按 [systemd 配置](reference/agent-config.md) 独立核验规范服务名、启停与日志白名单。固定密码适用于所有操作，管理入口须限制在可信网络。通过 libsystemd 访问系统总线与 journal，阻塞工作并发有界。启停按 systemd 作业结果确认，失联或超时不重放。日志正文只按需经过内存，禁止进入 SQLite、离线缓冲、运行日志及浏览器持久存储。

基础服务模板清空 Capabilities，Arch 包通过 `10-monitoring.conf` 默认授予下列能力，跨用户 procfs 读取用到 `CAP_SYS_PTRACE` 与 `CAP_DAC_READ_SEARCH`。收紧权限见[部署说明](guide/deployment.md)，Conntrack 仅提供实际可读取的低频指标。`router` 按需增加 `CAP_NET_ADMIN`，原始 ICMP 套接字另需 `CAP_NET_RAW`。`router-ebpf` 按挂载方式补充 `CAP_BPF` 和 `CAP_PERFMON`。TC、cgroup、域名分析及连接明细分别受本地策略限制。域名分析还依赖已授权且可用的观测点。授权撤销后停止对应采集或挂载并释放本实例资源。以下为启用全部增强能力时的示例，配额需在目标硬件上验证。

```ini
[Service]
User=pilotd-agent
Group=pilotd-agent
AmbientCapabilities=CAP_NET_ADMIN CAP_BPF CAP_PERFMON CAP_NET_RAW CAP_SYS_PTRACE CAP_DAC_READ_SEARCH
CapabilityBoundingSet=CAP_NET_ADMIN CAP_BPF CAP_PERFMON CAP_NET_RAW CAP_SYS_PTRACE CAP_DAC_READ_SEARCH
NoNewPrivileges=yes
MemoryMax=64M
CPUQuota=10%
```

以下示例在 `agent.toml` 中显式关闭 eBPF、域名分析和连接明细。省略这些开关时均允许监测。探测目标需匹配本地允许的协议、地址和端口，域名解析后的地址也要重新校验。Hub 下发值一律受本地限制，拒绝或钳制后回报实际生效值。

```toml
[policy]
allow_ebpf_tc = false
allow_ebpf_cgroup = false
allow_conntrack_details = false
allow_domain_tracking = false
probe_targets = []

[limits]
min_interval_ms = 1000
max_boost_ttl_secs = 60
max_flow_entries = 2000
```

---

## 6. `pilotd-agent` 内部架构

### 6.1 统一 `Collector` Trait 与自动降级

所有监控能力统一实现 `Collector` Trait（`meta`、`init`、`reconfigure`、`collect`、`shutdown`）：

* **权限与内核前置探测**：调度器核对模块声明与实际持有的 Capabilities，再由 `init(&InitContext)` 检查各数据源和挂载方式的内核能力，例如 ctnetlink、BTF 及目标 cgroup。分别上报各项能力，单个接口缺失时保留可用指标。
* **非阻断降级**：任意模块缺失权限或内核不支持时，自动标记为 `MODULE_STATE_UNSUPPORTED` 或 `MODULE_STATE_DEGRADED` 并随 `HelloReq` 上报给 Hub，绝不阻断进程启动，使同一套二进制无缝适配软路由与极简虚拟机。
* **硬件保护下限**：每个模块在元信息中声明 `min_interval`，调度器强制钳制所有静态配置和实时监控租约，防止误配导致高频刷内核。

### 6.2 采集模块

| 模块 | 数据源与权限 | 输出及降级行为 |
| :--- | :--- | :--- |
| `sys` | 普通用户读取 `/proc/stat`、`/proc/softirqs`、`/proc/meminfo`、`/proc/loadavg`、`/proc/pressure`、`/sys/block`、hwmon 和 systemd D-Bus | 常规指标包含整机 CPU、SoftIRQ、IOwait、`NET_RX` / `NET_TX` 汇总、内存与 Swap、[物理内存分层及参考指标](reference/api-and-protocol.md#内存序列)、负载、[磁盘 I/O](guide/disk-io.md)、[资源压力 PSI](guide/psi.md)、[硬件健康](guide/hardware.md)（温度、风扇、阈值和驱动告警）、服务状态和重启次数。逐核 CPU 指标只用于按需实时快照。 |
| `net_if` | 基础 Netlink 和 sysfs 无额外权限，WireGuard 等按需授予 `CAP_NET_ADMIN` | 吞吐、PPS、丢包、错包。增强项含 PPPoE 在线时长、VLAN、WireGuard Peer 握手与流量、路由及邻居表。仅输出公钥和必要统计。 |
| `conntrack` | 容量读 `nf_conntrack_count` / `nf_conntrack_max`。异常走 ctnetlink 每 CPU 统计，连接明细另需本地授权 | 常规监控提供数量、容量、使用率、插入失败和丢弃。TCP 状态、连接快照和 NAT 映射仅在获准订阅期间提供。 |
| `lan_clients` | eBPF TC、邻居表及可选的本地授权 DHCP 租约。获准连接明细可提供按需连接数 | 关联采集时刻的 IP、MAC 和租约身份，提供上下行流量和订阅范围内的终端活跃连接数。未能识别身份时保留未知项。 |
| `dae` | 默认以回环 HTTP GET 自动发现[原生 API](guide/dae.md)，不可读时按本机授权核对标准 PID 文件和进程状态 | 常规轮询读取运行概览，复用上游探测。节点延迟、采样可用率、出站速率写入常规时间桶。选路变化与指标同事务记录，保留 30 天，每主机上限 2 万条。实时页面独立按需查询。 |
| `probe` | 异步 Socket，原始 ICMP 需 `CAP_NET_RAW`，TCP/DNS 无需额外能力 | 对本地允许的目标执行有并发和超时限制的探测。输出 RTT、抖动、发送数、丢失数及 DNS 耗时。 |
| `ebpf_net` | 纯 Rust Aya，TC 观测终端和策略流量，`cgroup_skb` 观测本机服务。权限见第 5 节 | 按观测点、方向、终端 IP、可确认的策略标记或 cgroup 计量。报告 Map 使用率、淘汰、缺口和覆盖状态。使用事件通道时另报 `kernel_ring_drops`。 |

**按需用户与登录快照**。Agent 默认开启 `policy.allow_users_query`。双方协商 `supports_users` 后，Hub 通过当前连接的 `UsersStream` 请求单个视图。Agent 从固定的本地账户和登录记录、logind 系统总线或已授权的 journal 中提取展示字段，按请求限制并发、扫描量和回包大小。没有定时采集、遥测、补传或明细落库。来源、覆盖和限制见[用户与登录](guide/web-console.md#用户与登录)。

**按需监听端口快照**。Agent 仅在本机 `policy.allow_ports_query` 允许时，通过 [SOCK_DIAG](https://man7.org/linux/man-pages/man7/sock_diag.7.html) 读取当前网络命名空间内的 TCP 监听和无对端 UDP 绑定。按协议、地址、端口、绑定接口聚合，仅在进程和描述符查看均获准时将套接字 inode 与 [进程描述符](https://man7.org/linux/man-pages/man5/proc_pid_fd.5.html) 匹配，复核服务排除规则。分别报告端口和归属的覆盖情况。浏览器仅比较同一连接的相邻完整快照，进程跳转复用进程实例标识，所有控制仍通过原有管理入口。

**按需硬件资产**。Agent 按[本机策略](reference/agent-config.md)读取 procfs、sysfs、udev 数据及只读网卡驱动信息。内存条优先使用 udev，在缺少记录或槽数不足时尝试 SMBIOS Type 17。无权读取时保留已知信息。清单不参与常规采样、实时租约、遥测、落盘或补传。

**按需磁盘快照**。双方在 Hello 中协商 `supports_disk`，Agent 仅在本机 `policy.allow_disk_query` 允许时响应当前连接上的请求。直接读取 sysfs 块设备关系、主机挂载表及 Btrfs 成员和 qgroup 信息，通过校验挂载身份后的文件描述符读取容量。主机挂载表不可读时改用 Agent 视图并标记覆盖不完整。一个文件系统只报告一份容量，已挂载的 Btrfs 子卷按文件系统和子卷 ID 区分。查询有并发、时限及响应大小限制，结果不进入遥测、补传或持久化流程。

**CPU 与软中断**。常规监控只解析 `/proc/stat` 的整机 CPU 行，遍历 `/proc/softirqs` 的 `NET_RX` 和 `NET_TX` 行时只计算整机汇总，不分配逐核样本或保留逐核基线。明细租约开始时才建立逐核基线，结束时清除基线。CPU 新增、移除或计数回退时，仅连续且有效的计数区间参与对应核心速率计算。SoftIRQ 时间占比依据 CPU 时间差，`NET_RX` / `NET_TX` 报告次数每秒。

**Conntrack**。常规监控只读 sysctl 和 ctnetlink 每 CPU 统计（`IPCTNL_MSG_CT_GET_STATS_CPU`），区分 `insert_failed`、`drop` 和 `early_drop`，处理计数回退和字段缺失。获准订阅期间可执行限频、有超时和并发限制的 ctnetlink 读取。默认最多展示 2000 条且编码后不超过 512 KiB。TCP 状态分布可在同一次受限遍历中聚合，超时、读中断或达到扫描上限时标记覆盖不完整。终端活跃连接数由获准快照按原始和回复方向元组去重后统计，标注过滤范围及截断状态。最后一个订阅结束后停止扫描，丢弃在途结果并释放各端待发快照。冻结的浏览器视图按第 8.3 节处理。采集不依赖长期事件缓存、周期性全表校准或 `nf_conntrack_acct`。字段依据见 [Linux Conntrack](https://docs.kernel.org/networking/nf_conntrack-sysctl.html)。

**终端与策略计量**。通过 LAN 侧经验证的 TC 观测点计量受监控方向，按观测时刻和网络范围关联邻居及授权租约。IPv6 临时地址、DHCP 重分配和未知身份分别验证，旧流量保留当时的身份。需明确 LAN/WAN 入口与出口的方向、IPv4 NAT 前后地址、IPv6 和数据包 `fwmark` 可见性。数据包标记与 Conntrack mark 含义独立。仅在观测范围内证据充分时提供策略计量或终端与策略联合归属，证据不足归入 `unknown`。报告观测点的实际字节口径与 VLAN、PPPoE、隧道封装影响。禁止重复累计同一流量在不同设备、方向或 cgroup 与 TC 的重叠观测。软硬件卸载造成部分绕过时报告实际覆盖或明确覆盖未知。流量计量不可用时展示相应状态，无 Conntrack 字节估算回退。

**域名归属**。在本地单独授权后从可用观测点使用可见的 DNS 应答和 TLS ClientHello。证据按节点、客户端或适用网络范围及观测点隔离，保留来源、观测时间和有效期。共享 IP、过期映射、加密 DNS、[TLS ECH](https://www.rfc-editor.org/rfc/rfc9849.html)、QUIC 或代理复用导致证据不足时归入 `unknown`。已识别的长尾域名合并为 `other`。以同一观测点和时间段的已观测字节为分母，归属覆盖率与计量覆盖状态分别报告。分母为零时显示无数据。周期 Top-N 合并后的长期排行标为估算。

Per-CPU Map 使用单调累计值，由用户态读取后计算差值。显式限制条目数和内存，按可能的 CPU 数量核算开销。发生 Map 重建、键淘汰、计数回退或 Agent 重启时重建基线并上报缺口。不得以分开的读取和清零操作实现增量统计。异常退出后只清理本实例拥有的资源，保留其他程序的挂载。

**终端与对端**。Agent 通过本地策略 `allow_lan_peers` 控制对端统计，要求 `ebpf_net` 的 TC 与 `lan_clients` 均启用。每次 TC 读取使用单调时钟计算覆盖时长。按 LAN 观测点、终端 IP、当时的 MAC 和对端 IP 合并不同协议、端口与标记的增量，随 `MetricBatch.peer_windows` 上报。空闲窗口也上报，分片共享同一个时间区间。可选的 `LanPeerDelta.paths` 记录 LAN 增量中可归属到转发接口或本机地址的部分，实时查询按方向取差得到未归属量。接口维度不写入历史表。该独立字段不生成普通指标序列，不叠加到终端或域名总量。详见[对端统计口径](guide/ebpf-and-routing.md#终端与对端通信)。

### 6.3 常规监控与实时监控

每个模块使用一个采集任务，常规监控默认每 30 秒采集一次。Web 可见图表按需申请实时监控，默认每秒采集一次。两者都可按模块覆盖。调度器通过 `tokio::sync::watch` 发布常规周期、当前周期和明细开关。阻塞采集进入有界阻塞任务池，同一模块不并发采集，错过的周期不集中补跑。

阻塞采集超时后，调度器丢弃迟到结果，等本次调用结束再派发下一次采集。停采后再启用时，CPU、软中断和网络计数器重新建立基线。主动探测按目标分批异步执行，每次请求单独计时，整轮不受阻塞采集超时限制。更换目标、禁用模块或退出时取消旧一轮探测，已进入系统解析器的调用继续占用并发名额直至返回。

实时监控期间，Agent 按常规监控的时间点生成历史样本。内存、温度等瞬时值取常规采集时刻的读数。磁盘平均等待按操作次数加权，CPU 按有效覆盖时长加权，流量和错误计数累计增量，速率按增量与有效时长重算。常规采集与实时采集重合时只读取一次，图表保留短区间读数。逐核 CPU 和连接明细仍只在内存中展示。

| 可见内容 | 订阅范围 | 默认周期 |
| :--- | :--- | :--- |
| 无订阅 | 常规监控，涵盖本机允许且已启用的模块 | 30 秒 |
| 多节点总览 | 趋势节点的 `sys`、`net_if` | 1 秒 |
| 节点实时详情，默认整机 | `sys`、`net_if` 和已启用的 `probe`，无逐核明细 | 1 秒 |
| 节点实时详情，用户选择分核心 | `sys` 的 `include_details = true`，可见网络图仍按需订阅 `net_if` | 1 秒 |
| 内网设备 | `ebpf_net`、`lan_clients` | 1 秒 |
| 实时连接 | 获准的 `conntrack` 明细，`include_details = true` | 明细 1 秒，基础统计最短 5 秒 |
| 域名流量 | `ebpf_net`、`domain_attr` | 分别为 1 秒、3 秒（模块下限） |
| 仅查询历史 | 不申请实时监控订阅 | 保持常规监控 |

1. Hub 根据可见区域维护每个订阅者的需求。`BoostLease` 包含 `lease_id`、`module_id`、`interval_ms`、`ttl_ms`、`include_details`。隐藏、切页、暂停或关闭时撤销对应需求。暂停时由浏览器冻结现有表格。
2. 每模块取常规监控周期和各有效租约中的最短周期，实时请求以模块的实时监控周期为下限，再受模块和本地最小周期约束。Hub 将同一节点同一模块的明细需求合并。任一获准订阅仍需要明细时保留对应租约。`sys` 明细和 `conntrack` 明细分别判断能力、租约及本地限制。`sys` 明细无需 Conntrack 授权。已授权且启用的 eBPF 挂载持续计量，用户态按当前采集周期读取 Map。租约不能启用已禁用模块或扩大本地授权。
3. 默认租约 15 秒，每 10 秒续期，最长 60 秒且受本地上限约束。Agent 用单调时钟计算到期时刻。显式释放立即生效，续期中断后到期清理，控制流断开时立即清除该连接全部租约。
4. Worker 用单调时钟独立跟踪常规监控的下次采集时间。订阅、续期和释放均不重置该时间。两个采集时刻过近时优先满足常规监控，并遵守最短周期。退出时用 `CancellationToken` 取消任务，在超时内等待 `shutdown()` 完成。

### 6.4 合批、断网缓冲与限速补传

实时监控的额外样本按编码字节上限合批，优先发送对端窗口。每个模块最多暂存一次采集结果，拥塞时跳过后续实时样本，断开连接时清空。

以下路径只接收可持久化指标。逐核数据沿独立快照流发送，租约或控制连接结束时丢弃待发结果。恢复连接后须收到新租约并建立新基线。

* **`BatchAggregator`**：空闲时挂起，收到首条样本才启动刷新计时。时间、条数或编码字节数先达到阈值即刷出。大型拓扑按条目拆分，不能拆分的超限样本在分配批次序号前丢弃并计数。Hub 离线期间，已授权的 eBPF 流量继续计量并通过同一有界缓冲和缺口机制上报。
* **`TelemetryRingBuffer`**：批次按序编码为 Protobuf `Bytes`，单个 `VecDeque` 保存待发和在途数据。按实际编码长度和条目数双重限额，队列元数据、编码临时空间及传输副本另计入进程预算。断网和退避时持续接收采集结果。容量不足时淘汰最旧批次，含尚未确认的在途批次，按第 7.1 节登记缺口。
* **`GrpcTransportRunner`**：按序发送，重连时重置在途游标，先同步已提交进度，再处理缺口和未确认批次。补传同时受批速率、批次数及字节窗口限制。合批入口为新采集保留容量，队列满时限量丢弃并报告。恢复期间展示积压和数据年龄，不把旧值标成实时值。

| 参数 | 初始值 | 约束 |
| :--- | :--- | :--- |
| `flush_window` | 300 ms | 从首条样本开始计时 |
| `max_samples_per_batch` / `max_batch_bytes` | 16 条 / 32 KiB | 含批次编码开销 |
| `ring_buffer_bytes` / `max_buffered_batches` | 4 MiB / 4096 批 | 字节下限 64 KiB，按需分配 |
| `max_in_flight_batches` / `max_in_flight_bytes` | 32 批 / 1 MiB | 有效字节窗口不超过缓冲容量，至少容纳一批 |
| `backfill_max_batches_per_sec` | 20 批/秒 | 限速上限，实际吞吐受提交周期和网络制约 |
| `http2_keep_alive_interval` / `timeout` | 20 秒 / 45 秒 | 与 Hub 和代理保活策略协调 |
| `reconnect_backoff` | 1–30 秒 | 指数退避加随机抖动 |

---

## 7. `pilotd-hub` 接收、存储与降采样

### 7.1 幂等接收与 `MetricAck`

Hub 的 `grpc/` 接入 Agent 数据流，调用 `auth/` 校验身份，并将合法批次交给 `ingest/`。`ingest/` 处理顺序、重复批次和缺口，等待 `storage/` 的事务提交结果，再由 gRPC 数据流返回 ACK。`realtime/` 管理实时缓存、订阅与租约，由 `api/` 的 WebSocket 入口订阅并推送更新。

**身份与顺序**。Agent 每次进程启动生成随机 `session_id`，序号从 1 开始，网络重连沿用会话和序号。每个节点同时只接受一个生效连接标识。新连接接管时隔离旧流，串行结清或回滚旧连接待提交事务后再返回握手进度。按 `(node_id, session_id, seq)` 识别批次，不跨进程会话复用确认进度。新进程出现时标注会话边界，旧进程未提交的内存数据可能丢失。

Hub 按节点、进程会话和快照序号拼合拓扑，只展示完整快照。同一进程重连后可以续传。待拼合的分片占用实时缓存预算。空间不足时优先回收 15 分钟未收到后续分片的记录。若同一节点的新旧快照无法同时容纳，Hub 可先释放旧快照，直到新快照拼合完成再展示。

**累计确认**。Hub 按会话维护持久化的 `acked_seq` 和内存中的连续待提交进度。初值为 0。确认表示该序号及之前的批次均已完成处理。有效样本写入聚合表，过期或异常样本记录丢弃原因，无法恢复的批次登记为缺口。

1. 对已提交的重传回复当前 ACK。已在待提交队列中的重复帧不再聚合或广播，也不提前确认。普通批次只接受下一个连续序号。遇到未声明的跳号时要求重新握手，禁止自动跳过。
2. Agent 合并被淘汰的连续前缀，保留一个未确认的 `SequenceGap`，直到 ACK 覆盖它。缺口消息不占普通批次窗口。若淘汰涉及在途帧，重建传输会话连接并同步 Hub 进度，进程 `session_id` 不变。先剔除已提交部分，再声明实际缺失区间，后续批次按序排在缺口之后。
3. Hub 只接受从下一待处理序号开始、范围合法的缺口。重发时忽略已处理前缀。将缺口区间、聚合更新和确认进度在同一 SQLite 事务内提交，成功后才回复累计 ACK。失败时回滚待提交状态，断开数据流以便重放。
4. 实时快照允许提交前展示，标明暂存状态。按序列和采集时间去重，旧样本只修正历史，不覆盖更新的实时值。事务失败时回退到最后已提交的快照或显示无数据，并报告写入异常。

例如 Hub 已确认 100，Agent 淘汰 101–200 后，先声明缺口 101–200，再发送 201。若重连时 Hub 实际已提交到 120，则只声明 121–200。缺口与实收数据分别统计。

### 7.2 存储分层与提交策略

SQLite 使用 WAL 和 `synchronous=NORMAL`，由单写任务批量提交。ACK 表示 SQLite 事务已提交，可应对应用进程崩溃。掉电或系统崩溃仍可能回滚最近的提交，导致已确认数据丢失。重连发现 Hub 进度回退时，Agent 对无法重发的前缀声明缺口并告警。需要更高掉电持久性时可选 `FULL`。参见 [SQLite synchronous](https://sqlite.org/pragma.html#pragma_synchronous)。

正常负载下默认每 5 秒提交一次，`storage.commit_interval_ms` 可配置至 10000 毫秒。待写字节达到阈值、窗口接近耗尽或补传积压时提前提交。按节点和全局待写量设上限，跨节点公平调度。任一节点的待确认批次数或字节数达到协商窗口的 75%，或首批补传数据等待满 1 秒时提前提交。验收测量恢复耗时、确认延迟及额外写入量。提交周期和 30 秒统计桶边界独立。

| 数据 | 介质 | 粒度 | 保留 |
| :--- | :--- | :--- | :--- |
| 实时指标 | Hub 有界内存环 | 实际采样点，最快默认 1 秒 | 最长 15 分钟 |
| 逐核 CPU 明细 | Hub 有界内存 | 按有效租约的实时采样点 | 受全局内存预算和有效订阅约束，末订阅释放即清空 |
| 连接明细 | Hub 内存 | 每个订阅节点一份最新快照 | 最后一个订阅结束后释放，永不落盘 |
| 近期趋势 | SQLite `metrics_10s`（保留原表名） | 30 秒 | 24 小时 |
| 中期趋势 | SQLite `metrics_5m` | 5 分钟 | 30 天 |
| 长期趋势 | SQLite `metrics_1h` | 1 小时 | 365 天 |
| 终端与对端 | SQLite `lan_peer_keys`、`lan_peer_buckets`、`lan_peer_coverage` | 1 分钟和 1 小时，双向增量、峰值和按接口共享的有效时长 | 分别为 24 小时和 30 天 |
| 终端与域名 | SQLite `lan_client_hourly`、`domain_hourly` | 以 eBPF 增量按节点、观测点、方向、终端或域名及可确认的策略标记汇总 | 30 天，按节点限制维度基数 |

三层趋势表共享 `metric_series` 字典，以 `(node_id, metric_id, labels_json)` 唯一分配整数 `series_id`。标签沿用规范化编码。各指标表使用 `WITHOUT ROWID` 和 `PRIMARY KEY (bucket_start_ms, series_id)`，配套 `(series_id, bucket_start_ms)` 查询索引；待重算记录也引用整数序列。批量解析字典并限制缓存容量，事务失败后不可复用未提交映射。禁止在每层重复保存指标名称和标签，增加索引须以实际查询计划和写入预算验证。

Hub 启动时读取 `storage.retention_10s_hours`、`storage.retention_5m_days`、`storage.retention_1h_days`，按表中默认值补齐缺项。配置值须为正数，转换成相同单位后严格递增且可安全表示。查询选层、迟到修正与后台分批清理共用生效值，重启后更新。后台清理按主键限制每次删除量，为待重算桶和保留边界所在的上层桶保留完整下层数据，并持久记录已完成清理的边界。延长保留期后，已经清理下层数据的桶保留原聚合结果。确认序列在三层指标及待重算记录中均无引用后才回收字典行。终端和域名小时归档固定 30 天。

### 7.3 样本与聚合规则

每条样本包含 UTC 采集时间 `collected_at_ms`、指标 ID、单位、维度、值和质量状态。区间量附带由单调时钟测得的覆盖时长。序列按节点、指标和维度组合识别。统一用 UTC 对齐的左闭右开时间桶，展示层转换时区。批次发送和接收时间不参与分桶。

| 类型 | 示例 | 保存与合并方式 |
| :--- | :--- | :--- |
| 瞬时值 | CPU、内存、温度 | 保存 `min`、`max`、`count`、`weighted_sum` 和 `covered_duration_ms`，合并后按覆盖时长求均值 |
| 累计计数器 | 网卡字节、包数 | 连续读数作差并累加增量。首读、设备更换或计数回退时重建基线，未知区间不计零 |
| 速率 | 吞吐、PPS | 优先由总增量和有效时长换算，同时保留采样峰值 |
| 比例 | 丢包率 | 汇总发送数和丢失数后重算 `loss_ppm`，分母为零时无数据 |
| 状态 | systemd 服务状态 | 保存带时间戳的末值和各状态已知持续时间 |

* Agent 为每条序列按采集顺序计算增量和覆盖区间。对温度等瞬时值，取常规监控采集时刻的值，按常规周期计算覆盖。CPU 利用率等区间均值按本次实际测量区间计权。PSI 回顾性窗口均值按刚结束的采样区间估计，覆盖上限和首读处理见[资源压力 PSI](guide/psi.md)。区间量按实际覆盖的交叠时长分桶。跨桶增量若无更细明细，按时长分配并保留余数，确保总量守恒。历史只统计常规监控发起的探测，按完成时间计数。实时监控额外发起的探测只更新实时图。
* 30 秒桶存储可合并的统计量。5 分钟窗口结束后从 30 秒层生成，1 小时窗口结束后从 5 分钟层生成。查询开放桶时即时合并下层数据，每段覆盖只使用一份数据。各级保留最小值、最大值、加权和及有效覆盖时长，禁止直接平均各桶均值。依赖时长的均值和速率在有效覆盖为零时返回无数据。探测发送数、丢失数按完成时间归入一个桶，丢包率由桶内总丢失数和总发送数计算。
* 首次写入一个新时间桶时登记待生成的上层桶，已有登记的序列和桶不重复写入标记。迟到修正窗口取 24 小时和生效的 30 秒层保留期的较小值。有效迟到样本更新对应 30 秒桶，并为受影响的已结束上层桶登记修正。后台先处理 5 分钟层，待对应的下层工作完成再处理 1 小时层。查询标明已结束桶的待重算状态。清理延后跨保留边界且仍需用于重算的下层桶，缩短保留期时同样保护依赖。超过窗口的样本记录过期丢弃数并随进度提交确认。
* 终端与域名小时归档只接受 eBPF 流量增量，按采集覆盖区间分桶，随批次进度同事务提交。重放和 ACK 丢失不重复累计，迟到补传按有效窗口修正历史汇总。超过维度预算时显式报告归并或截断。缺口、部分覆盖和估算状态随汇总传播，未知区间不补零。时钟回拨或明显超前时标记异常，拒绝用异常时间刷新最新值，报告被隔离或丢弃的样本数。

---

## 8. Web 前端架构（`pnpm` + `@bixlab/mtone`）

前端基于 **React + TypeScript + Vite**，使用 **`pnpm`** 进行包管理与构建（`pnpm install` / `pnpm dev` / `pnpm build`），定位为克制排版的高信息密度工程监控台，默认以 **多节点对比总览** 与 **软路由深度排障** 为核心场景，不引入拖拽式自定义画板。

### 8.1 依赖收敛与职责边界

| 能力域 | 选型 | 集成边界 |
| :--- | :--- | :--- |
| **包管理与构建** | `pnpm` + Vite | 统一锁定 `pnpm-lock.yaml`，生产构建输出静态资源供 Hub 内嵌 |
| **基础 UI 与布局** | `@bixlab/mtone` | 承载导航、表单（节点频率配置、Token 管理、密码登录）、状态徽章、标签页与排版规范 |
| **结构化表格** | `@bixlab/mtone` 内置表格组件 | 直接承载多节点总览、内网设备流量排行、30 天域名汇总、路由表、邻居表与 WireGuard Peer 列表，不额外引入 `@tanstack/react-table` |
| **高频实时连接表** | `@bixlab/mtone` 表格 + 虚拟滚动 / 限流 | 若组件库已透传底层 `@rc-component/table` 的虚拟滚动能力则直接启用；否则默认前端过滤并限制单页渲染上限（如 Top 500 + 暂停刷新开关） |
| **时序可视化** | `uPlot` | 纯 Canvas 渲染 1 Hz 多曲线与 1 年缩放视图，绕过 React 高频重渲染，由独立通道直接调用 `uPlot.setData` |
| **状态与通信** | 原生 WebSocket + 轻量状态库（如 Zustand） | REST 获取历史区间与配置，单路 WebSocket 按可见模块订阅并驱动 `BoostLease` |

### 8.2 `uPlot` 与 `@bixlab/mtone` 视觉桥接层

在 `web/src/components/charts/` 下封装统一图表包装组件：

* **设计令牌同步**：初始化与主题切换时通过 `getComputedStyle` 读取 `@bixlab/mtone` 的 CSS 变量（文本色、分割线、语义色、等宽字体栈），映射至 `uPlot` 的坐标轴、网格与系列样式。
* **克制图例与游标联动**：关闭 `uPlot` 默认内置图例，利用 `setCursor` 回调将数据交由符合 `@bixlab/mtone` 规范的 React 信息条展示，全局数值列开启 `font-variant-numeric: tabular-nums` 避免刷新抖动；多图表共享同一时间游标。
* **自适应容器**：使用 `ResizeObserver` 驱动 `uPlot.setSize`。

### 8.3 核心视图规划

1. **多节点对比总览页**：用 `DataList` 展示节点名称、在线状态、CPU、内存和主网卡双向速率。点击节点名称进入该节点的实时概览。下方可独立选择节点查看 CPU 与 SoftIRQ 时间占比和主网卡吞吐趋势。
2. **软路由深度详情页**：首屏优先显示采样新鲜度、CPU、Conntrack 与需关注的模块。硬件、内核能力、采集租约和 Hub 统计归入可展开的诊断区。联动图区展示 WAN/LAN/WireGuard 速率与 PPS、CPU、SoftIRQ、IOwait、NET_RX/NET_TX 及探测结果。实时 CPU 图默认整机，用户可切换分核心并按当前可用 CPU 选择。历史模式隐藏逐核选择。只对可见模块申请对应租约，能力不匹配时保留整机并显示明细不可用。
3. **明细标签页**：内存默认同屏展示日、周、月、年四个区间，单独切换整机实时内存。「内网设备」按节点内的 MAC 合并各网络和 IP 的流量，MAC 未知时按网络和 IP 区分。从排行进入独立的设备详情页，可查看收发概览、实时转发接口和各对端的收发量。展开对端可查看双向速率曲线，通过面包屑可返回排行。其余标签展示终端实时及 30 天流量排行、可用的策略流量和观测覆盖状态。打开实时连接页才订阅获准明细，标出过滤、截断和聚合覆盖。暂停后只筛选浏览器冻结的快照。「域名流量」区分已识别域名、其他域名（`other`）和未归属流量（`unknown`），并显示覆盖率。
4. **节点配置与安全管理页**：下发采集周期和开关，显示期望配置、实际生效值及本地策略拒绝原因。同一登录会话的配置草稿按节点保存在标签页内存中。签发 Token 时显式选择有效期或永不过期，轮换与吊销前确认目标和影响。诊断区展示预采样的 SQLite 容量与写入统计、缓冲积压、缺口和丢弃统计。历史保留期显示 Hub 当前生效值，修改由 Hub 配置完成。

控制台默认跟随系统配色，手动选择的主题保存在浏览器中。节点概览、磁盘 I/O、PSI 与硬件健康共用时间范围。内存、内网设备和域名流量使用各自的时间模式。监听端口、连接明细、进程和 Agent 诊断只提供实时视图，切入时恢复实时订阅。图表在样本不足时提示等待或标出有限时间范围，发送用蓝色，接收用青色，配合方向文字和固定读数区。

界面按各项能力显示未授权、不支持、权限不足、采集失败、覆盖不完整、无数据、离线及真实零值。`basic` 和 `router` 在可用范围内显示 Conntrack，连接明细受本地授权。`router-ebpf` 分别显示 TC、cgroup 和域名分析的实际状态。扩展能力挂载失败不影响基础采集或其他有效挂载。已过期的快照标注采集时间，断点不插值。验证 `@bixlab/mtone` 的主题变量、虚拟滚动能力和大表刷新成本，再确定表格实现。

### 8.4 构建与单二进制内嵌

发布构建先在 `web/` 下运行 `pnpm build`，通过 Vite 的 `build.outDir` 将静态文件写入隔离临时目录下的 `build/web/`。Vite 构建流程将 `uPlot` 拆分为独立 chunk，并生成 Brotli 和 Gzip 预压缩资源。构建入口将 Web 产物的实际目录传给 Hub，`pilotd-hub` 通过 `rust-embed` 将静态文件内嵌到二进制。部署时无需独立静态文件服务或 Node.js。

前端侧严禁堆砌覆盖 `@bixlab/mtone` 内部实现的深层 CSS 选择器，通用高密度表格或等宽数字列需求优先沉淀回组件库。

---

## 9. 部署规范

`deploy/` 存放 Linux 系统部署所需的 systemd 单元、用户及目录定义和示例配置。系统部署使用本节路径，开发部署使用 `/data/pilotd/dev/runtime/`，详见 [AGENTS.md](../AGENTS.md#部署与版本保留)。

* **声明式系统准备**：通过 `sysusers.d` 和 `tmpfiles.d` 为已部署的服务创建用户及目录。Hub 和 Agent 分别拥有 `/var/lib/pilotd/hub/`、`/var/lib/pilotd/agent/`，目录权限 `0750`。同机部署通过专用组访问 `/run/pilotd/hub.sock`，目录允许该组遍历，套接字权限 `0660`，不共享数据目录权限。
* **Web 与接入**：Hub 的 `hub.toml` 默认绑定 `0.0.0.0:8080`，仅监听 HTTP。需要 HTTPS 时由[反向代理](guide/certificates.md)管理证书和私钥，限制后端直连。固定密码 `1` 的访问风险和可选网络隔离措施见第 5 节。
* **本地配置**：`/etc/pilotd/agent.toml` 保存 Hub 地址、信任根、可选的节点 ID、Token 文件路径、本地策略及资源上限。省略 `node.node_id` 时，Agent 启动时以当前主机名作为节点 ID。签发 Token 时须使用相同的 ID。私钥、Token 和状态文件仅授权服务账户读取。Hub 不覆盖本地策略。
* **离线启动**：在 Agent 专属状态目录原子保存最后有效配置及版本，不保存租约、运行时会话或指标缓冲。每次启动对快照中的模块重新应用本地限制。未记录的模块采用本地启动默认值。Agent 和 Arch 包默认请求启用全部监测模块，无本机探测目标时跳过主动探测。设为 `collector.enable_all_by_default = false` 时仅默认启用 `sys`、`net_if` 和获准明细的 `conntrack`。所有模块仍受本机授权和数据源条件约束，离线采集使用同一有界缓冲。

---

## 11. 容量预算与故障处理

### 11.1 预算与观测

下列参数作为原型测量起点。上线前记录机器型号、内核、CPU 数量、内存、磁盘、网络和软件版本，按实际规模修订。所有队列都要有上限和超限计数。

| 资源 | 估算与限制 | 观测指标 |
| :--- | :--- | :--- |
| 弱机 Agent | 常规监控按需分配缓冲，比较单线程与多线程 Runtime。断网可保留时长取字节容量除以编码字节率和批次容量除以批次率两者较小值 | RSS、单核 CPU 百分比、唤醒次数、各队列高水位、最老批次年龄 |
| 路由 Agent | 分开统计用户态 RSS、cgroup 内存和内核 Map 占用。限制 Conntrack 读取频率、扫描并发及单次耗时，按可能 CPU 数量限制 Map 内存 | 采集延迟、扫描中断、Map 淘汰、计量覆盖、事件丢失、转发吞吐和尾延迟 |
| Hub 内存 | 指标按活跃序列数 × 保留点数 × 单点实测字节估算。初始连接快照上限每节点 2000 条且编码后不超过 512 KiB，WebSocket 每客户端待发上限 1 MiB。另设全局内存预算，超过时先回收过期数据、拒绝新增明细订阅 | 活跃节点、序列数、订阅数、快照截断、排队字节、峰值 RSS |
| 网络 | 分开测量常规监控、实时监控、快照和补传。快照带宽按实际帧大小 × 频率估算，Web 出站还需乘订阅者数量 | 上下行字节率、ACK 延迟、补传耗时、过期帧替换数 |
| SQLite | 先用每条活跃序列每天最多 2880 个 30 秒桶估算，另计上层桶、维度、索引、WAL 和维护空间。定期分批清理过期数据，监控 checkpoint | 日增长、剩余空间、WAL 大小、事务延迟、重算积压 |

Hub 每分钟采集主库和 WAL 文件大小、磁盘剩余空间与进程实际写入计数。进程写入速率用 Linux `/proc/self/io` 的 `write_bytes` 增量除以实际采样间隔，统计范围覆盖整个 Hub 进程。后台最多每 15 分钟统计一次各层表及索引占用、每节点活跃序列数和稳态容量估算。稳态估算依据有效保留期与当前桶密度、活跃序列和单桶占用。分开报告空闲页面、WAL checkpoint 状态、待重算数量及最老年龄、清理数量、事务错误。1 小时和 24 小时净增长来自有界文件大小采样，历史样本不足时返回数据不足。管理接口读取缓存统计，请求不得触发全库空间扫描或主动 checkpoint。

### 11.2 故障与恢复

| 故障 | 预期行为 |
| :--- | :--- |
| Hub 离线或网络中断 | 清理租约，恢复常规监控，指数退避重连。恢复后按第 7.1 节同步进度 |
| Hub 进程退出或 ACK 丢失 | 以已提交进度去重。已提交且未回 ACK 的增量不重复计入小时表 |
| Agent 重启 | 生成新会话，重新读取基线和有效配置，页面标注可能的数据缺口 |
| 磁盘满、数据库繁忙或写失败 | 有限重试，失败时不确认未提交批次。达到待写上限时暂停接收或断流，暴露存储异常，恢复后重放 |
| 时钟异常或计数器重置 | 用单调时钟维持租约和采样间隔。异常区间显示缺失，禁止产生负速率或跨重启尖峰 |
| 特权模块不可用、权限撤销或内核事件溢出 | 对受影响能力独立降级，记录原因、覆盖和丢失量。授权撤销时停止采集并释放本实例资源。必要时重建基线，基础采集持续运行 |
| Conntrack 读取中断或租约结束 | 中断时标记覆盖不完整。最后一个租约结束时停止对应读取和发送，释放快照 |
| CPU 明细租约结束、控制连接断开或 CPU 变化 | 停止对应逐核采集，丢弃旧租约帧并释放缓存。重新订阅、热插拔或计数回退后用有效计数对重建基线 |
| SQLite 结构升级空间不足、中断或校验失败 | 启动前阻止新写入。迁移前核查新表、索引、备份和临时空间，停旧写入并创建一致性备份。迁移后核对行数、字段、引用、代表性聚合及数据库完整性。失败时恢复旧库并切回匹配的旧程序，验证健康后恢复接入 |

迁移使用明确的版本和事务边界，空库初始化至当前版本。旧库备份须包含已提交的 WAL 内容，禁止仅复制使用中的主库文件。启动仅在迁移验收通过后开始接收写入。恢复时确定数据库版本与程序兼容，避免旧程序打开新结构；在确认数据库、接入和只读历史查询正常后再清理本次升级备份。

---

## 12. 验收场景

以下为计划执行的验收场景。性能目标须由实测报告确认。

| 场景 | 操作与通过条件 |
| :--- | :--- |
| 磁盘 I/O | 对照整盘计数差和单调时长，验证空闲、热插拔、计数回退、历史缺口和切页释放。 |
| 资源压力 PSI | 对照 CPU、内存和 I/O 压力窗口，验证零值、缺行、读取失败、恢复以及实时与历史切换。 |
| 硬件资产 | 核对 CPU、主板、内存槽、PCI、USB、网卡及固件。验证按需读取、标识授权、撤权、跨节点拒绝、旧节点、热插拔、截断、故障恢复和切页释放。 |
| 硬件健康 | 核对温度单位、风扇零转速、阈值和告警。验证同名芯片、无传感器、故障读数和历史告警峰值。 |
| 内存分层 | 核对物理分层总量、共享缓存扣除、Swap 与参考线、跨批次采样及历史缺口。验证四图和实时独立切换、旧节点降级和切页释放 |
| 用户与登录 | 对照本地账户、组、最后登录、当前会话、登录历史和失败事件。验证默认允许、本机显式拒绝、旧节点、跨节点拒绝、来源降级、截断、切页和断线。核对口令、原始日志和未请求视图不随快照传输 |
| 软件包管理 | 隔离 Arch 节点从网页浏览、检查更新、升级和卸载，核对 pacman 事务。验证 AUR 递归依赖、审阅、普通用户构建和单独安装确认，覆盖锁、过期、跨会话、撤权、失败和断线不重放。 |
| 持久 Shell | 隔离 systemd、Zellij 和浏览器验证首次创建、切页和 Hub/Agent 重启后 PID 与目录不变、确认结束后重建，检查默认启用、本机未配置、显式拒绝、并发、撤权和日志隐私 |
| 远程终端 | 隔离 SSH 服务验证主机密钥、独立认证、PTY 交互、窗口调整、并发、慢客户端、登出与撤权。确认默认关闭，终端内容不进入 pilotd 日志或存储 |
| 监听端口 | 隔离网络与 PID 命名空间，验证 TCP 和 UDP 双栈、共享归属、增减、权限及不完整快照、旧节点、跨节点拒绝、进程实例与服务跳转。核对暂停、隐藏及切页停止读取，快照不落盘、不补传。 |
| 进程管理 | 隔离 PID 命名空间内验证列表、树、筛选、跟随、权限、并发共享、暂停和退出，覆盖旧节点与跨节点拒绝。核对日志、状态和历史无进程明细 |
| 进程操作 | 在非 root 隔离场景验证同 UID 白名单、TERM/KILL/STOP/CONT、受保护目标、确认过期、重复提交、跨会话、PID 实例变化和断线。只对测试进程发送信号 |
| 磁盘与分区 | 对照真实设备和挂载表验证未挂载分区、绑定挂载、共享容量、子卷配额及降级。核对本地关闭、旧节点、跨节点拒绝、断线和切页停止查询 |
| DHCP 租约 | 隔离网络中让客户端通过 dnsmasq 获取 IPv4 地址，核对文件、Hub API 和 Web 显示。验证自动发现、显式指定、禁用、读取权限不足、文件缺失、空结果、过期与无限租期、超限、断线、旧节点及切页停止查询 |
| 系统日志 | 核对告警、主机启停、登录、OOM 和服务变更分类，验证本地关闭、服务排除、过滤翻页、轮转、暂停恢复、切页释放、旧版本兼容与正文不落盘 |
| 进程详情 | 在隔离节点验证实例校验、线程和速率、两类精查权限与冷却、选中实例短时对比、服务跳转和授权日志。切页、暂停或切换节点后停止读取，数据不进入历史和补传 |
| 系统服务 | 在隔离节点核验默认监控、动态发现、通配符排除、授权启停、拒绝越权、翻页、实时跟随、断线释放和日志正文不落盘。旧版本继续监控 |
| 弱机低频 | 发布构建，仅 `sys` 和基础 `net_if`，分别以 15 秒、60 秒联网采集。预热后各观察 30 分钟。记录 RSS 中位数和峰值，目标为 10 MB 量级。进程 CPU 时间增量除以墙钟时间，按单逻辑核心计，平均低于 0.5%。确认采集期间不派生外部命令 |
| 真实接入 | 分别通过本机 UDS、远端 h2c 及 HTTPS 代理接入，验证 HTTP/WS 与 HTTPS/WSS 会话和 Origin。确认 Web 监听 `0.0.0.0`，密码 `1` 直接登录，无强制改密及提醒。错误密码、无效会话、异常 Origin、跨节点 Token 和已吊销 Token 均被拒绝。吊销后已有流关闭 |
| 缓冲溢出与接管 | 断网至缓冲填满，模拟第 7.1 节的缺口、在途淘汰、ACK 丢失及新旧连接交叠。验证确认进度可继续推进，实际缺口有记录，内存有界，数据只累计一次 |
| 故障恢复 | 分别在事务提交前和提交后回 ACK 前终止 Hub，模拟数据库写失败、Agent 重启和确认进度回退。核对数据库、缺口与在线快照 |
| 时间序列 | 常规监控 30 秒，实时监控 1 秒。验证模块覆盖、订阅与释放、断线补传、跨桶和计数器归零。检查实时帧不产生 ACK 或写库，历史区间均值、字节总量、丢包率和空白区间符合预期 |
| 逐核 CPU | 用真实浏览器切换实时、历史、整机和分核心。覆盖多订阅者、过期、断开、热插拔和回退，与 Conntrack 同时订阅。混合版本保持整机可用及序号连续。常规监控产生的逐核样本、逐核落库记录、断网缓冲及补传均为零 |
| 数据库迁移 | 覆盖新库、旧库、空间不足、中断和备份还原，逐字段核对保留数据。检验重算和历史结果，并在隔离恢复实例复验旧程序可读写 |
| 分层降采样与保留 | 用可控时钟触发开放桶、闭桶、迟到修正和 24 小时、30 天、365 天边界。验证即时合并、迟到去重和回放、缩短保留后的分批清理、重算所需下层覆盖与固定终端/域名归档 |
| 存储性能 | 相同输入覆盖 4、16、128 逻辑 CPU、单节点和多节点，预热后分别观测至少 30 分钟。对照数据库增长、磁盘写入、CPU、RSS、ACK 延迟。目标为 128 CPU 常驻序列减少约 75%，相同数据集结构占用降低至少 60%，128 CPU 综合优化的 30 秒层占用降低至少 85%，进程写入量降低至少 50% |
| 租约与慢客户端 | 使用基础图表和连接快照验证多订阅合并、控制流延迟与队列上限，并用真实 Conntrack 和浏览器复验。暂停连接页后保留冻结快照，图表保持实时监控。最后订阅结束、租约过期或控制流断开时释放明细，慢客户端不导致队列无限增长 |
| 容量与弱网 | 分别模拟 1、10、50 个节点同时进行实时监控和补传，测量吞吐、确认延迟、实时数据年龄、峰值内存和磁盘增长。记录可持续负载范围及超限降级行为 |
| Conntrack 观测 | 比较无订阅和获准订阅时的读取次数、内存、耗时与转发影响。验证容量、异常统计、大表截断、TCP 状态聚合范围、NAT 映射及订阅结束后释放。关闭 `nf_conntrack_acct` 时继续工作，拒绝未授权明细，快照全程不落盘 |
| 终端对端 | 隔离 LAN、网关和上游，核对多终端、IPv4 NAT、IPv6、网关服务和并发通信的双向字节、速率与身份隔离。验证同一 MAC 跨地址及网络合计、未知 MAC 隔离、空闲、分片、缺口、重放、跨桶守恒、清理和浏览器下钻。 |
| eBPF 基础计量 | 用已知字节的长短连接核对方向和归属。覆盖 IPv4 NAT、IPv6、策略标记、地址重分配、本机 cgroup、重叠观测及软硬件卸载。记录转发吞吐、尾延迟、Map 内存、RSS、cgroup 内存和覆盖，验证撤权、挂载失败、计数重置、补传与未知区间 |
| nftables 防火墙 | 隔离网络验证表链、集合、规则计数与变更、明确标记的拦截日志、NAT、缺权限与旧节点。核对管理默认关闭、预览校验、会话隔离、托管表原子切换、备份、断线超时及重启恢复，保留其他表。 |
| dae 透明代理 | 在隔离实例验证自动发现、等待上线、进程概览与排除规则、明确关闭、只读查询、授权拒绝、旧节点、部分能力、限流、超限与恢复。核对出站、节点探测、切换与重启边界，设备和域名仅关联当前连接的证据，验证 DNS、挂载与规则明细不持久化。 |
| 路由拓扑与探测 | 在路由节点核对 PPPoE、VLAN、WireGuard、路由与邻居信息。由管理员配置获准目标，验证 ICMP、TCP 和 DNS 的结果、目标校验、并发与超时限制 |
| 域名分析 | 验证独立授权、归属有效期、加密 DNS、共享 IP、ECH、QUIC、代理复用、未知与长尾分类、小时归档和覆盖率。对比启用前后的资源、转发吞吐及尾延迟 |
