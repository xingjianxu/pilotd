---
layout: home

hero:
  name: pilotd
  text: 轻量级分布式系统与软路由性能监控
  tagline: 面向 Arch Linux 软路由与多节点 Linux 主机，极低资源占用、零外部进程派生、单二进制内嵌 Web 控制台。
  actions:
    - theme: brand
      text: 安装与更新
      link: /guide/installation
    - theme: alt
      text: 首次配置与启动
      link: /guide/quick-start
    - theme: alt
      text: 服务管理与排错
      link: /guide/troubleshooting
    - theme: alt
      text: GitHub
      link: https://github.com/xingjianxu/pilotd

features:
  - title: 极低资源占用与零 fork
    details: 直接读取 /proc、/sys、Netlink、systemd D-Bus 与 Socket，禁止周期性派生外部命令。基础模式默认清空 Capabilities 且零监听端口。
  - title: 单端口复用与 UDS 一致化
    details: pilotd-hub 在 0.0.0.0:8080 同时复用 HTTP Web/REST、WebSocket 与 HTTP/2 gRPC；同机采集通过 /run/pilotd/hub.sock 共享同一数据模型。
  - title: 常规监控与实时监控
    details: 常规监控默认每 30 秒采集一次，实时监控默认每秒更新。可按模块设置周期，实时查看不改变历史记录频率。
  - title: 独立逻辑流与有界断网补传
    details: ControlStream、TelemetryStream 与 FlowStream 分离；断网期间在有界内存环内缓存并按序补传，溢出显式登记 SequenceGap，累计 ACK 幂等防重。
  - title: 系统服务与本地最小权限策略
    details: 默认监控所有系统服务，允许启停和按需查看日志，可在本机按名称或通配符排除，日志正文不另存。Hub 下发配置与实时监控租约一律受 Agent 本地策略与资源上限钳制，拒绝或钳制后回报实际生效值。
  - title: 可选纯 Rust Aya eBPF 与域名归属
    details: 独立可选构建 eBPF TC 与 cgroup_skb 计量字节码，区分卸载覆盖与策略标记；单独授权后支持 DNS/TLS SNI 域名归属估算与 30 天排行。
  - title: 单二进制内嵌 Web 与 Arch 打包
    details: 基于 React、@bixlab/mtone 与 uPlot 构建预压缩静态资源并经 rust-embed 内嵌；提供 pilotd-hub / pilotd-agent 拆分 pacman 安装包。
---

<section class="pilotd-home-section">
  <h2>系统架构总览</h2>
  <p class="pilotd-home-lead">
    所有 <code>pilotd-agent</code> 均主动外连至 <code>pilotd-hub</code>，无需在被监控节点暴露入站端口；连接明细仅驻留内存并在最后一个订阅结束后释放。
  </p>
  <ArchDiagram />
</section>
