<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, ref } from 'vue';
import { useRouter } from 'vue-router';
import { api, errMsg, toastApiError, tryApi } from '@/api/client';
import type { Action, ActionGroup, DeployTarget, Pipeline, PipelineInput, Run } from '@/api/types';
import { toPipelineInput } from '@/lib/pipelineInput';
import { canManage, canRun } from '@/lib/access';
import ActionGroupBox from '@/components/pipelines/ActionGroup.vue';
import ActionModal from '@/components/pipelines/ActionModal.vue';
import PipelineSettingsModal from '@/components/pipelines/PipelineSettingsModal.vue';
import RunModal from '@/components/pipelines/RunModal.vue';
import TargetsModal from '@/components/pipelines/TargetsModal.vue';
import { hasBranchPattern } from '@/lib/branch';
import AppIcon from '@/components/ui/AppIcon.vue';
import AvatarBadge from '@/components/ui/AvatarBadge.vue';
import BreadCrumbs from '@/components/ui/BreadCrumbs.vue';
import EmptyState from '@/components/ui/EmptyState.vue';
import LiveDuration from '@/components/ui/LiveDuration.vue';
import PageState from '@/components/ui/PageState.vue';
import RelTime from '@/components/ui/RelTime.vue';
import StatusPill from '@/components/ui/StatusPill.vue';
import TriggerChip from '@/components/ui/TriggerChip.vue';
import { confirmDialog } from '@/lib/confirm';
import { fmtDate, hasSuppressed, isFinal, RUN_TRIGGER_PT } from '@/lib/format';
import { describe as describeSchedule, formatNextRun } from '@/lib/cron';
import type { IconName } from '@/lib/icons';
import { useServerEvents } from '@/lib/realtime';
import { toast } from '@/lib/toast';
import { useCatalogStore } from '@/stores/catalog';

const props = defineProps<{ id: number; tab: 'actions' | 'runs' }>();
const router = useRouter();
const catalog = useCatalogStore();

const loading = ref(true);
const error = ref<unknown>(null);
const pipeline = ref<Pipeline | null>(null);
const runs = ref<Run[]>([]);
const running = ref(false);
const resuming = ref(false);
const exporting = ref(false);
const importWarnings = (window.history.state?.pipelineImportWarnings ?? []) as string[];
const showSettings = ref(false);
const showRun = ref(false);
const editor = ref<{ group: ActionGroup; index: number; editing: boolean } | null>(null);
const curGroup = ref<ActionGroup>('actions');
const targets = ref<DeployTarget[]>([]);
const showTargets = ref(false);

const GROUPS: { group: ActionGroup; title: string; subtitle: string; icon: IconName; emptyMsg: string }[] = [
  { group: 'actions', title: 'Ao executar', subtitle: 'Rodam em ordem a cada execução.', icon: 'play', emptyMsg: 'Este pipeline ainda não tem ações.' },
  { group: 'on_failure', title: 'Em caso de falha', subtitle: 'Rodam se alguma ação acima falhar. Bom lugar para avisar a equipe.', icon: 'x', emptyMsg: 'Nada roda quando o deploy falha.' },
  { group: 'on_success', title: 'Em caso de sucesso', subtitle: 'Rodam se todas as ações acima terminarem bem.', icon: 'check', emptyMsg: 'Nada roda quando o deploy dá certo.' },
  { group: 'on_recovery', title: 'Voltou ao normal', subtitle: 'Rodam quando este deploy deu certo e o anterior tinha falhado.', icon: 'retry', emptyMsg: 'Nada roda quando o deploy volta a funcionar.' },
  { group: 'on_suppressed', title: 'Ao ignorar erro', subtitle: 'Rodam no fim quando a execução deu certo, mas alguma ação falhou e estava configurada para seguir em caso de falha.', icon: 'alert', emptyMsg: 'Nada roda quando um erro é ignorado.' },
  { group: 'on_cancel', title: 'Ao cancelar', subtitle: 'Rodam quando a execução é cancelada ou a aprovação é rejeitada.', icon: 'stop', emptyMsg: 'Nada roda quando a execução é cancelada.' },
  { group: 'on_waiting', title: 'Aguardando aprovação', subtitle: 'Rodam quando a execução para esperando uma aprovação (ex.: avisar quem aprova).', icon: 'clock', emptyMsg: 'Nada roda quando a execução aguarda aprovação.' },
];

