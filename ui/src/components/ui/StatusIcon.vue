<script setup lang="ts">
import { computed } from 'vue';
import type { Status } from '@/api/types';
import type { IconName } from '@/lib/icons';
import { STATUS_PT } from '@/lib/format';
import AppIcon from './AppIcon.vue';

const props = defineProps<{ status: Status | null | undefined; cls?: string; warn?: boolean }>();
const ICON: Partial<Record<Status, IconName>> = { success: 'check', failed: 'x', cancelled: 'stop', skipped: 'skip', queued: 'clock', waiting: 'hand' };
const warning = computed(() => props.warn && (props.status === 'success' || props.status === 'failed'));
const icon = computed(() => warning.value ? 'alert' : props.status ? ICON[props.status] : undefined);
const title = computed(() => {
  if (warning.value) return props.status === 'success' ? 'Sucesso com aviso' : 'Erro ignorado';
  return props.status ? STATUS_PT[props.status] : 'Sem execuções';
});
</script>

<template>
  <span v-if="status === 'running'" class="sicon running" :class="cls"><span class="spin" /></span>
  <span v-else class="sicon" :class="[status || 'none', cls, { warn: warning }]" :title="title"><AppIcon v-if="icon" :name="icon" /></span>
</template>
