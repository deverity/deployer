<script setup lang="ts">
// Tela do projeto: dados do projeto e abas Pipelines (lista) e Atividade (pushes e execucoes por dia).
import { computed, onMounted, ref } from 'vue';
import { useRouter } from 'vue-router';
import { api, tryApi } from '@/api/client';
import type { Id, Pipeline, Project } from '@/api/types';
import { fmtDate, hasSuppressed, RUN_TRIGGER_PT, STATUS_PT } from '@/lib/format';
import { describe as describeSchedule } from '@/lib/cron';
import { canRun } from '@/lib/access';
import { toast } from '@/lib/toast';
import { useCatalogStore } from '@/stores/catalog';
import { useSessionStore } from '@/stores/session';
import PageState from '@/components/ui/PageState.vue';
import BreadCrumbs from '@/components/ui/BreadCrumbs.vue';
import AppIcon from '@/components/ui/AppIcon.vue';
import AvatarBadge from '@/components/ui/AvatarBadge.vue';
import EmptyState from '@/components/ui/EmptyState.vue';
import StatusIcon from '@/components/ui/StatusIcon.vue';
import TriggerChip from '@/components/ui/TriggerChip.vue';
import RelTime from '@/components/ui/RelTime.vue';
import LiveDuration from '@/components/ui/LiveDuration.vue';
import ProjectModal from '@/components/projects/ProjectModal.vue';
import ActivityFeed from '@/components/projects/ActivityFeed.vue';
import PipelineSettingsModal from '@/components/pipelines/PipelineSettingsModal.vue';
import ImportPipelineModal from '@/components/pipelines/ImportPipelineModal.vue';
import RunModal from '@/components/pipelines/RunModal.vue';
import { hasBranchPattern } from '@/lib/branch';

const props = defineProps<{ id: number; tab: 'pipelines' | 'activity' }>();
const router = useRouter();
const catalog = useCatalogStore();
const session = useSessionStore();

const loading = ref(true);
const error = ref<unknown>(null);
const project = ref<Project | null>(null);
const settings = ref(false);
const newPipe = ref(false);
const importing = ref(false);
const running = ref<Id | null>(null);
const runPipe = ref<Pipeline | null>(null);

async function load() {
  try {
    await catalog.ensureBase();
    const proj = await api<Project>('GET', `/api/projects/${props.id}`);
    project.value = proj;
    const i = catalog.projects.findIndex(x => x.id === proj.id);
    if (i >= 0) catalog.projects[i] = proj; else catalog.projects.push(proj);
    await catalog.loadLastRuns();
    error.value = null;
  } catch (e) {
    error.value = e;
  } finally {
    loading.value = false;
  }
}
onMounted(load);

const pipes = computed(() => catalog.pipesOf(props.id));
const members = computed(() => project.value?.members.length ?? 0);

function openPipe(e: MouseEvent, p: Pipeline) {
  if ((e.target as HTMLElement).closest('a,button,input,label')) return;
  router.push('/pipelines/' + p.id);
}
async function run(p: Pipeline) {
  if (!canRun(p)) return;
  if (p.require_comment || hasBranchPattern(p.branch)) { runPipe.value = p; return; }
  running.value = p.id;
  const r = await tryApi<{ id: Id }>('POST', `/api/pipelines/${p.id}/run`);
  running.value = null;
  if (r) router.push('/runs/' + r.id);
}
function closeSettings() {
  settings.value = false;
  load();
}
function openNewPipe() {
  if (!catalog.projects.length) { toast('Crie um projeto antes.', 'error'); return; }
  newPipe.value = true;
}

function onImported(pipeline: Pipeline, warnings: string[]) {
  if (!catalog.pipelines.some(p => p.id === pipeline.id)) catalog.pipelines.push(pipeline);
  importing.value = false;
  toast('Pipeline importado.');
  void router.push({
    path: `/pipelines/${pipeline.id}`,
    state: { pipelineImportWarnings: warnings },
  });
}
</script>

