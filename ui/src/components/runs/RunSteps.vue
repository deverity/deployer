<script setup lang="ts">
import { computed } from 'vue';
import type { RunStep, StepGroup } from '@/api/types';
import type { IconName } from '@/lib/icons';
import AppIcon from '@/components/ui/AppIcon.vue';
import StatusIcon from '@/components/ui/StatusIcon.vue';
import LiveDuration from '@/components/ui/LiveDuration.vue';

const props = defineProps<{ steps: RunStep[]; selected: number | null }>();
const emit = defineEmits<{ pick: [index: number] }>();

const GROUP_TITLE: Record<StepGroup, [string, IconName]> = {
  main: ['Ao executar', 'play'],
  on_failure: ['Em caso de falha', 'x'],
  on_success: ['Em caso de sucesso', 'check'],
  on_recovery: ['Voltou ao normal', 'retry'],
  on_cancel: ['Ao cancelar', 'stop'],
  on_waiting: ['Aguardando aprovação', 'clock'],
  on_suppressed: ['Ao ignorar erro', 'alert'],
};

// Cabecalho de grupo so aparece quando ha passos de hooks (falha/sucesso).
const rows = computed(() => {
  const hasHooks = props.steps.some(s => (s.group || 'main') !== 'main');
  let prev: StepGroup | null = null;
  return props.steps.map(s => {
    const g = s.group || 'main';
    const header = g !== prev && hasHooks ? g : null;
    prev = g;
    return { step: s, header };
  });
});
</script>

<template>
  <div class="card steps">
    <template v-for="r in rows" :key="r.step.index">
      <div v-if="r.header" class="sgroup"><AppIcon :name="GROUP_TITLE[r.header][1]" />{{ GROUP_TITLE[r.header][0] }}</div>
      <div class="srow" :class="{ skipped: r.step.status === 'skipped', sel: r.step.index === selected }" @click="emit('pick', r.step.index)">
        <StatusIcon :status="r.step.status" :warn="!!r.step.suppressed" />
        <span class="nm" :title="r.step.name">{{ r.step.name }}</span>
        <span v-if="r.step.suppressed" class="swarn">erro ignorado</span>
        <span class="du">
          <LiveDuration v-if="r.step.status !== 'skipped' && r.step.status !== 'queued'" :started-at="r.step.started_at" :finished-at="r.step.finished_at" :status="r.step.status" />
        </span>
      </div>
    </template>
    <div v-if="!rows.length" class="empty inline">Sem passos.</div>
  </div>
</template>

<style scoped>
.swarn { flex: none; font-size: 11px; color: var(--warn); }
</style>
