<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, ref, watch } from 'vue';
import { useRoute } from 'vue-router';
import { useCatalogStore } from '@/stores/catalog';
import { useSessionStore } from '@/stores/session';
import { useUpdateStore } from '@/stores/update';
import { ROLE_PT } from '@/lib/format';
import { theme, toggleTheme } from '@/lib/prefs';
import AppIcon from '@/components/ui/AppIcon.vue';
import AvatarBadge from '@/components/ui/AvatarBadge.vue';
import LogoMark from '@/components/ui/LogoMark.vue';
import ProjectModal from '@/components/projects/ProjectModal.vue';
import PasswordModal from '@/components/users/PasswordModal.vue';

const catalog = useCatalogStore();
const session = useSessionStore();
const update = useUpdateStore();
const route = useRoute();

// Ponto de "atualização disponível" no link Máquina: uma busca quando um admin entra. Verificar e instalar
// na aba Atualizações atualizam a mesma store; nada de consulta periódica aqui.
watch(() => session.isAdmin, admin => {
  if (admin && !update.info) update.load().catch(() => {});
}, { immediate: true });

const menuOpen = ref(false);
const newProject = ref(false);
const changePassword = ref(false);

const routeId = computed(() => (route.params.id ? Number(route.params.id) : null));
/** pipeline aberto (na tela do pipeline ou da execucao) */
const curPipe = computed(() => {
  const n = route.name;
  if (n === 'pipeline' || n === 'pipeline-runs') return routeId.value;
  if (n === 'run') return catalog.currentPipelineId;
  return null;
});
/** projeto aberto na barra (mostra os pipelines dele) */
const curProj = computed(() => {
  if (route.name === 'project') return routeId.value;
  const p = curPipe.value != null ? catalog.pipeOf(curPipe.value) : undefined;
  return p ? p.project_id : null;
});

watch(() => route.fullPath, () => { menuOpen.value = false; });

// clique fora fecha o menu do usuario
const foot = ref<HTMLElement>();
function onDocClick(e: MouseEvent) {
  if (menuOpen.value && foot.value && !foot.value.contains(e.target as Node)) menuOpen.value = false;
}
onMounted(() => document.addEventListener('click', onDocClick));
onBeforeUnmount(() => document.removeEventListener('click', onDocClick));

function menu(action: () => void) {
  menuOpen.value = false;
  action();
}
</script>

<template>
  <aside class="sidebar">
    <a class="brand" href="#/"><LogoMark />Deployer</a>
    <a class="nav-item" :class="{ active: route.name === 'home' }" href="#/"><AppIcon name="grid" /><span class="nm">Visão geral</span></a>

    <div class="nav-sec">
      Projetos
      <button v-if="session.isAdmin" title="Novo projeto" @click="newProject = true"><AppIcon name="plus" cls="sm" /></button>
    </div>
    <template v-for="pr in catalog.projects" :key="pr.id">
      <a class="nav-item" :class="{ open: pr.id === curProj, active: route.name === 'project' && routeId === pr.id }" :href="`#/projects/${pr.id}`">
        <AvatarBadge :name="pr.name" cls="xs" /><span class="nm">{{ pr.name }}</span><AppIcon name="chevR" cls="sm chev" />
      </a>
      <div v-if="pr.id === curProj" class="nav-sub">
        <a v-for="p in catalog.pipesOf(pr.id)" :key="p.id" class="nav-item" :class="{ active: p.id === curPipe }" :href="`#/pipelines/${p.id}`">
          <span class="dot" :class="catalog.lastRun[p.id]?.status" /><span class="nm">{{ p.name }}</span>
        </a>
        <div v-if="!catalog.pipesOf(pr.id).length" class="nav-empty">Nenhum pipeline</div>
      </div>
    </template>
    <div v-if="!catalog.projects.length" class="nav-empty">Nenhum projeto</div>

    <template v-if="session.isAdmin">
      <div class="nav-sec">Administração</div>
      <a class="nav-item" :class="{ active: route.name === 'users' }" href="#/admin/users"><AppIcon name="users" /><span class="nm">Usuários</span></a>
      <a class="nav-item" :class="{ active: route.name === 'integrations' }" href="#/admin/integrations"><AppIcon name="layers" /><span class="nm">Integrações</span></a>
      <a class="nav-item" :class="{ active: route.name === 'variables' }" href="#/admin/variables"><AppIcon name="key" /><span class="nm">Variáveis globais</span></a>
      <a class="nav-item" :class="{ active: route.name === 'machine' }" :href="update.available ? '#/admin/machine?tab=updates' : '#/admin/machine'">
        <AppIcon name="terminal" /><span class="nm">Máquina</span>
        <span v-if="update.available" class="nav-dot" title="Nova versão do deployer disponível"><span class="sr-only">(nova versão disponível)</span></span>
      </a>
    </template>

    <div v-if="session.me" ref="foot" class="side-foot">
      <div v-if="menuOpen" class="menu">
        <button @click="menu(toggleTheme)"><AppIcon :name="theme === 'dark' ? 'sun' : 'moon'" />{{ theme === 'dark' ? 'Tema claro' : 'Tema escuro' }}</button>
        <button @click="menu(() => (changePassword = true))"><AppIcon name="key" />Trocar senha</button>
        <hr />
        <button @click="menu(session.logout)"><AppIcon name="logout" />Sair</button>
      </div>
      <button class="user-btn" :class="{ open: menuOpen }" @click="menuOpen = !menuOpen">
        <AvatarBadge :name="session.me.name || session.me.username" cls="round" />
        <span class="who"><b>{{ session.me.name || session.me.username }}</b><span>{{ ROLE_PT[session.me.role] || session.me.role }}</span></span>
        <AppIcon name="chevUD" cls="sm muted" />
      </button>
    </div>

    <ProjectModal v-if="newProject" :project="null" @close="newProject = false" />
    <PasswordModal v-if="changePassword" @close="changePassword = false" />
  </aside>
</template>