const project = computed(() => (pipeline.value ? catalog.projectOf(pipeline.value.project_id) : undefined));
const lr = computed(() => catalog.lastRun[props.id]);
const mayRun = computed(() => canRun(pipeline.value));
const mayManage = computed(() => canManage(pipeline.value));
const nActions = computed(() => {
  const p = pipeline.value;
  return p ? (p.actions || []).length + (p.on_failure || []).length + (p.on_success || []).length + (p.on_recovery || []).length + (p.on_cancel || []).length + (p.on_waiting || []).length + (p.on_suppressed || []).length : 0;
});

async function load() {
  try {
    const [p] = await Promise.all([api<Pipeline>('GET', `/api/pipelines/${props.id}`), catalog.ensureBase()]);
    let rs: Run[] | null = null;
    if (props.tab === 'runs') rs = (await api<Run[]>('GET', `/api/runs?pipeline=${props.id}&limit=100`)) || [];
    pipeline.value = p;
    const i = catalog.pipelines.findIndex(x => x.id === p.id);
    if (i >= 0) catalog.pipelines[i] = p;
    if (rs) runs.value = rs;
    if (rs && rs[0]) catalog.lastRun[props.id] = rs[0];
    else if (!catalog.lastRun[props.id]) await catalog.loadLastRuns();
    error.value = null;
  } catch (e) {
    if (loading.value) error.value = e;
  } finally {
    loading.value = false;
  }
}
onMounted(load);

/** Destinos de envio (SFTP/Copiar) e o ultimo envio de cada um; falha aqui nao derruba a tela. */
async function loadTargets() {
  try {
    targets.value = (await api<DeployTarget[]>('GET', `/api/pipelines/${props.id}/targets`)) || [];
  } catch {
    /* mantem a lista anterior */
  }
}
onMounted(loadTargets);
let targetsTimer: ReturnType<typeof setTimeout> | undefined;
const reloadTargetsSoon = () => { clearTimeout(targetsTimer); targetsTimer = setTimeout(loadTargets, 400); };
onBeforeUnmount(() => clearTimeout(targetsTimer));

let timer: ReturnType<typeof setTimeout> | undefined;
const reloadSoon = () => { clearTimeout(timer); timer = setTimeout(load, 200); };
onBeforeUnmount(() => clearTimeout(timer));

useServerEvents(ev => {
  // Execucao agendada: o servidor recalculou next_run_at, entao recarrega o pipeline.
  if (ev.type === 'run_created' && ev.run.trigger === 'schedule' && ev.run.pipeline_id === props.id) load();
  else if (ev.type === 'run_created' && ev.run.pipeline_id === props.id && props.tab === 'runs') reloadSoon();
  else if (ev.type === 'run_status' && ev.pipeline_id === props.id) {
    // Destinos so mudam no fim da execucao: nos passos intermediarios nao vale outro GET.
    if (isFinal(ev.status)) reloadTargetsSoon();
    if (props.tab === 'runs') reloadSoon();
  }
  else if (ev.type === 'pipeline_changed' && ev.pipeline_id === props.id) load();
  else if (ev.type === 'reconnected') load();
});

async function exportPipeline() {
  if (!pipeline.value || exporting.value) return;
  exporting.value = true;
  try {
    const response = await fetch(`/api/pipelines/${pipeline.value.id}/export`, { credentials: 'same-origin' });
    if (!response.ok) {
      const body = await response.json().catch(() => null);
      throw new Error(body?.error || `Falha ao exportar (HTTP ${response.status})`);
    }
    const disposition = response.headers.get('Content-Disposition');
    const filename = disposition?.match(/filename="([^"]+)"/i)?.[1] ?? 'pipeline.json';
    const url = URL.createObjectURL(await response.blob());
    const link = document.createElement('a');
    link.href = url;
    link.download = filename;
    link.click();
    setTimeout(() => URL.revokeObjectURL(url), 1000);
  } catch (error) {
    toast(errMsg(error), 'error');
  } finally {
    exporting.value = false;
  }
}

async function run() {
  const p = pipeline.value;
  if (!p || !canRun(p) || p.disabled || running.value) return;
  if (p.require_comment || hasBranchPattern(p.branch)) {
    showRun.value = true;
    return;
  }
  running.value = true;
  const r = await tryApi<Run>('POST', `/api/pipelines/${p.id}/run`);
  running.value = false;
  if (r) router.push(`/runs/${r.id}`);
}

async function resume() {
  const id = props.id;
  resuming.value = true;
  try {
    const resumed = await tryApi<Pipeline>('POST', `/api/pipelines/${id}/resume`);
    if (!resumed) return;
    if (props.id === id) pipeline.value = resumed;
    const i = catalog.pipelines.findIndex(x => x.id === id);
    if (i >= 0) catalog.pipelines[i] = resumed;
    toast('Disparo automático retomado.');
  } finally {
    resuming.value = false;
  }
}

