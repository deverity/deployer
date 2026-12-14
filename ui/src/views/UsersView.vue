<script setup lang="ts">
import { computed, onMounted, ref } from 'vue';
import { api, tryApi } from '@/api/client';
import type { User } from '@/api/types';
import { confirmDialog } from '@/lib/confirm';
import { fmtDate } from '@/lib/format';
import { toast } from '@/lib/toast';
import { useCatalogStore } from '@/stores/catalog';
import { useSessionStore } from '@/stores/session';
import AppIcon from '@/components/ui/AppIcon.vue';
import AvatarBadge from '@/components/ui/AvatarBadge.vue';
import PageState from '@/components/ui/PageState.vue';
import UserModal from '@/components/users/UserModal.vue';

const session = useSessionStore();
const catalog = useCatalogStore();
const loading = ref(true);
const error = ref<unknown>(null);
const users = ref<User[]>([]);
const modal = ref<{ user: User | null } | null>(null);

async function load() {
  try {
    if (!session.isAdmin) throw new Error('Sem permissão');
    await catalog.ensureBase();
    users.value = (await api<User[]>('GET', '/api/users')) || [];
    error.value = null;
  } catch (e) {
    error.value = e;
  } finally {
    loading.value = false;
  }
}
onMounted(load);

const projectsOf = computed(() => (u: User) =>
  u.role === 'admin' ? 'Todos' : catalog.projects.filter(p => p.members.includes(u.id)).map(p => p.name).join(', ') || '—');

async function remove(u: User) {
  if (!(await confirmDialog({ title: 'Remover usuário?', message: `${u.name} (${u.username}) perde o acesso e as sessões abertas.`, confirm: 'Remover' }))) return;
  if ((await tryApi('DELETE', `/api/users/${u.id}`)) === undefined) return;
  toast('Usuário removido.');
  load();
}
</script>

<template>
  <PageState :loading="loading" :error="error">
    <div class="page">
      <section class="card panel">
      <header class="panel-head solo">
        <div><h1>Usuários <span class="count">{{ users.length }}</span></h1><div class="lead">Quem acessa o Deployer e com qual papel.</div></div>
        <div class="actions"><button class="btn primary" @click="modal = { user: null }"><AppIcon name="plus" />Novo usuário</button></div>
      </header>
      <div class="table-wrap">
        <table class="tbl">
          <thead><tr><th>Usuário</th><th>Papel</th><th>Situação</th><th>Projetos</th><th>Criado em</th><th></th></tr></thead>
          <tbody>
            <tr v-for="u in users" :key="u.id">
              <td><div class="ucell"><AvatarBadge :name="u.name" cls="round" /><div><b>{{ u.name }}</b><span>{{ u.username }}</span></div></div></td>
              <td>
                <span v-if="u.role === 'admin'" class="chip accent"><AppIcon name="shield" />Administrador</span>
                <span v-else class="chip"><AppIcon name="user" />Membro</span>
              </td>
              <td><span v-if="u.active" class="pill success">Ativo</span><span v-else class="pill none">Inativo</span></td>
              <td class="muted">{{ projectsOf(u) }}</td>
              <td class="num">{{ fmtDate(u.created_at) }}</td>
              <td class="r">
                <button class="btn icon sm ghost" title="Editar" @click="modal = { user: u }"><AppIcon name="pencil" /></button>
                <button class="btn icon sm ghost danger" title="Remover" @click="remove(u)"><AppIcon name="trash" /></button>
              </td>
            </tr>
          </tbody>
        </table>
      </div>
      </section>
    </div>
    <UserModal v-if="modal" :user="modal.user" @close="modal = null" @saved="load" />
  </PageState>
</template>
