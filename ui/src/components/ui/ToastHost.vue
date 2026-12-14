<script setup lang="ts">
import { toasts } from '@/lib/toast';
import AppIcon from './AppIcon.vue';
</script>

<template>
  <div class="toasts">
    <div v-for="t in toasts" :key="t.id" class="toast" :class="{ error: t.kind === 'error' }" :style="t.leaving ? { transition: 'opacity .2s', opacity: 0 } : undefined">
      <span class="ti"><AppIcon :name="t.kind === 'error' ? 'x' : 'check'" /></span><span>{{ t.msg }}</span>
    </div>
  </div>
</template>
