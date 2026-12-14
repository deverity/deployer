<script setup lang="ts">
// Visao geral: projetos e ultimas execucoes de todos os pipelines.
import { computed, onMounted, ref } from 'vue';
import { useCatalogStore } from '@/stores/catalog';
import { useSessionStore } from '@/stores/session';
import { fmtDate, hasSuppressed, relTime } from '@/lib/format';
import { useNow } from '@/composables/useNow';
import PageState from '@/components/ui/PageState.vue';
import AppIcon from '@/components/ui/AppIcon.vue';
import AvatarBadge from '@/components/ui/AvatarBadge.vue';
import EmptyState from '@/components/ui/EmptyState.vue';
import RunRow from '@/components/runs/RunRow.vue';
import ProjectModal from '@/components/projects/ProjectModal.vue';

const catalog = useCatalogStore();
const session = useSessionStore();
const now = useNow();
const loading = ref(true);
const error = ref<unknown>(null);
const newProject = ref(false);

async function load() {
  try {
    await catalog.ensureBase();
    await catalog.loadLastRuns();
    error.value = null;
  } catch (e) {
    error.value = e;
  } finally {
    loading.value = false;
  }
}
onMounted(load);

const first = computed(() => String(session.me?.name || session.me?.username || '').split(/\s+/)[0]);
const runsToday = computed(() => {
  const today = new Date().toDateString();
  return catalog.recent.filter(r => new Date(r.created_at).toDateString() === today).length;
});
const done = computed(() => catalog.recent.filter(r => r.status === 'success' || r.status === 'failed').slice(0, 50));
const rate = computed(() => (done.value.length ? Math.round(100 * done.value.filter(r => r.status === 'success').length / done.value.length) : null));
const running = computed(() => catalog.recent.filter(r => r.status === 'running' || r.status === 'queued').length);
const recent = computed(() => catalog.recent.slice(0, 8));

const cards = computed(() => catalog.projects.map(pr => {
  const pipes = catalog.pipesOf(pr.id);
  const lastAct = pipes.map(p => catalog.lastRun[p.id]).filter(Boolean).map(r => r.started_at || r.created_at).sort().pop();
  return { pr, pipes, lastAct };
}));

// O card inteiro e um <a>, entao o link do site nao pode ser outro <a> (a nao aninhada).
function openSite(url: string) {
  window.open(url, '_blank', 'noopener,noreferrer');
}
</script>

<template>
  <PageState :loading="loading" :error="error">
    <div class="page">
      <div class="phead">
        <div><h1>Olá, {{ first }}</h1><div class="lead">Visão geral dos seus projetos e deploys.</div></div>
      </div>
      <div class="stats">
        <div class="card stat"><div class="lbl"><AppIcon name="layers" />Projetos</div><div class="val">{{ catalog.projects.length }}</div></div>
        <div class="card stat"><div class="lbl"><AppIcon name="rocket" />Pipelines</div><div class="val">{{ catalog.pipelines.length }}</div></div>
        <div class="card stat">
          <div class="lbl"><AppIcon name="activity" />Execuções hoje</div>
          <div class="val">{{ runsToday }}<small v-if="running">{{ running }} em andamento</small></div>
        </div>
        <div class="card stat">
          <div class="lbl"><AppIcon name="shield" />Taxa de sucesso</div>
          <div class="val">{{ rate == null ? '—' : rate + '%' }}<small v-if="done.length">últimas {{ done.length }}</small></div>
          <div class="bar"><i :style="{ width: (rate || 0) + '%' }" /></div>
        </div>
      </div>

      <div v-if="!catalog.projects.length" class="card" style="margin-top: 22px">
        <EmptyState v-if="session.isAdmin" icon="layers" title="Nenhum projeto ainda" text="Projetos agrupam pipelines e definem quem pode ver e executar.">
          <button class="btn primary" @click="newProject = true"><AppIcon name="plus" />Criar primeiro projeto</button>
        </EmptyState>
        <EmptyState v-else icon="lock" title="Sem projetos por aqui" text="Você ainda não é membro de nenhum projeto. Peça acesso a um administrador." />
      </div>
      <template v-else>
        <section class="card panel home-sec">
        <header class="list-head">
          <h2>Projetos <span class="count">{{ catalog.projects.length }}</span></h2>
          <div v-if="session.isAdmin" class="actions">
            <button class="btn sm primary" @click="newProject = true"><AppIcon name="plus" cls="sm" />Novo projeto</button>
          </div>
        </header>
        <div class="pgrid">
          <a v-for="c in cards" :key="c.pr.id" class="card pcard" :href="'#/projects/' + c.pr.id">
            <div class="top">
              <AvatarBadge :name="c.pr.name" cls="lg" />
              <div style="min-width: 0">
                <h3>{{ c.pr.name }}</h3>
                <div v-if="c.pr.repo" class="repo"><AppIcon name="book" />{{ c.pr.repo }}</div>
              </div>
            </div>
            <p v-if="c.pr.description" class="desc">{{ c.pr.description }}</p>
            <div class="mini">
              <div v-for="p in c.pipes.slice(0, 4)" :key="p.id">
                <span class="dot" :class="[catalog.lastRun[p.id]?.status, { warn: hasSuppressed(catalog.lastRun[p.id]) }]" :title="hasSuppressed(catalog.lastRun[p.id]) ? 'Sucesso com aviso' : undefined" /><span class="nm">{{ p.name }}</span><span v-if="p.disabled" class="chip off">Desligado</span><span v-if="p.site_url" class="chip site" title="Abrir site" @click.stop.prevent="openSite(p.site_url)"><AppIcon name="external" /></span><span v-if="p.next_run_at" class="when">Próximo: {{ fmtDate(p.next_run_at) }}</span><span class="when">{{ catalog.lastRun[p.id] ? relTime(catalog.lastRun[p.id].started_at || catalog.lastRun[p.id].created_at, now) : 'nunca' }}</span>
              </div>
              <div v-if="!c.pipes.length" class="muted">Nenhum pipeline</div>
              <div v-if="c.pipes.length > 4" class="muted">+ {{ c.pipes.length - 4 }} pipelines</div>
            </div>
            <div class="foot">
              <span>{{ c.pipes.length }} {{ c.pipes.length === 1 ? 'pipeline' : 'pipelines' }}</span>
              <span>{{ c.lastAct ? 'Atividade ' + relTime(c.lastAct, now) : 'Sem atividade' }}</span>
            </div>
          </a>
        </div>
        </section>
        <section class="card list home-sec">
          <header class="list-head">
            <h2>Execuções recentes <span v-if="recent.length" class="count">{{ recent.length }}</span></h2>
            <span v-if="recent.length" class="live"><i></i>Ao vivo</span>
          </header>
          <template v-if="recent.length"><RunRow v-for="r in recent" :key="r.id" :run="r" /></template>
          <EmptyState v-else icon="activity" title="Nada executado ainda" text="Quando um pipeline rodar, ele aparece aqui." />
        </section>
      </template>
      <ProjectModal v-if="newProject" :project="null" @close="newProject = false" />
    </div>
  </PageState>
</template>

<style scoped>
.mini .chip.off { background: var(--warn-soft); color: var(--warn); border-color: transparent; height: 18px; font-size: 11px; padding: 0 6px; }
.mini .chip.site { height: 18px; width: 24px; padding: 0 4px; cursor: pointer; }
.mini .chip.site .i { width: 12px; height: 12px; }
.mini .chip.site:hover { border-color: var(--accent-text); color: var(--accent-text); }
</style>
