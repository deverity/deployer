<script setup lang="ts">
import { computed, onMounted, ref } from 'vue';
import { api, tryApi } from '@/api/client';
import type { Integration } from '@/api/types';
import { confirmDialog } from '@/lib/confirm';
import { toast } from '@/lib/toast';
import { useCatalogStore } from '@/stores/catalog';
import { useSessionStore } from '@/stores/session';
import IntegrationCard from '@/components/integrations/IntegrationCard.vue';
import IntegrationModal from '@/components/integrations/IntegrationModal.vue';
import AppIcon from '@/components/ui/AppIcon.vue';
import EmptyState from '@/components/ui/EmptyState.vue';
import PageState from '@/components/ui/PageState.vue';

const session = useSessionStore();
const catalog = useCatalogStore();
const loading = ref(true);
const error = ref<unknown>(null);
const items = ref<Integration[]>([]);
const modal = ref<{ item: Integration | null } | null>(null);

async function load() {
  try {
    if (!session.isAdmin) return;
    await catalog.ensureBase();
    items.value = (await api<Integration[]>('GET', '/api/integrations')) || [];
    error.value = null;
  } catch (e) {
    error.value = e;
  } finally {
    loading.value = false;
  }
}
onMounted(load);

// grupos: Globais primeiro, depois um por projeto (na ordem do catalogo)
const groups = computed(() => {
  const out: { key: string; title: string; list: Integration[] }[] = [];
  const glob = items.value.filter(i => i.project_id == null);
  if (glob.length) out.push({ key: 'g', title: 'Globais', list: glob });
  for (const p of catalog.projects) {
    const list = items.value.filter(i => i.project_id === p.id);
    if (list.length) out.push({ key: String(p.id), title: p.name, list });
  }
  const known = new Set(catalog.projects.map(p => p.id));
  const orphan = items.value.filter(i => i.project_id != null && !known.has(i.project_id));
  if (orphan.length) out.push({ key: 'o', title: 'Outros projetos', list: orphan });
  return out;
});

async function remove(i: Integration) {
  if (!(await confirmDialog({ title: 'Excluir integração?', message: `“${i.name}” será removida. Se alguma ação ainda a usa, a exclusão é recusada.`, confirm: 'Excluir' }))) return;
  // 409 (em uso): tryApi mostra a mensagem do servidor
  if ((await tryApi('DELETE', `/api/integrations/${i.id}`)) === undefined) return;
  toast('Integração excluída.');
  load();
}
</script>

<template>
  <div v-if="!session.isAdmin" class="page">
    <EmptyState icon="shield" title="Somente administradores" text="Apenas administradores veem e gerenciam as integrações." />
  </div>
  <PageState v-else :loading="loading" :error="error">
    <div class="page">
      <section class="card panel">
      <header class="panel-head solo">
        <div><h1>Integrações <span v-if="items.length" class="count">{{ items.length }}</span></h1><div class="lead">Servidores SSH/SFTP, e-mail e canais cadastrados uma vez e usados pelas ações dos pipelines.</div></div>
        <div class="actions"><button class="btn primary" @click="modal = { item: null }"><AppIcon name="plus" />Nova integração</button></div>
      </header>
      <div v-if="!items.length">
        <EmptyState icon="sliders" title="Nenhuma integração ainda" text="Cadastre um servidor SSH, um e-mail ou um canal de chat para usar nas ações dos pipelines.">
          <button class="btn primary" @click="modal = { item: null }"><AppIcon name="plus" />Nova integração</button>
        </EmptyState>
      </div>
      <div v-for="g in groups" :key="g.key">
        <div class="panel-sub"><h2>{{ g.title }}</h2><span class="count">{{ g.list.length }}</span></div>
        <IntegrationCard v-for="i in g.list" :key="i.id" :item="i" @edit="modal = { item: i }" @remove="remove(i)" />
      </div>
      </section>
    </div>
    <IntegrationModal v-if="modal" :item="modal.item" @close="modal = null" @saved="load" />
  </PageState>
</template>