function pipelineInput(p: Pipeline, group: ActionGroup, list: Action[]): PipelineInput {
  return toPipelineInput(p, { [group]: list });
}
async function saveGroup(group: ActionGroup, list: Action[]): Promise<boolean> {
  const p = pipeline.value;
  if (!p) return false;
  const saved = await api<Pipeline>('PUT', `/api/pipelines/${p.id}`, pipelineInput(p, group, list));
  pipeline.value = saved;
  const i = catalog.pipelines.findIndex(x => x.id === saved.id);
  if (i >= 0) catalog.pipelines[i] = saved;
  return true;
}

async function saveGroupWithToast(group: ActionGroup, list: Action[]): Promise<boolean> {
  try {
    return await saveGroup(group, list);
  } catch (error) {
    toastApiError(error);
    return false;
  }
}

/** Grava mover/ligar uma vez de cada vez: a resposta de uma gravacao antiga nao sobrescreve a nova. */
let saveChain: Promise<unknown> = Promise.resolve();
let saveSeq = 0;
const busy = ref(false);
function saveQueued(group: ActionGroup, list: Action[]): Promise<boolean> {
  const seq = ++saveSeq;
  busy.value = true;
  const task = saveChain.then(async () => {
    const p = pipeline.value;
    if (!p) return false;
    try {
      const saved = await api<Pipeline>('PUT', `/api/pipelines/${p.id}`, pipelineInput(p, group, list));
      if (seq !== saveSeq) return false; // outra gravacao mais nova ja foi pedida: descarta esta resposta
      pipeline.value = saved;
      const i = catalog.pipelines.findIndex(x => x.id === saved.id);
      if (i >= 0) catalog.pipelines[i] = saved;
      return true;
    } catch (error) {
      toastApiError(error);
      return false;
    }
  });
  saveChain = task.catch(() => {});
  void task.finally(() => { if (seq === saveSeq) busy.value = false; });
  return task;
}

const listOf = (g: ActionGroup) => (pipeline.value ? pipeline.value[g] || [] : []);
const shownGroup = computed(() => GROUPS.find(g => g.group === curGroup.value) || GROUPS[0]);
const nVars = computed(() => (pipeline.value?.env || []).length);
const ALL_GROUPS: ActionGroup[] = ['actions', 'on_failure', 'on_success', 'on_recovery', 'on_cancel', 'on_waiting', 'on_suppressed'];
const actionNames = computed(() => ALL_GROUPS.flatMap(g => listOf(g).map(a => a.name.trim()).filter(Boolean)));
/** Tem acao que envia arquivos com registro por destino (SFTP, FTP, ou Copiar com "so o que mudou"). */
const hasDeploys = computed(() => targets.value.length > 0 || ALL_GROUPS.some(g => listOf(g).some(a =>
  a.kind === 'sftp' || a.kind === 'ftp' || (a.kind === 'copy' && a.params?.changed_only === 'true'))));
function openSettings() {
  if (mayManage.value) showSettings.value = true;
}

async function delAction(group: ActionGroup, i: number) {
  const list = listOf(group);
  if (await confirmDialog({ title: 'Remover ação?', message: `A ação "${list[i].name}" sai do pipeline.`, confirm: 'Remover' })
    && await saveGroupWithToast(group, list.filter((_, k) => k !== i))) toast('Ação removida.');
}
function moveAction(group: ActionGroup, i: number, dir: -1 | 1) {
  if (busy.value) return;
  const list = listOf(group);
  const j = i + dir;
  if (j < 0 || j >= list.length) return;
  const a = list.slice();
  [a[i], a[j]] = [a[j], a[i]];
  void saveQueued(group, a);
}

async function toggleAction(group: ActionGroup, i: number) {
  if (busy.value) return;
  const list = listOf(group).slice();
  const action = list[i];
  if (!action) return;
  const disabled = !action.disabled;
  list[i] = { ...action, disabled };
  if (await saveQueued(group, list)) toast(disabled ? 'Ação desligada.' : 'Ação ligada.');
}

function go(ev: MouseEvent, id: number) {
  if ((ev.target as HTMLElement).closest('a,button,input,label')) return;
  router.push(`/runs/${id}`);
}
</script>

