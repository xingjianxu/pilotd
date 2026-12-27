<script setup lang="ts">
import { onMounted, onUnmounted, ref } from 'vue'

defineProps<{ wide?: boolean }>()

const scroller = ref<HTMLDivElement>()
const scrollable = ref(false)
let observer: ResizeObserver | undefined

function updateOverflow() {
  const el = scroller.value
  scrollable.value = !!el && el.scrollWidth > el.clientWidth
}

onMounted(() => {
  const el = scroller.value
  if (!el) return
  updateOverflow()
  observer = new ResizeObserver(updateOverflow)
  observer.observe(el)
  if (el.firstElementChild) observer.observe(el.firstElementChild)
})

onUnmounted(() => observer?.disconnect())
</script>

<template>
  <div class="pilotd-doc-table" :class="{ 'pilotd-doc-table-wide': wide }">
    <p v-if="scrollable" class="pilotd-doc-table-hint">横向滚动可查看其余列</p>
    <div
      ref="scroller"
      class="pilotd-doc-table-scroll"
      :role="scrollable ? 'region' : undefined"
      :aria-label="scrollable ? '可横向滚动的表格' : undefined"
      :tabindex="scrollable ? 0 : undefined"
    >
      <slot />
    </div>
  </div>
</template>