<template>
  <PageState :loading="loading" :error="error">
    <div v-if="project" class="page">
      <BreadCrumbs :items="[['Projetos', '#/'], [project.name]]" />
      <section class="card panel list">
        <header class="panel-head">
          <div class="ph-title">
            <AvatarBadge :name="project.name" cls="lg" />
            <div>
              <h1>{{ project.name }}</h1>
              <div v-if="project.description" class="lead">{{ project.description }}</div>
              <div class="meta">
                <span v-if="project.repo" class="chip mono"><AppIcon name="book" />{{ project.repo }}</span>
                <span v-else class="chip"><AppIcon name="book" />Qualquer repositório</span>
                <span class="chip"><AppIcon name="users" />{{ members }} {{ members === 1 ? 'membro' : 'membros' }}</span>
              </div>
            </div>
          </div>
          <div v-if="session.isAdmin" class="actions">
            <button class="btn" @click="settings = true"><AppIcon name="sliders" />Configurações</button>
          </div>
        </header>
        <nav class="tabs">
          <a class="tab" :class="{ active: tab === 'pipelines' }" :href="`#/projects/${project.id}`"><AppIcon name="rocket" />Pipelines <span class="count">{{ pipes.length }}</span></a>
          <a class="tab" :class="{ active: tab === 'activity' }" :href="`#/projects/${project.id}/activity`"><AppIcon name="activity" />Atividade</a>
        </nav>
        <ActivityFeed v-if="tab === 'activity'" :project-id="project.id" />
        <template v-else>
          <header class="list-head">
            <h2>Pipelines <span v-if="pipes.length" class="count">{{ pipes.length }}</span></h2>
            <div v-if="session.isAdmin" class="actions">
              <button class="btn sm" @click="importing = true"><AppIcon name="download" cls="sm" />Importar</button>
              <button class="btn sm primary" @click="openNewPipe"><AppIcon name="plus" cls="sm" />Novo pipeline</button>
            </div>
          </header>
          <template v-if="pipes.length">
            <div v-for="p in pipes" :key="p.id" class="lrow prow click" @click="openPipe($event, p)">
              <StatusIcon :status="catalog.lastRun[p.id]?.status" :warn="hasSuppressed(catalog.lastRun[p.id])" />
              <div style="min-width: 0">
                <div class="name">{{ p.name }}</div>
                <div class="chips"><span class="chip mono"><AppIcon name="branch" />{{ p.branch }}</span><TriggerChip :trigger="p.trigger" /><span v-if="p.schedule" class="chip" :title="`Agendado: ${describeSchedule(p.schedule) ?? p.schedule}`"><AppIcon name="clock" />Agendado</span><span v-if="p.disabled" class="chip off">Desligado</span><span v-if="p.paused_at" class="chip off" title="Push e agendamento pausados após falhas seguidas">Pausado</span><a v-if="p.site_url" class="chip" :href="p.site_url" target="_blank" rel="noopener noreferrer" title="Abrir site" @click.stop><AppIcon name="external" />Site</a></div>
                <div v-if="p.next_run_at" class="nextrun">Próximo: {{ fmtDate(p.next_run_at) }}</div>
              </div>
              <div class="last">
                <template v-if="catalog.lastRun[p.id]">
                  <div>
                    <a :href="'#/runs/' + catalog.lastRun[p.id].id"><b>#{{ catalog.lastRun[p.id].number }}</b></a> · {{ hasSuppressed(catalog.lastRun[p.id]) ? 'Sucesso com aviso' : STATUS_PT[catalog.lastRun[p.id].status] || catalog.lastRun[p.id].status }} · <RelTime :at="catalog.lastRun[p.id].started_at || catalog.lastRun[p.id].created_at" />
                  </div>
                  <div class="by">{{ catalog.lastRun[p.id].triggered_by ? 'por ' + catalog.lastRun[p.id].triggered_by : (RUN_TRIGGER_PT[catalog.lastRun[p.id].trigger] || catalog.lastRun[p.id].trigger) }}</div>
                </template>
                <span v-else class="muted">Nunca executado</span>
              </div>
              <div class="dur">
                <template v-if="catalog.lastRun[p.id]">
                  <AppIcon name="timer" cls="sm" /><LiveDuration :started-at="catalog.lastRun[p.id].started_at" :finished-at="catalog.lastRun[p.id].finished_at" :status="catalog.lastRun[p.id].status" />
                </template>
              </div>
              <div class="actions">
                <button v-if="canRun(p)" class="btn sm" :disabled="running === p.id || p.disabled" :title="p.disabled ? 'O pipeline está desligado.' : undefined" @click="run(p)"><AppIcon name="play" cls="sm" />Executar</button>
              </div>
            </div>
          </template>
          <EmptyState v-else icon="rocket" title="Nenhum pipeline neste projeto" text="Um pipeline é uma sequência de ações (comandos, avisos) que roda a cada deploy.">
            <button v-if="session.isAdmin" class="btn primary" @click="openNewPipe"><AppIcon name="plus" />Criar pipeline</button>
          </EmptyState>
        </template>
      </section>
      <ProjectModal v-if="settings" :project="project" @close="closeSettings" />
      <PipelineSettingsModal v-if="newPipe" :pipeline="null" :project-id="id" @close="newPipe = false" />
      <ImportPipelineModal v-if="importing" :project-id="id" @imported="onImported" @close="importing = false" />
      <RunModal v-if="runPipe" :pipeline="runPipe" @close="runPipe = null" />
    </div>
  </PageState>
</template>

<style scoped>
.chips .chip.off .i { color: var(--warn); }
.nextrun { margin-top: 3px; font-size: 12px; color: var(--muted); }
</style>
