<script setup lang="ts">
import { computed } from 'vue';
// Iniciais com cor estavel pelo nome. cls: xs, round ...
const props = defineProps<{ name: string | null | undefined; cls?: string }>();
const COLORS = ['#5b5bd6', '#0f9d8a', '#d9822b', '#d6409f', '#3e63dd', '#2f9e44', '#8e4ec6', '#e5484d', '#0091ff', '#a16207'];
function hashStr(s: string) {
  let h = 7;
  for (const c of s) h = (h * 31 + c.charCodeAt(0)) | 0;
  return Math.abs(h);
}
const n = computed(() => String(props.name || '?').trim() || '?');
const initials = computed(() => {
  const parts = n.value.split(/\s+/);
  return (parts[0][0] + (parts.length > 1 ? parts[parts.length - 1][0] : parts[0][1] || '')).toUpperCase();
});
const color = computed(() => COLORS[hashStr(n.value) % COLORS.length]);
</script>

<template>
  <span class="av" :class="cls" :style="{ '--av': color }">{{ initials }}</span>
</template>
