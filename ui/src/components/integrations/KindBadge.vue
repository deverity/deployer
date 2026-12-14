<script setup lang="ts">
import type { IntegrationKind } from '@/api/types';
import AppIcon from '@/components/ui/AppIcon.vue';
import { KINDS } from './kinds';

defineProps<{ kind: IntegrationKind; size?: number }>();
</script>

<template>
  <span class="kbadge" :style="{ '--kc': KINDS[kind].color, '--ks': (size || 34) + 'px' }" :title="KINDS[kind].label">
    <AppIcon :name="KINDS[kind].icon" />
  </span>
</template>

<style scoped>
.kbadge { width: var(--ks); height: var(--ks); border-radius: 9px; flex-shrink: 0; display: inline-grid; place-items: center; color: var(--kc); background: color-mix(in srgb, var(--kc) 14%, transparent); }
.kbadge .i { width: 55%; height: 55%; }
</style>
