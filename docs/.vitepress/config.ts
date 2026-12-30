import path from 'node:path'
import { defineConfig, type MarkdownRenderer } from 'vitepress'

const REPO_BLOB_BASE = 'https://github.com/xingjianxu/pilotd/blob/master/'

function rewriteRepoLinks(md: MarkdownRenderer) {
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
        }
      }
    }
  })
}

function enableResponsiveTables(md: MarkdownRenderer) {
  const renderOpen = md.renderer.rules.table_open
  const renderClose = md.renderer.rules.table_close

  md.renderer.rules.table_open = (tokens, idx, options, env, self) => {
    let columns = 0
    for (let i = idx + 1; i < tokens.length && tokens[i].type !== 'thead_close'; i++) {
      if (tokens[i].type === 'th_open') columns++
    }
    const html = renderOpen?.(tokens, idx, options, env, self) ?? self.renderToken(tokens, idx, options)
    return (columns >= 4 ? '<DocTable wide>' : '<DocTable>') + html
  }
  md.renderer.rules.table_close = (tokens, idx, options, env, self) => {
    const html = renderClose?.(tokens, idx, options, env, self) ?? self.renderToken(tokens, idx, options)
    return html + '</DocTable>\n'
  }
}

const archSidebar = [
  {
    text: '权威设计文档',
    items: [
      { text: '系统架构设计', link: '/ARCHITECTURE' },
      { text: '安全模型与暴露边界', link: '/SECURITY' },
    ],
  },
  {
    text: '延伸阅读',
    items: [
      { text: '项目概览', link: '/guide/overview' },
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
      enableResponsiveTables(md)
    },
  },
  themeConfig: {
    logo: '/logo.svg',
    nav: [
      { text: '指南', link: '/guide/overview', activeMatch: '^/guide/' },
      { text: '参考', link: '/reference/hub-config', activeMatch: '^/reference/' },
      { text: '架构设计', link: '/ARCHITECTURE' },
      { text: '安全模型', link: '/SECURITY' },
    ],
    sidebar: {
      '/guide/': [
        {
          text: '入门',
          items: [
            { text: '项目概览', link: '/guide/overview' },
            { text: '安装与更新', link: '/guide/installation' },
            { text: '首次配置与启动', link: '/guide/quick-start' },
            { text: '通过反向代理提供 HTTPS', link: '/guide/certificates' },
            { text: '服务管理与排错', link: '/guide/troubleshooting' },
          ],
        },
        {
          text: '部署与运维',
          items: [
            { text: '生产部署与 Arch 打包', link: '/guide/deployment' },
            { text: 'Web 监控台', link: '/guide/web-console' },
            { text: '磁盘 I/O', link: '/guide/disk-io' },
            { text: '资源压力 PSI', link: '/guide/psi' },
            { text: '硬件健康', link: '/guide/hardware' },
            { text: 'Agent 自身诊断', link: '/guide/agent-diagnostics' },
            { text: '深入查看进程', link: '/guide/process-details' },
            { text: '软件包管理', link: '/guide/packages' },
            { text: 'Shell 与 Zellij', link: '/guide/shell' },
            { text: '远程终端', link: '/guide/remote-terminal' },
            { text: '进程操作', link: '/guide/process-actions' },
            { text: 'nftables 防火墙', link: '/guide/firewall' },
            { text: 'dae 透明代理监测', link: '/guide/dae' },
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
            backButtonTitle: '退出搜索',
            displayDetails: '切换搜索结果摘要',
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
    lightModeSwitchTitle: '切换为浅色主题',
    darkModeSwitchTitle: '切换为深色主题',
    skipToContentLabel: '跳转至正文',
    sidebarMenuLabel: '菜单',
    returnToTopLabel: '返回顶部',
    footer: {
      message: 'pilotd — 轻量级分布式性能监控系统',
      copyright: 'xingjianxu/pilotd',
    },
  },
})