<template>
  <PageState :loading="loading" :error="error">
    <div v-if="pipeline" class="page">
      <BreadCrumbs :items="[['Projetos', '#/'], [project ? project.name : 'Projeto', `#/projects/${pipeline.project_id}`], [pipeline.name]]" />
      <section class="card panel">
        <header class="panel-head">
          <div class="ph-title">
            <h1>{{ pipeline.name }}</h1>
            <a v-if="lr" :href="`#/runs/${lr.id}`" title="Última execução"><StatusPill :status="lr.status" :warn="hasSuppressed(lr)" /></a>
            <span v-if="pipeline.disabled" class="chip off">Desligado</span>
            <span v-if="pipeline.paused_at" class="chip off" title="Push e agendamento pausados após falhas seguidas">Pausado</span>
            <span v-if="pipeline.access === 'view'" class="chip">Só visualização</span>
          </div>
          <div class="actions">
            <a v-if="pipeline.site_url" class="btn icon" :href="pipeline.site_url" target="_blank" rel="noopener noreferrer" title="Abrir site"><AppIcon name="external" /></a>
            <button v-if="mayManage" class="btn icon" :disabled="exporting" title="Exportar pipeline" @click="exportPipeline"><AppIcon name="download" /></button>
            <button v-if="mayManage" class="btn" @click="showSettings = true"><AppIcon name="sliders" />Configurações</button>
            <button v-if="mayRun" class="btn" :disabled="running || pipeline.disabled" @click="showRun = true">Executar com opções</button>
            <button v-if="mayRun" class="btn primary" :disabled="running || pipeline.disabled" :title="pipeline.disabled ? 'O pipeline está desligado.' : undefined" @click="run"><AppIcon name="play" />Executar</button>
          </div>
        </header>
        <div v-if="pipeline.paused_at" class="panel-note pause-note" role="status">
          <div>
            <strong>Disparo automático pausado</strong> depois de {{ pipeline.paused_failures }} falhas seguidas
            <template v-if="pipeline.paused_run_id">(última: <a :href="`#/runs/${pipeline.paused_run_id}`">execução #{{ pipeline.paused_run_number }}</a>, {{ fmtDate(pipeline.paused_at) }})</template>.
            Push e agendamento não disparam este pipeline. Executar continua funcionando, e uma execução com sucesso retoma sozinha.
          </div>
          <button v-if="mayManage" class="btn sm" :disabled="resuming" @click="resume"><AppIcon name="play" cls="sm" />Retomar</button>
        </div>
        <nav class="tabs">
          <a class="tab" :class="{ active: tab === 'actions' }" :href="`#/pipelines/${pipeline.id}`"><AppIcon name="terminal" />Ações <span class="count">{{ nActions }}</span></a>
          <a class="tab" :class="{ active: tab === 'runs' }" :href="`#/pipelines/${pipeline.id}/runs`"><AppIcon name="clockBack" />Execuções<template v-if="lr"> <span class="count">{{ lr.number }}</span></template></a>
        </nav>

        <div v-if="tab === 'actions'" class="panel-body">
          <div v-if="mayManage && importWarnings.length" class="panel-note" role="status">
            <strong>Avisos da importação</strong>
            <ul><li v-for="(warning, index) in importWarnings" :key="index">{{ warning }}</li></ul>
          </div>
          <div class="pfacts">
            <component :is="mayManage ? 'button' : 'div'" class="fact" :title="mayManage ? 'Abrir configurações' : undefined" @click="openSettings">
              <span class="fact-k">Gatilho</span>
              <span class="fact-v"><span class="chip mono"><AppIcon name="branch" />{{ pipeline.branch }}</span><TriggerChip :trigger="pipeline.trigger" /></span>
            </component>
            <component :is="mayManage ? 'button' : 'div'" class="fact" :title="mayManage ? 'Abrir configurações' : undefined" @click="openSettings">
              <span class="fact-k">Agendamento</span>
              <span v-if="pipeline.schedule" class="fact-v" :title="`cron: ${pipeline.schedule}`"><AppIcon name="clock" cls="sm" />{{ describeSchedule(pipeline.schedule) ?? pipeline.schedule }}</span>
              <span v-if="pipeline.schedule && pipeline.next_run_at" class="fact-sub">Próxima: {{ formatNextRun(pipeline.next_run_at) }}</span>
              <span v-else class="fact-v none">Sem agendamento</span>
            </component>
            <component :is="mayManage ? 'button' : 'div'" class="fact" :title="mayManage ? 'Abrir configurações' : pipeline.workdir || undefined" @click="openSettings">
              <span class="fact-k">Pasta de trabalho</span>
              <span v-if="pipeline.workdir" class="fact-v"><span class="path" :title="pipeline.workdir">{{ pipeline.workdir }}</span></span>
              <span v-else class="fact-v none">Pasta padrão</span>
            </component>
            <component :is="mayManage ? 'button' : 'div'" class="fact" :title="mayManage ? 'Abrir configurações' : undefined" @click="openSettings">
              <span class="fact-k">Variáveis</span>
              <span v-if="nVars" class="fact-v"><AppIcon name="lock" cls="sm" />{{ nVars }} {{ nVars === 1 ? 'variável' : 'variáveis' }}</span>
              <span v-else class="fact-v none">Nenhuma própria</span>
            </component>
            <button v-if="hasDeploys" class="fact" title="Ver o que cada destino já recebeu" @click="showTargets = true">
              <span class="fact-k">Destinos</span>
              <span v-if="targets.length" class="fact-v"><AppIcon name="rocket" cls="sm" />{{ targets.length }} · último envio&nbsp;<RelTime :at="targets[0].updated_at" /></span>
              <span v-else class="fact-v none">Nenhum envio ainda</span>
            </button>
          </div>

          <div class="gtabs" role="tablist">
            <button
              v-for="g in GROUPS" :key="g.group" class="gtab" :class="[g.group, { active: curGroup === g.group, empty: !listOf(g.group).length }]"
              role="tab" :aria-selected="curGroup === g.group" @click="curGroup = g.group"
            >
              <AppIcon :name="g.icon" />{{ g.title }}<span v-if="listOf(g.group).length" class="count">{{ listOf(g.group).length }}</span>
            </button>
          </div>
          <ActionGroupBox
            v-bind="shownGroup" :key="shownGroup.group" :list="listOf(shownGroup.group)" :admin="mayManage" :targets="targets" :busy="busy" :action-names="actionNames"
            @add="pos => (editor = { group: shownGroup.group, index: pos, editing: false })"
            @edit="i => (editor = { group: shownGroup.group, index: i, editing: true })"
            @del="i => delAction(shownGroup.group, i)"
            @move="(i, d) => moveAction(shownGroup.group, i, d)"
            @toggle="i => toggleAction(shownGroup.group, i)"
          />
        </div>

        <EmptyState v-else-if="!runs.length" icon="clockBack" title="Nenhuma execução ainda" text="Clique em Executar para rodar o pipeline pela primeira vez." />
        <div v-else class="table-wrap">
          <table class="tbl">
            <thead><tr><th style="width: 60px">#</th><th>Status</th><th>Commit</th><th>Disparo</th><th>Início</th><th class="r">Duração</th></tr></thead>
            <tbody>
              <tr v-for="r in runs" :key="r.id" class="click" @click="go($event, r.id)">
                <td class="num">#{{ r.number }}</td>
                <td><StatusPill :status="r.status" :warn="hasSuppressed(r)" /></td>
                <td>
                  <div v-if="r.commit || (hasBranchPattern(pipeline.branch) && r.branch)" class="commit">
                    <span v-if="hasBranchPattern(pipeline.branch) && r.branch" class="chip mono"><AppIcon name="branch" />{{ r.branch }}</span>
                    <template v-if="r.commit">
                      <span class="chip mono"><AppIcon name="commit" />{{ String(r.commit).slice(0, 7) }}</span><span>{{ r.commit_message || '' }}</span>
                    </template>
                  </div>
                  <span v-else class="muted">—</span>
                </td>
                <td><div class="ucell">
                  <AvatarBadge v-if="r.triggered_by" :name="r.triggered_by" cls="round xs" />
                  <div><b style="font-weight: 550">{{ r.triggered_by || '—' }}</b><span style="font-family: var(--sans)">{{ RUN_TRIGGER_PT[r.trigger] || r.trigger }}</span></div>
                </div></td>
                <td><RelTime :at="r.started_at || r.created_at" /></td>
                <td class="r num"><LiveDuration :started-at="r.started_at" :finished-at="r.finished_at" :status="r.status" /></td>
              </tr>
            </tbody>
          </table>
        </div>
      </section>
    </div>

    <ActionModal
      v-if="editor && pipeline" :group="editor.group" :list="listOf(editor.group)" :index="editor.index" :editing="editor.editing"
      :project-id="pipeline.project_id" :action-names="actionNames" :save="saveGroup" @close="editor = null"
    />
    <PipelineSettingsModal v-if="showSettings && pipeline" :pipeline="pipeline" @close="showSettings = false; load()" />
    <RunModal v-if="showRun && pipeline" :pipeline="pipeline" @close="showRun = false" />
    <TargetsModal v-if="showTargets && pipeline" :pipeline-id="pipeline.id" :targets="targets" :admin="mayManage" @changed="loadTargets" @close="showTargets = false" />
  </PageState>
</template>

<style scoped>
.pause-note { display: flex; gap: 12px; align-items: center; justify-content: space-between; margin: 0 16px 12px; }
</style>

