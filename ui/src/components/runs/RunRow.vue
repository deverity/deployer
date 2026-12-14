<script setup lang="ts">
// Linha de uma execucao na visao geral (clicavel: abre a execucao).
import { computed } from 'vue';
import { useRouter } from 'vue-router';
import type { Run } from '@/api/types';
import { hasSuppressed } from '@/lib/format';
import { useCatalogStore } from '@/stores/catalog';
import StatusIcon from '@/components/ui/StatusIcon.vue';
import StatusPill from '@/components/ui/StatusPill.vue';
import RelTime from '@/components/ui/RelTime.vue';
import LiveDuration from '@/components/ui/LiveDuration.vue';

const props = defineProps<{ run: Run }>();
const router = useRouter();
const catalog = useCatalogStore();
const pipe = computed(() => catalog.pipeOf(props.run.pipeline_id));
const project = computed(() => (pipe.value ? catalog.projectOf(pipe.value.project_id) : undefined));

function open(e: MouseEvent) {
  if ((e.target as HTMLElement).closest('a,button,input,label')) return;
  router.push('/runs/' + props.run.id);
}
</script>

<template>
  <div class="lrow rrow click" @click="open">
    <StatusIcon :status="run.status" :warn="hasSuppressed(run)" />
    <div class="t">
      <b>{{ pipe ? pipe.name : 'Pipeline ' + run.pipeline_id }}</b> <span class="muted">#{{ run.number }}</span>
      <div class="sub">{{ project ? project.name : '' }}{{ run.triggered_by ? ' · por ' + run.triggered_by : '' }}{{ run.commit ? ' · ' + String(run.commit).slice(0, 7) : '' }}</div>
    </div>
    <div><StatusPill :status="run.status" :warn="hasSuppressed(run)" /></div>
    <div class="when"><RelTime :at="run.started_at || run.created_at" /></div>
    <div class="dur"><LiveDuration :started-at="run.started_at" :finished-at="run.finished_at" :status="run.status" /></div>
  </div>
</template>
