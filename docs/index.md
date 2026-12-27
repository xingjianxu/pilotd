---
layout: home

hero:
  name: pilotd
  text: Linux 与软路由<br>多节点性能监控
  tagline: 在一个 Web 监控台查看多台 Linux 主机的系统指标与网络流量。
  actions:
    - theme: brand
      text: 安装与更新
      link: /guide/installation
    - theme: alt
      text: 首次配置与启动
      link: /guide/quick-start
    - theme: alt
      text: Web 监控台
      link: /guide/web-console

features:
  - title: 低开销采集
    details: 直接读取 /proc、/sys、Netlink 和 systemd D-Bus。Agent 主动连接 Hub，无需监听端口。
    link: /guide/overview
    linkText: 了解 pilotd
  - title: 实时监控与历史查询
    details: 常规采集默认每 30 秒运行一次。查看实时监控时默认每秒刷新，历史记录频率保持原值。
    link: /guide/web-console
    linkText: 查看监控台指南
  - title: 软路由观测
    details: 查看接口、连接、内网设备和流量。在本机授权范围内启用 eBPF 计量与域名归属估算。
    link: /guide/ebpf-and-routing
    linkText: 查看软路由配置
---

<script setup>
import { withBase } from 'vitepress'
</script>

<section class="pilotd-home-section">
  <h2>系统架构</h2>
  <p><a :href="withBase('/ARCHITECTURE')">阅读完整架构设计</a></p>
  <ArchDiagram />
</section>
