<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, ref, watch } from 'vue';
import { useRouter } from 'vue-router';
import { api, tryApi } from '@/api/client';
import type { ApproveInput, LogLine, Pipeline, Run } from '@/api/types';
import AppIcon from '@/components/ui/AppIcon.vue';
import BreadCrumbs from '@/components/ui/BreadCrumbs.vue';
import LiveDuration from '@/components/ui/LiveDuration.vue';
import PageState from '@/components/ui/PageState.vue';
import StatusIcon from '@/components/ui/StatusIcon.vue';
import StatusPill from '@/components/ui/StatusPill.vue';
import RunChanges from '@/components/runs/RunChanges.vue';
import RunLog from '@/components/runs/RunLog.vue';
import RunSteps from '@/components/runs/RunSteps.vue';
import RunValues from '@/components/runs/RunValues.vue';
import RetryModal from '@/components/runs/RetryModal.vue';
import { confirmDialog } from '@/lib/confirm';
import { canRun } from '@/lib/access';
import { fmtDate, hasSuppressed, RUN_TRIGGER_PT, STATUS_PT } from '@/lib/format';
import { hasBranchPattern } from '@/lib/branch';
import { useServerEvents } from '@/lib/realtime';
import { toast } from '@/lib/toast';
import { useCatalogStore } from '@/stores/catalog';

const props = defineProps<{ id: number }>();
const router = useRouter();
const catalog = useCatalogStore();

const loading = ref(true);
const error = ref<unknown>(null);
const run = ref<Run | null>(null);
const suppressedNames = computed(() => (run.value?.steps || []).filter(s => s.suppressed).map(s => s.name));
const fetchedPipe = ref<Pipeline | null>(null);
const selStep = ref<number | null>(null);
const userPicked = ref(false);
const tab = ref<'log' | 'changes' | 'values'>('log');
const changeCount = ref<number | null>(null);
const logRef = ref<InstanceType<typeof RunLog> | null>(null);
const changesRef = ref<InstanceType<typeof RunChanges> | null>(null);
const waitingStep = computed(() => run.value?.status === 'waiting'
  ? run.value.steps.find(step => step.status === 'waiting')
  : undefined);
const approvalPrefix = 'Aguardando aprovação:';
const approvalQuestion = ref('');
const approvalComment = ref('');
const deciding = ref(false);
const showRetry = ref(false);

watch([() => run.value?.id, () => waitingStep.value?.index], async ([id, index], _, onCleanup) => {
  approvalQuestion.value = '';
  approvalComment.value = '';
  if (id == null || index == null) return;
  let current = true;
  onCleanup(() => { current = false; });
  try {
    const pageSize = 5000;
    let from = 0;
    let question = '';
    while (current) {
      const lines = await api<LogLine[]>('GET', `/api/runs/${id}/steps/${index}/logs?from=${from}&limit=${pageSize}`);
      if (!current) return;
      for (const line of lines) {
        if (line.text.startsWith(approvalPrefix)) question = line.text.slice(approvalPrefix.length).trim();
      }
      if (lines.length < pageSize) break;
      from = lines[lines.length - 1]!.seq + 1;
    }
    approvalQuestion.value = question;
  } catch {
    // O nome do passo continua disponivel mesmo se o log falhar.
  }
});

async function decideApproval(approve: boolean) {
  const r = run.value;
  if (r?.status !== 'waiting' || !mayRun.value || deciding.value) return;
  deciding.value = true;
  try {
    const body: ApproveInput = { approve, comment: approvalComment.value.trim() || undefined };
    const result = await tryApi<null>('POST', `/api/runs/${r.id}/approve`, body);
    if (result !== undefined) toast(approve ? 'Execução aprovada.' : 'Execução rejeitada.');
    await load(true);
  } finally {
    deciding.value = false;
  }
}

