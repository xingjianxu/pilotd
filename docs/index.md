---
layout: home

hero:
  name: pilotd
  text: 轻量级分布式系统与软路由性能监控
  tagline: 面向 Arch Linux 软路由与多节点 Linux 主机，极低资源占用、零外部进程派生、单二进制内嵌 Web 控制台。
  actions:
    - theme: brand
      text: 快速开始
      link: /guide/quick-start
    - theme: alt
      text: 架构设计
      link: /ARCHITECTURE
    - theme: alt
      text: 生产部署
      link: /guide/deployment
    - theme: alt
      text: GitHub
      link: https://github.com/xingjianxu/pilotd

features:
  - title: 极低资源占用与零 fork
    details: 直接读取 /proc、/sys、Netlink、systemd D-Bus 与 Socket，禁止周期性派生外部命令。基础模式默认清空 Capabilities 且零监听端口。
  - title: 单端口复用与 UDS 一致化
    details: pilotd-hub 在 0.0.0.0:8443 同时复用 TLS 1.3 Web/REST、WebSocket 与 HTTP/2 gRPC；同机采集通过 /run/pilotd/hub.sock 共享同一数据模型。
  - title: 三路逻辑流与有界断网补传
    details: ControlStream、TelemetryStream 与 FlowStream 分离；断网期间在有界内存环内缓存并按序补传，溢出显式登记 SequenceGap，累计 ACK 幂等防重。
  - title: 只读观测与本地最小权限策略
    details: 不提供远程命令执行 RPC。Hub 下发配置与提频租约一律受 Agent 本地策略与资源上限钳制，拒绝或钳制后回报实际生效值。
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

<section class="pilotd-home-section">
  <h2>阶段 0–4 核心实测指标</h2>
  <p class="pilotd-home-lead">
    以下数据摘自仓库内的同版本验收报告，完整口径与待复测硬件限制见 <a href="/pilotd/verification/">验收报告汇总</a>。
  </p>
  <div class="pilotd-home-table-wrap">
    <table class="pilotd-home-table">
      <thead>
        <tr>
          <th>阶段</th>
          <th>验证主题</th>
          <th>关键实测值（<code>wks-lab</code> Linux x86_64）</th>
          <th>报告入口</th>
        </tr>
      </thead>
      <tbody>
        <tr>
          <td>阶段 0</td>
          <td>架构基准与技术选型</td>
          <td><code>current-thread</code> Agent 低频 UDS 4.86 MiB / TLS 5.30 MiB；<code>mtone</code> 虚拟表 2,000 行替换 33.3 ms</td>
          <td><a href="/pilotd/verification/phase0-baseline">phase0-baseline</a></td>
        </tr>
        <tr>
          <td>阶段 1</td>
          <td>基础监控全链路</td>
          <td>30 min RSS 中位 7.63–7.94 MiB、<code>CapEff=0</code>、<code>fork/vfork=0</code>（1 Hz 状态刷新致 CPU 1.17% 待修）</td>
          <td><a href="/pilotd/verification/phase1-issue-13-acceptance">phase1 (#13)</a></td>
        </tr>
        <tr>
          <td>阶段 2</td>
          <td>可靠性、降采样与容量</td>
          <td>50 节点并发 286.15 batch/s、Ping p99 1.141 ms、ACK p50 11.63 ms、慢客户端保护与 <code>SIGKILL</code> 幂等通过</td>
          <td><a href="/pilotd/verification/phase2-issue-19-acceptance">phase2 (#19)</a></td>
        </tr>
        <tr>
          <td>阶段 3</td>
          <td>软路由观测与 eBPF 基础</td>
          <td><code>nf_conntrack_acct=0</code> 兼容、连接明细零落盘（<code>db_hits=0</code>）、Hamilton 守恒小时归档与撤权隔离通过</td>
          <td><a href="/pilotd/verification/phase3-issue-29-acceptance">phase3 (#29)</a></td>
        </tr>
        <tr>
          <td>阶段 4</td>
          <td>域名归属与 30 天排行</td>
          <td>合成回放误归属 0 B、覆盖率 71.14%；30 天 REST 查询 p50 16.68 ms；启用态 1.15M obs/s</td>
          <td><a href="/pilotd/verification/phase4-issue-33-acceptance">phase4 (#33)</a></td>
        </tr>
      </tbody>
    </table>
  </div>
</section>
