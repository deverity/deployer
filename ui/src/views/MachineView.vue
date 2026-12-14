<script setup lang="ts">
import { ref } from 'vue';
import { useRoute } from 'vue-router';
import { useSessionStore } from '@/stores/session';
import { useUpdateStore } from '@/stores/update';
import PageState from '@/components/ui/PageState.vue';
import ToolsPanel from '@/components/setup/ToolsPanel.vue';
import ServerPanel from '@/components/setup/ServerPanel.vue';
import ServicePanel from '@/components/setup/ServicePanel.vue';
import UpdatePanel from '@/components/setup/UpdatePanel.vue';

const session = useSessionStore();
const update = useUpdateStore();
const denied = new Error('Sem permissão');
const panels = [
  { id: 'tools', label: 'Ferramentas' },
  { id: 'server', label: 'Servidor' },
  { id: 'service', label: 'Serviço' },
  { id: 'updates', label: 'Atualizações' },
] as const;
type PanelId = (typeof panels)[number]['id'];

// ?tab=updates abre direto a aba (link da barra lateral quando há atualização). Trocar de aba não mexe na URL:
// a tela é remontada a cada mudança de rota e perderia o estado das outras abas.
const route = useRoute();
const asked = route.query.tab;
const active = ref<PanelId>(panels.find(panel => panel.id === asked)?.id ?? 'tools');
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
          <span v-if="panel.id === 'updates' && update.available" class="nav-dot" title="Nova versão disponível"><span class="sr-only">(nova versão disponível)</span></span>
        </button>
      </nav>
      <ToolsPanel v-show="active === 'tools'" v-model:changing-path="changingPath" />
      <ServerPanel v-if="active === 'server'" v-model:saving="saving" />
      <ServicePanel v-if="active === 'service'" />
      <UpdatePanel v-if="active === 'updates'" />
    </div>
  </PageState>
</template>

