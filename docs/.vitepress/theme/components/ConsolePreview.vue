<script setup lang="ts">
import { withBase } from 'vitepress'

const nodes = [
  { id: 'demo-router', cpu: '12.3%', mem: '36.8%' },
  { id: 'demo-lan', cpu: '4.6%', mem: '24.1%' },
]
</script>

<template>
  <figure class="pilotd-preview" aria-label="pilotd 监控台预览">
    <figcaption class="pilotd-preview-header">
      <img :src="withBase('/logo.svg')" width="22" height="22" alt="">
      <span>多节点对比总览</span>
      <small>示例数据</small>
    </figcaption>

    <table>
      <thead>
        <tr>
          <th scope="col">节点</th>
          <th scope="col">状态</th>
          <th scope="col">CPU</th>
          <th scope="col">内存</th>
        </tr>
      </thead>
      <tbody>
        <tr v-for="node in nodes" :key="node.id">
          <th scope="row">{{ node.id }}</th>
          <td><span class="pilotd-preview-status">在线</span></td>
          <td>{{ node.cpu }}</td>
          <td>{{ node.mem }}</td>
        </tr>
      </tbody>
    </table>

    <div class="pilotd-preview-chart">
      <h2>demo-router 主网卡实时吞吐</h2>
      <ul class="pilotd-preview-legend">
        <li class="pilotd-preview-send"><strong>发送</strong> 2.1 MiB/s</li>
        <li class="pilotd-preview-receive"><strong>接收</strong> 1.4 MiB/s</li>
      </ul>
      <svg
        viewBox="0 0 320 92"
        preserveAspectRatio="none"
        role="img"
        aria-label="主网卡发送与接收的示例趋势"
      >
        <path class="pilotd-preview-grid" d="M0 14H320 M0 39H320 M0 64H320 M0 89H320" />
        <path
          class="pilotd-preview-send"
          d="M0 67L16 57L32 62L48 36L64 40L80 30L96 42L112 43L128 31L144 46L160 59L176 31L192 35L208 17L224 22L240 37L256 43L272 30L288 39L304 24L320 29"
        />
        <path
          class="pilotd-preview-receive"
          d="M0 82L16 80L32 71L48 77L64 58L80 70L96 61L112 53L128 62L144 67L160 55L176 74L192 69L208 54L224 64L240 49L256 42L272 50L288 46L304 57L320 48"
        />
      </svg>
      <div class="pilotd-preview-times"><span>10:10</span><span>10:11</span><span>10:12</span></div>
    </div>
  </figure>
</template>

<style scoped>
.pilotd-preview {
  width: 100%;
  min-width: 0;
  padding: 14px;
  border: 1px solid var(--vp-c-divider);
  border-radius: 16px;
  background: var(--vp-c-bg);
  box-shadow: 0 14px 32px -16px rgba(15, 23, 42, 0.38);
  text-align: left;
  font-variant-numeric: tabular-nums;
}
.pilotd-preview-header {
  display: flex;
  align-items: center;
  gap: 8px;
  margin-bottom: 12px;
  font-size: 0.9375rem;
  font-weight: 650;
}
.pilotd-preview-header small {
  margin-left: auto;
  color: var(--vp-c-text-2);
  font-size: 0.75rem;
  font-weight: 500;
  white-space: nowrap;
}
table {
  width: 100%;
  font-size: 0.8125rem;
}
th,
td {
  padding: 5px 4px;
  border-top: 1px solid var(--vp-c-divider);
  text-align: right;
}
th:first-child {
  text-align: left;
}
thead,
tbody th,
.pilotd-preview-times {
  color: var(--vp-c-text-2);
}
.pilotd-preview-status {
  color: var(--vp-c-brand-1);
}
.pilotd-preview-chart {
  margin-top: 10px;
  padding: 10px;
  border: 1px solid var(--vp-c-divider);
  border-radius: 10px;
  background: var(--vp-c-bg-soft);
}
.pilotd-preview-chart h2 {
  font-size: 0.875rem;
  font-weight: 600;
}
.pilotd-preview-legend,
.pilotd-preview-times {
  display: flex;
  flex-wrap: wrap;
  gap: 0 14px;
  font-size: 0.75rem;
}
.pilotd-preview-legend {
  margin-top: 2px;
}
.pilotd-preview-send {
  color: #1d4ed8;
}
.pilotd-preview-receive {
  color: var(--vp-c-brand-1);
}
.dark .pilotd-preview-send {
  color: #93c5fd;
}
svg {
  width: 100%;
  height: clamp(50px, 11vw, 102px);
  margin-top: 2px;
}
path {
  fill: none;
  stroke: currentColor;
  stroke-width: 2;
  stroke-linecap: round;
  stroke-linejoin: round;
  vector-effect: non-scaling-stroke;
}
.pilotd-preview-grid {
  color: var(--vp-c-divider);
  stroke-width: 1;
}
.pilotd-preview-times {
  justify-content: space-between;
}
</style>
