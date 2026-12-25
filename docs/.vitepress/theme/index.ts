import DefaultTheme from 'vitepress/theme'
import type { Theme } from 'vitepress'
import ArchDiagram from './components/ArchDiagram.vue'
import './custom.css'

export default {
  extends: DefaultTheme,
  enhanceApp({ app }) {
    app.component('ArchDiagram', ArchDiagram)
  },
} satisfies Theme
