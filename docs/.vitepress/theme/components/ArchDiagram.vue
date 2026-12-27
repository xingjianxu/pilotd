<template>
  <figure class="pilotd-diagram">
    <div class="pilotd-diagram-grid">
      <div class="pilotd-diagram-side">
        <section class="pilotd-diagram-card">
          <h3>本机 Agent</h3>
          <p>通过 Unix Socket 连接 Hub，并校验节点 Token。</p>
          <code>/run/pilotd/hub.sock</code>
        </section>
        <section class="pilotd-diagram-card">
          <h3>远端 / 软路由 Agent</h3>
          <p>使用 HTTP/2 gRPC 主动连接，按本机授权采集，断网时有界缓冲。</p>
          <span class="pilotd-diagram-technology">h2c 或 HTTPS 代理</span>
        </section>
      </div>
      <div class="pilotd-diagram-arrow" aria-hidden="true" />
      <section class="pilotd-diagram-card pilotd-diagram-hub">
        <h3>pilotd-hub</h3>
        <p>在一个端口上提供 gRPC、REST、WebSocket 和内嵌控制台。</p>
        <ul>
          <li>注册节点，分发配置和实时订阅</li>
          <li>批量写入常规采样并按时间桶聚合</li>
          <li>将实时指标与连接快照送往浏览器</li>
        </ul>
        <code>0.0.0.0:8080</code>
      </section>
      <div class="pilotd-diagram-arrow" aria-hidden="true" />
      <div class="pilotd-diagram-side">
        <section class="pilotd-diagram-card">
          <h3>SQLite WAL</h3>
          <p>批量保存常规监控数据。指标按三层精度保留 24 小时、30 天和 1 年。</p>
        </section>
        <section class="pilotd-diagram-card">
          <h3>浏览器 · Web 监控台</h3>
          <p>通过 REST 查询历史，通过 WebSocket 查看实时数据。</p>
        </section>
      </div>
    </div>
    <figcaption>
      被监控节点无需开放入站端口。连接明细只保留在内存中，最后一个订阅结束后释放。
    </figcaption>
  </figure>
</template>

<style scoped>
.pilotd-diagram {
  margin: 20px 0 0;
  padding: clamp(12px, 2.4vw, 28px);
  background: var(--vp-c-bg-soft);
  border: 1px solid var(--vp-c-divider);
  border-radius: 16px;
}
.pilotd-diagram-grid,
.pilotd-diagram-side {
  display: grid;
  min-width: 0;
  gap: 12px;
}
.pilotd-diagram-side {
  align-content: start;
}
.pilotd-diagram-card {
  display: grid;
  align-content: start;
  justify-items: start;
  gap: 8px;
  min-width: 0;
  padding: 16px;
  background: var(--vp-c-bg);
  border: 1px solid var(--vp-c-divider);
  border-radius: 10px;
}
.pilotd-diagram-card h3 {
  margin: 0;
  font-size: 1rem;
  font-weight: 650;
}
.pilotd-diagram-card p,
.pilotd-diagram-card li,
figcaption {
  color: var(--vp-c-text-2);
  font-size: 0.875rem;
}
.pilotd-diagram-card p,
.pilotd-diagram-card ul {
  margin: 0;
}
.pilotd-diagram-card ul {
  padding-inline-start: 1.15em;
  list-style: disc;
}
.pilotd-diagram-card li + li {
  margin-top: 4px;
}
.pilotd-diagram-card code,
.pilotd-diagram-technology {
  display: inline-block;
  max-width: 100%;
  padding: 2px 8px;
  background: var(--vp-c-bg-soft);
  border-radius: 4px;
  font-size: 0.8125rem;
  overflow-wrap: anywhere;
}
.pilotd-diagram-hub {
  border-color: var(--vp-c-brand-1);
  align-content: center;
}
.pilotd-diagram-hub h3 {
  color: var(--vp-c-brand-1);
}
.pilotd-diagram-arrow {
  width: 8px;
  height: 8px;
  margin: 2px auto;
  border: solid var(--vp-c-brand-1);
  border-width: 0 2px 2px 0;
  transform: rotate(45deg);
}
figcaption {
  margin-top: 14px;
}
@media (min-width: 680px) and (max-width: 959px) {
  .pilotd-diagram-side {
    grid-template: auto / 1fr 1fr;
  }
}
@media (min-width: 960px) {
  .pilotd-diagram-grid {
    grid-template-columns: minmax(0, 1fr) 16px minmax(0, 1.15fr) 16px minmax(0, 1fr);
  }
  .pilotd-diagram-arrow {
    align-self: center;
    transform: rotate(-45deg);
  }
}
</style>