// Passo que a tela mostra: o escolhido; senao o que roda, o que falhou ou o ultimo que andou.
function pickStep(): number | null {
  const r = run.value;
  if (!r || !r.steps.length) return null;
  if (userPicked.value && selStep.value != null && r.steps.some(s => s.index === selStep.value)) return selStep.value;
  if (waitingStep.value) return waitingStep.value.index;
  const running = r.steps.find(s => s.status === 'running');
  if (running) return running.index;
  const failed = r.steps.find(s => s.status === 'failed' && (s.group || 'main') === 'main');
  if (failed && r.status === 'failed') return failed.index;
  let last: number | null = null;
  for (const s of r.steps) if (s.status !== 'queued' && s.status !== 'skipped') last = s.index;
  return last != null ? last : r.steps[0].index;
}

function selectStep(i: number | null, picked: boolean) {
  if (picked) userPicked.value = true;
  selStep.value = i;
}

async function load(silent = false) {
  try {
    const r = await api<Run>('GET', `/api/runs/${props.id}`);
    await catalog.ensureBase();
    if (!catalog.pipeOf(r.pipeline_id)) {
      try { fetchedPipe.value = await api<Pipeline>('GET', `/api/pipelines/${r.pipeline_id}`); }
      catch { /* a execução continua legível mesmo que o pipeline não esteja acessível */ }
    }
    const prevId = run.value?.id;
    run.value = r;
    catalog.currentPipelineId = r.pipeline_id;
    if (prevId !== r.id) { selStep.value = null; userPicked.value = false; }
    selStep.value = pickStep();
    error.value = null;
  } catch (e) {
    if (!silent) error.value = e;
  } finally {
    loading.value = false;
  }
}
onMounted(() => load());
onBeforeUnmount(() => { catalog.currentPipelineId = null; clearTimeout(refetchTimer); });

let refetchTimer: ReturnType<typeof setTimeout> | undefined;
function refetchRun() {
  clearTimeout(refetchTimer);
  refetchTimer = setTimeout(async () => {
    if (!run.value) return;
    try {
      const r = await api<Run>('GET', `/api/runs/${run.value.id}`);
      if (!run.value || r.id !== run.value.id) return;
      run.value = r;
      if (!userPicked.value) { const n = pickStep(); if (n !== selStep.value) selectStep(n, false); }
    } catch { /* ignora */ }
  }, 150);
}

useServerEvents(ev => {
  const r = run.value;
  switch (ev.type) {
    case 'run_status':
      if (r && r.id === ev.run_id) { r.status = ev.status; refetchRun(); }
      break;
    case 'step_status':
      if (r && r.id === ev.run_id) {
        const st = r.steps.find(s => s.index === ev.step);
        if (st) { st.status = ev.status; st.exit_code = ev.exit_code; }
        if (!userPicked.value && ev.status === 'running') selectStep(ev.step, false);
        refetchRun();
      }
      break;
    case 'log':
      logRef.value?.applyLine(ev.line);
      break;
    case 'run_changes':
      if (r && r.id === ev.run_id) { void changesRef.value?.reload(); refetchRun(); }
      break;
    case 'reconnected':
      logRef.value?.reset();
      void changesRef.value?.reload();
      void load(true);
      break;
  }
});

const pipe = computed(() => (run.value ? catalog.pipeOf(run.value.pipeline_id) ?? fetchedPipe.value ?? undefined : undefined));
const mayRun = computed(() => !!pipe.value && canRun(pipe.value));
// Runs de antes do branch por run: mostra o branch fixo do pipeline (padrao com coringa nao diz qual foi).
const runBranch = computed(() => {
  if (run.value?.branch) return run.value.branch;
  const spec = pipe.value?.branch?.trim();
  return spec && !hasBranchPattern(spec) ? spec : '';
});
const project = computed(() => (pipe.value ? catalog.projectOf(pipe.value.project_id) : undefined));
// em andamento (inclui a espera por aprovacao, que tambem pode ser cancelada)
const active = computed(() => run.value?.status === 'queued' || run.value?.status === 'running' || run.value?.status === 'waiting');
const done = computed(() => run.value ? run.value.steps.filter(s => s.status !== 'queued' && s.status !== 'running' && s.status !== 'waiting').length : 0);
const crumbs = computed<[string, string?][]>(() => {
  const r = run.value!;
  const p = pipe.value;
  return [['Projetos', '#/'], [project.value ? project.value.name : 'Projeto', p ? `#/projects/${p.project_id}` : '#/'],
    [p ? p.name : 'Pipeline', `#/pipelines/${r.pipeline_id}`], ['Execução #' + r.number]];
});

