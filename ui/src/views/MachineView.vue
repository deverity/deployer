<script setup lang="ts">
import { ref } from 'vue';
import { useSessionStore } from '@/stores/session';
import PageState from '@/components/ui/PageState.vue';
import ToolsPanel from '@/components/setup/ToolsPanel.vue';
import ServerPanel from '@/components/setup/ServerPanel.vue';
import ServicePanel from '@/components/setup/ServicePanel.vue';

const session = useSessionStore();
const denied = new Error('Sem permissão');
const panels = [
  { id: 'tools', label: 'Ferramentas' },
  { id: 'server', label: 'Servidor' },
  { id: 'service', label: 'Serviço' },
] as const;

const active = ref<(typeof panels)[number]['id']>('tools');
const saving = ref(false);
const changingPath = ref(false);
</script>

<template>
  <PageState :loading="false" :error="session.isAdmin ? null : denied">
    <div class="page">
      <div class="phead"><div class="title"><h1>Máquina</h1></div></div>
      <nav class="tabs setup-actions" aria-label="Configuração da máquina">
        <button v-for="panel in panels" :key="panel.id" type="button" class="tab" :class="{ active: active === panel.id }"
          :aria-current="active === panel.id ? 'true' : undefined" :disabled="saving || changingPath" @click="active = panel.id">
          {{ panel.label }}
        </button>
      </nav>
      <ToolsPanel v-show="active === 'tools'" v-model:changing-path="changingPath" />
      <ServerPanel v-if="active === 'server'" v-model:saving="saving" />
      <ServicePanel v-if="active === 'service'" />
    </div>
  </PageState>
</template>

