<script setup lang="ts">
import AppIcon from './AppIcon.vue';
// items: [rotulo, link?]; o ultimo normalmente sem link. Link no formato '#/projects/1'.
defineProps<{ items: [string, string?][] }>();
</script>

<template>
  <nav class="crumbs">
    <template v-for="([label, href], i) in items" :key="i">
      <AppIcon v-if="i > 0" name="chevR" />
      <a v-if="href" :href="href">{{ label }}</a>
      <span v-else>{{ label }}</span>
    </template>
  </nav>
</template>
