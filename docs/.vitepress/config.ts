import path from 'node:path'
import { defineConfig } from 'vitepress'

const REPO_BLOB_BASE = 'https://github.com/xingjianxu/pilotd/blob/master/'

function rewriteRepoLinks(md: Parameters<NonNullable<Parameters<typeof defineConfig>[0]['markdown']>['config'] extends ((md: infer M) => void) | undefined ? (md: M) => void : never>[0]) {
  md.core.ruler.after('inline', 'pilotd-rewrite-repo-links', (state) => {
    const rawRel = typeof state.env?.relativePath === 'string' ? state.env.relativePath : ''
    const relFile = rawRel.replace(/\\/g, '/').replace(/^\/+/, '')
    const baseDir = path.posix.dirname(relFile)
    const dir = baseDir === '.' ? '' : baseDir

    for (const token of state.tokens) {
      if (token.type !== 'inline' || !token.children) continue
      for (const child of token.children) {
        if (child.type !== 'link_open') continue
        const href = child.attrGet('href')
        if (
          !href ||
          href.startsWith('#') ||
          href.startsWith('/') ||
          href.startsWith('http://') ||
          href.startsWith('https://') ||
          href.startsWith('mailto:') ||
          href.startsWith('tel:')
        ) {
          continue
        }

        const hashIdx = href.indexOf('#')
        const rawPath = hashIdx >= 0 ? href.slice(0, hashIdx) : href
        const hash = hashIdx >= 0 ? href.slice(hashIdx) : ''
        if (!rawPath) continue

        const resolved = path.posix.normalize(path.posix.join(dir, rawPath))
        if (resolved.startsWith('../')) {
          const repoRel = resolved.slice(3)
          if (!repoRel.startsWith('../')) {
            child.attrSet('href', `${REPO_BLOB_BASE}${repoRel}${hash}`)
          }
        } else if (resolved.startsWith('verification/data/') && resolved.endsWith('.json')) {
          child.attrSet('href', `${REPO_BLOB_BASE}docs/${resolved}${hash}`)
        }
      }
    }
  })
}

const archSidebar = [
  {
    text: '权威设计文档',
    items: [
      { text: '系统架构设计 (v0.4)', link: '/ARCHITECTURE' },
      { text: '安全模型与暴露边界', link: '/SECURITY' },
    ],
  },
  {
    text: '延伸阅读',
    items: [
      { text: '项目概览', link: '/guide/overview' },
      { text: '阶段 0–4 验收汇总', link: '/verification/' },
    ],
  },
]

export default defineConfig({
  base: '/pilotd/',
  lang: 'zh-CN',
  title: 'pilotd',
  description: '面向 Arch Linux 软路由与多节点 Linux 主机的轻量级分布式性能监控系统',
  cleanUrls: true,
  lastUpdated: true,
  ignoreDeadLinks: false,
  outDir: process.env.PILOTD_DOCS_DIST || '.vitepress/dist',
  cacheDir: process.env.PILOTD_DOCS_CACHE || '.vitepress/cache',
  head: [
    ['link', { rel: 'icon', type: 'image/svg+xml', href: '/pilotd/favicon.svg' }],
  ],
  markdown: {
    config(md) {
      rewriteRepoLinks(md)
    },
  },
  themeConfig: {
    logo: '/logo.svg',
    nav: [
      { text: '指南', link: '/guide/overview', activeMatch: '^/guide/' },
      { text: '参考', link: '/reference/hub-config', activeMatch: '^/reference/' },
      { text: '架构设计', link: '/ARCHITECTURE' },
      { text: '安全模型', link: '/SECURITY' },
      { text: '验收报告', link: '/verification/', activeMatch: '^/verification/' },
    ],
    sidebar: {
      '/guide/': [
        {
          text: '入门',
          items: [
            { text: '项目概览', link: '/guide/overview' },
            { text: '快速开始', link: '/guide/quick-start' },
          ],
        },
        {
          text: '部署与运维',
          items: [
            { text: '生产部署与 Arch 打包', link: '/guide/deployment' },
            { text: 'Web 监控台', link: '/guide/web-console' },
            { text: '软路由观测与 eBPF', link: '/guide/ebpf-and-routing' },
            { text: '安全模型与暴露边界', link: '/SECURITY' },
          ],
        },
        {
          text: '开发',
          items: [
            { text: '构建与测试指南', link: '/guide/development' },
          ],
        },
      ],
      '/reference/': [
        {
          text: '配置与接口',
          items: [
            { text: 'pilotd-hub 配置与 CLI', link: '/reference/hub-config' },
            { text: 'pilotd-agent 配置与 CLI', link: '/reference/agent-config' },
            { text: '通信协议与 API', link: '/reference/api-and-protocol' },
            { text: '安全模型与暴露边界', link: '/SECURITY' },
          ],
        },
      ],
      '/verification/': [
        {
          text: '验收总览',
          items: [
            { text: '阶段 0–4 验收汇总', link: '/verification/' },
          ],
        },
        {
          text: '阶段 0 基准与原型',
          items: [
            { text: '阶段 0 汇总基准', link: '/verification/phase0-baseline' },
            { text: '#1 传输与单端口接入', link: '/verification/phase0-issue-1-transport' },
            { text: '#2 SQLite 批写与容量', link: '/verification/phase0-issue-2-sqlite' },
            { text: '#3 Conntrack 观测', link: '/verification/phase0-issue-3-conntrack' },
            { text: '#4 Aya eBPF TC', link: '/verification/phase0-issue-4-aya-tc' },
            { text: '#5 Web 表格与图表', link: '/verification/phase0-issue-5-web' },
          ],
        },
        {
          text: '阶段 1–4 验收',
          items: [
            { text: '阶段 1 基础监控 (#13)', link: '/verification/phase1-issue-13-acceptance' },
            { text: '阶段 2 可靠性与调度 (#19)', link: '/verification/phase2-issue-19-acceptance' },
            { text: '阶段 3 软路由与 eBPF (#29)', link: '/verification/phase3-issue-29-acceptance' },
            { text: '阶段 4 域名归属 (#33)', link: '/verification/phase4-issue-33-acceptance' },
          ],
        },
      ],
      '/ARCHITECTURE': archSidebar,
      '/SECURITY': archSidebar,
    },
    socialLinks: [
      { icon: 'github', link: 'https://github.com/xingjianxu/pilotd' },
    ],
    search: {
      provider: 'local',
      options: {
        translations: {
          button: {
            buttonText: '搜索文档',
            buttonAriaLabel: '搜索文档',
          },
          modal: {
            noResultsText: '未找到相关结果',
            resetButtonTitle: '清除查询',
            footer: {
              selectText: '选择',
              navigateText: '切换',
              closeText: '关闭',
            },
          },
        },
      },
    },
    editLink: {
      pattern: 'https://github.com/xingjianxu/pilotd/edit/master/docs/:path',
      text: '在 GitHub 上编辑此页',
    },
    outline: {
      level: [2, 3],
      label: '本页目录',
    },
    docFooter: {
      prev: '上一页',
      next: '下一页',
    },
    lastUpdated: {
      text: '最后更新于',
    },
    darkModeSwitchLabel: '外观',
    sidebarMenuLabel: '菜单',
    returnToTopLabel: '返回顶部',
    footer: {
      message: 'pilotd — 轻量级分布式性能监控系统',
      copyright: 'xingjianxu/pilotd',
    },
  },
})
