<template>
  <figure class="pilotd-diagram-frame">
    <svg
      viewBox="0 0 920 340"
      xmlns="http://www.w3.org/2000/svg"
      role="img"
      aria-label="pilotd 总体架构与数据流拓扑图"
    >
      <defs>
        <marker
          id="pilotd-arrow"
          viewBox="0 0 10 10"
          refX="8.5"
          refY="5"
          markerWidth="7"
          markerHeight="7"
          orient="auto-start-reverse"
        >
          <path d="M0 1.5L9 5L0 8.5Z" fill="var(--vp-c-brand-1)" />
        </marker>
        <marker
          id="pilotd-arrow-muted"
          viewBox="0 0 10 10"
          refX="8.5"
          refY="5"
          markerWidth="7"
          markerHeight="7"
          orient="auto-start-reverse"
        >
          <path d="M0 1.5L9 5L0 8.5Z" fill="var(--vp-c-text-2)" />
        </marker>
      </defs>

      <!-- Left column: Agents -->
      <rect x="20" y="34" width="215" height="118" rx="10" fill="var(--vp-c-bg)" stroke="var(--vp-c-divider)" stroke-width="1.5" />
      <rect x="20" y="34" width="215" height="28" rx="10" fill="var(--vp-c-brand-soft)" />
      <rect x="20" y="50" width="215" height="12" fill="var(--vp-c-brand-soft)" />
      <text x="34" y="53" font-size="12" font-weight="600" fill="var(--vp-c-brand-1)">本机 pilotd-agent</text>
      <text x="34" y="80" font-size="11.5" fill="var(--vp-c-text-1)">basic / router / router-ebpf</text>
      <text x="34" y="100" font-size="10.5" fill="var(--vp-c-text-2)">sys · net_if · conntrack · probe</text>
      <text x="34" y="118" font-size="10.5" fill="var(--vp-c-text-2)">UDS /run/pilotd/hub.sock (0660)</text>
      <text x="34" y="136" font-size="10.5" fill="var(--vp-c-text-2)">零监听端口 · Bearer Token</text>

      <rect x="20" y="188" width="215" height="118" rx="10" fill="var(--vp-c-bg)" stroke="var(--vp-c-divider)" stroke-width="1.5" />
      <rect x="20" y="188" width="215" height="28" rx="10" fill="var(--vp-c-brand-soft)" />
      <rect x="20" y="204" width="215" height="12" fill="var(--vp-c-brand-soft)" />
      <text x="34" y="207" font-size="12" font-weight="600" fill="var(--vp-c-brand-1)">远端 / 软路由 pilotd-agent</text>
      <text x="34" y="234" font-size="11.5" fill="var(--vp-c-text-1)">主动外连 · 本地最小权限策略</text>
      <text x="34" y="254" font-size="10.5" fill="var(--vp-c-text-2)">可选 Aya eBPF TC / cgroup_skb</text>
      <text x="34" y="272" font-size="10.5" fill="var(--vp-c-text-2)">域名归属（单独授权）</text>
      <text x="34" y="290" font-size="10.5" fill="var(--vp-c-text-2)">TLS 1.3 + 有界断网缓冲补传</text>

      <!-- Arrows: Agents -> Hub -->
      <path d="M235 93 H338" stroke="var(--vp-c-brand-1)" stroke-width="1.8" marker-end="url(#pilotd-arrow)" />
      <text x="286" y="84" text-anchor="middle" font-size="10" fill="var(--vp-c-text-2)">UDS gRPC</text>

      <path d="M235 247 H338" stroke="var(--vp-c-brand-1)" stroke-width="1.8" marker-end="url(#pilotd-arrow)" />
      <text x="286" y="228" text-anchor="middle" font-size="10" fill="var(--vp-c-text-2)">HTTP/2 TLS 1.3</text>
      <text x="286" y="264" text-anchor="middle" font-size="9.5" fill="var(--vp-c-text-2)">Control · Telemetry · Flow</text>

      <!-- Center: Hub -->
      <rect x="342" y="34" width="268" height="272" rx="12" fill="var(--vp-c-bg)" stroke="var(--vp-c-brand-1)" stroke-width="2" />
      <rect x="342" y="34" width="268" height="34" rx="12" fill="var(--vp-c-brand-soft)" />
      <rect x="342" y="54" width="268" height="14" fill="var(--vp-c-brand-soft)" />
      <text x="476" y="56" text-anchor="middle" font-size="13" font-weight="600" fill="var(--vp-c-brand-1)">pilotd-hub（单端口复用 0.0.0.0:8443）</text>

      <rect x="360" y="84" width="232" height="58" rx="8" fill="var(--vp-c-bg-soft)" stroke="var(--vp-c-divider)" stroke-width="1" />
      <text x="374" y="106" font-size="11.5" font-weight="600" fill="var(--vp-c-text-1)">Tonic gRPC · pilotd.v1</text>
      <text x="374" y="125" font-size="10" fill="var(--vp-c-text-2)">ControlStream / TelemetryStream / FlowStream</text>

      <rect x="360" y="156" width="232" height="58" rx="8" fill="var(--vp-c-bg-soft)" stroke="var(--vp-c-divider)" stroke-width="1" />
      <text x="374" y="178" font-size="11.5" font-weight="600" fill="var(--vp-c-text-1)">Ingest · 幂等确认与租约调度</text>
      <text x="374" y="197" font-size="10" fill="var(--vp-c-text-2)">累计 MetricAck · SequenceGap · BoostLease</text>

      <rect x="360" y="228" width="232" height="60" rx="8" fill="var(--vp-c-bg-soft)" stroke="var(--vp-c-divider)" stroke-width="1" />
      <text x="374" y="250" font-size="11.5" font-weight="600" fill="var(--vp-c-text-1)">Axum REST + WS + rust-embed</text>
      <text x="374" y="269" font-size="10" fill="var(--vp-c-text-2)">会话 Cookie / CSRF / Origin · 预压缩前端资源</text>

      <!-- Arrows: Hub -> Storage & Browser -->
      <path d="M610 112 H686" stroke="var(--vp-c-text-2)" stroke-width="1.6" marker-end="url(#pilotd-arrow-muted)" />
      <text x="648" y="103" text-anchor="middle" font-size="10" fill="var(--vp-c-text-2)">批量事务</text>

      <path d="M610 258 H686" stroke="var(--vp-c-brand-1)" stroke-width="1.8" marker-end="url(#pilotd-arrow)" />
      <text x="648" y="249" text-anchor="middle" font-size="10" fill="var(--vp-c-text-2)">REST + WS</text>

      <!-- Right top: SQLite -->
      <rect x="690" y="34" width="210" height="128" rx="10" fill="var(--vp-c-bg)" stroke="var(--vp-c-divider)" stroke-width="1.5" />
      <rect x="690" y="34" width="210" height="28" rx="10" fill="var(--vp-c-bg-soft)" />
      <rect x="690" y="50" width="210" height="12" fill="var(--vp-c-bg-soft)" />
      <text x="704" y="53" font-size="12" font-weight="600" fill="var(--vp-c-text-1)">SQLite WAL 分层存储</text>
      <text x="704" y="81" font-size="10.5" fill="var(--vp-c-text-2)">metrics_10s · 保留 24 小时</text>
      <text x="704" y="100" font-size="10.5" fill="var(--vp-c-text-2)">metrics_5m · 保留 30 天</text>
      <text x="704" y="119" font-size="10.5" fill="var(--vp-c-text-2)">metrics_1h · 保留 1 年</text>
      <text x="704" y="138" font-size="10.5" fill="var(--vp-c-text-2)">终端 / 域名小时表 · 30 天</text>

      <!-- Right bottom: Web UI -->
      <rect x="690" y="188" width="210" height="118" rx="10" fill="var(--vp-c-bg)" stroke="var(--vp-c-divider)" stroke-width="1.5" />
      <rect x="690" y="188" width="210" height="28" rx="10" fill="var(--vp-c-bg-soft)" />
      <rect x="690" y="204" width="210" height="12" fill="var(--vp-c-bg-soft)" />
      <text x="704" y="207" font-size="12" font-weight="600" fill="var(--vp-c-text-1)">Web 监控台（浏览器）</text>
      <text x="704" y="234" font-size="10.5" fill="var(--vp-c-text-2)">React + @bixlab/mtone + uPlot</text>
      <text x="704" y="254" font-size="10.5" fill="var(--vp-c-text-2)">总览 · 详情 · 连接流 · 终端 · 域名</text>
      <text x="704" y="272" font-size="10.5" fill="var(--vp-c-text-2)">连接明细仅驻留内存，永不落盘</text>
      <text x="704" y="290" font-size="10.5" fill="var(--vp-c-text-2)">按可见页面驱动 BoostLease 提频</text>
    </svg>
    <figcaption class="pilotd-diagram-caption">
      Agent 全部主动外连（本机 UDS / 远端 TLS 1.3），Hub 单端口按 ALPN 与媒体类型分流 gRPC、REST、WebSocket 与内嵌前端。
    </figcaption>
  </figure>
</template>
