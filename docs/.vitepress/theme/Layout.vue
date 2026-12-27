<script setup lang="ts">
import { withBase } from 'vitepress'
import DefaultTheme from 'vitepress/theme'
import ConsolePreview from './components/ConsolePreview.vue'

const { Layout } = DefaultTheme
</script>

<template>
  <Layout>
    <template #home-hero-image>
      <ConsolePreview />
    </template>

    <template #not-found>
      <section class="pilotd-not-found">
        <p class="pilotd-not-found-code">404</p>
        <h1>找不到页面</h1>
        <p>文档地址可能已发生变化。可用顶部的「搜索文档」查找内容。</p>
        <nav aria-label="文档导航">
          <a class="pilotd-not-found-home" :href="withBase('/')">返回首页</a>
          <a :href="withBase('/guide/installation')">安装与更新</a>
        </nav>
      </section>
    </template>
  </Layout>
</template>

<style scoped>
.pilotd-not-found {
  max-width: 38rem;
  margin: 0 auto;
  padding: clamp(64px, 12vw, 128px) 24px;
  text-align: center;
}
.pilotd-not-found-code {
  color: var(--vp-c-brand-1);
  font-size: 3rem;
  line-height: 1;
  font-weight: 700;
  font-variant-numeric: tabular-nums;
}
h1 {
  margin: 20px 0 12px;
  font-size: 1.75rem;
  font-weight: 600;
}
p {
  color: var(--vp-c-text-2);
}
nav {
  display: flex;
  flex-wrap: wrap;
  justify-content: center;
  gap: 12px;
  margin-top: 28px;
}
nav a {
  padding: 8px 16px;
  border: 1px solid var(--vp-c-divider);
  border-radius: 8px;
  font-size: 0.9rem;
  font-weight: 600;
}
nav a:hover {
  background: var(--vp-c-bg-soft);
}
nav a.pilotd-not-found-home {
  color: var(--vp-c-brand-1);
  border-color: transparent;
  background: var(--vp-c-brand-soft);
}
</style>