async function cancelRun() {
  if (!run.value || !mayRun.value) return;
  if (await confirmDialog({ title: 'Cancelar execução?', message: 'O comando em andamento é interrompido e os próximos passos não rodam.', confirm: 'Cancelar execução' })) {
    await tryApi('POST', `/api/runs/${run.value.id}/cancel`);
  }
}
async function retryRun() {
  if (!run.value || !mayRun.value) return;
  // Pipeline que exige comentario: sem comentario na execucao original, pede um antes (o servidor responderia 409).
  if (pipe.value?.require_comment && !run.value.comment?.trim()) {
    showRetry.value = true;
    return;
  }
  const nr = await tryApi<Run>('POST', `/api/runs/${run.value.id}/retry`);
  if (nr) void router.push('/runs/' + nr.id);
}
</script>

<template>
  <PageState :loading="loading" :error="error">
    <div v-if="run" class="page wide">
      <BreadCrumbs :items="crumbs" />
      <section class="card panel">
        <div class="hero">
          <div class="row1">
            <StatusIcon :status="run.status" :warn="hasSuppressed(run)" cls="lg" />
            <h1><span class="num">#{{ run.number }}</span><a :href="`#/pipelines/${run.pipeline_id}`" style="color:inherit">{{ pipe ? pipe.name : 'Pipeline ' + run.pipeline_id }}</a><StatusPill :status="run.status" :warn="hasSuppressed(run)" cls="lg" /><span v-if="pipe?.access === 'view'" class="chip">Só visualização</span></h1>
            <div class="actions">
              <button v-if="active && mayRun" class="btn danger" @click="cancelRun"><AppIcon name="stop" />Cancelar</button>
              <button v-if="mayRun" class="btn" :class="{ primary: !active }" @click="retryRun"><AppIcon name="retry" />Executar novamente</button>
            </div>
          </div>
          <div class="facts">
            <span><AppIcon :name="run.trigger === 'push' ? 'zap' : run.trigger === 'retry' ? 'retry' : 'hand'" /><b>{{ RUN_TRIGGER_PT[run.trigger] || run.trigger }}</b>{{ run.triggered_by ? ' por ' + run.triggered_by : '' }}</span>
            <span v-if="runBranch"><AppIcon name="branch" /><b style="font-family:var(--mono);font-weight:500">{{ runBranch }}</b></span>
            <span v-if="run.commit"><AppIcon name="commit" /><b style="font-family:var(--mono);font-weight:500">{{ String(run.commit).slice(0, 7) }}</b> {{ run.commit_message || '' }}</span>
            <span><AppIcon name="clock" />{{ fmtDate(run.started_at || run.created_at) }}</span>
            <span><AppIcon name="timer" /><b><LiveDuration :started-at="run.started_at" :finished-at="run.finished_at" :status="run.status" /></b></span>
            <span><AppIcon name="check" />{{ done }} de {{ run.steps.length }} passos</span>
          </div>
          <div class="segbar"><i v-for="s in run.steps" :key="s.index" :class="[s.status, { warn: s.suppressed }]" :title="`${s.name}: ${s.suppressed ? 'Erro ignorado' : STATUS_PT[s.status] || s.status}`" /></div>
          <p v-if="run.comment" class="hint runcomment">Comentário: {{ run.comment }}</p>
          <p v-if="run.timed_out" class="hint timedout"><AppIcon name="timer" cls="sm" /> Tempo limite da execução esgotado: a ação em andamento foi interrompida e a execução falhou.</p>
          <p v-if="suppressedNames.length" class="hint warnline"><AppIcon name="alert" cls="sm" /> Erro ignorado em: {{ suppressedNames.join(', ') }}</p>
          <div v-if="run.run_vars?.length" class="runvars" title="Variáveis deste run">
            <span v-for="v in run.run_vars" :key="v.key" class="chip mono">{{ v.key }}={{ v.value }}</span>
          </div>
          <p v-if="run.approved_by" class="hint">Decidido por {{ run.approved_by }}<template v-if="run.approved_at"> em {{ fmtDate(run.approved_at) }}</template></p>
        </div>
      <section v-if="run.status === 'waiting'" class="approval-banner" aria-labelledby="approval-title">
        <h2 id="approval-title"><AppIcon name="hand" /> Aguardando aprovação</h2>
        <p>{{ approvalQuestion || waitingStep?.name || 'Aprovar esta execução?' }}</p>
        <div class="approval-form">
          <div v-if="mayRun" class="fld">
            <label for="approval-comment">Comentário (opcional)</label>
            <input id="approval-comment" v-model="approvalComment" type="text" maxlength="500" :disabled="deciding" />
          </div>
          <button v-if="mayRun" type="button" class="btn primary" :disabled="deciding" @click="decideApproval(true)">Aprovar</button>
          <button v-if="mayRun" type="button" class="btn danger solid" :disabled="deciding" @click="decideApproval(false)">Rejeitar</button>
        </div>
      </section>
      <nav class="tabs runtabs">
        <button class="tab" :class="{ active: tab === 'log' }" @click="tab = 'log'"><AppIcon name="terminal" />Passos e log</button>
        <button class="tab" :class="{ active: tab === 'changes' }" @click="tab = 'changes'"><AppIcon name="commit" />Mudanças<span v-if="changeCount != null" class="count">{{ changeCount }}</span></button>
        <button class="tab" :class="{ active: tab === 'values' }" @click="tab = 'values'"><AppIcon name="key" />Valores</button>
      </nav>
      <div class="panel-body">
      <RunValues v-if="tab === 'values'" :key="run.id" :run-id="run.id" :status="run.status" />
      <div :class="{ hidden: tab !== 'changes' }">
        <RunChanges ref="changesRef" :run-id="run.id" @count="changeCount = $event" />
      </div>
      <div class="runbody" :class="{ hidden: tab !== 'log' }">
        <RunSteps :steps="run.steps" :selected="selStep" @pick="selectStep($event, true)" />
        <RunLog ref="logRef" :run-id="run.id" :run-number="run.number" :steps="run.steps" :selected="selStep" :active="tab === 'log'" :pruned="run.logs_pruned" />
      </div>
      </div>
      </section>
    </div>
    <RetryModal v-if="showRetry && run" :run="run" :pipeline-name="pipe?.name ?? 'pipeline'" @close="showRetry = false" />
  </PageState>
</template>

<style scoped>
.approval-banner { margin: 0 20px 14px; padding: 14px 16px; border: 1px solid var(--warn); border-radius: var(--r); background: var(--warn-soft); }
.approval-banner h2 { display: flex; align-items: center; gap: 8px; font-size: 16px; margin: 0; }
.approval-banner p { margin: 8px 0 12px; white-space: pre-wrap; overflow-wrap: anywhere; }
.approval-form { display: flex; flex-wrap: wrap; align-items: end; gap: 8px; }
.approval-form .fld { flex: 1 1 240px; }
.warnline { color: var(--warn); display: flex; align-items: center; gap: 6px; }
.timedout { color: var(--err); display: flex; align-items: center; gap: 6px; }
.runcomment { margin: 10px 0 0; font-size: 12.5px; color: var(--muted); white-space: pre-wrap; overflow-wrap: anywhere; }
.runvars { display: flex; flex-wrap: wrap; gap: 6px; margin-top: 10px; }
</style>
