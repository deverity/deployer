<script setup lang="ts">
// Aba Atividade do projeto: pushes recebidos pelo webhook e execucoes dos pipelines, por dia.
// Atualiza sozinha: activity_added (so admin recebe), run_created/run_status de pipeline do projeto e
// reconexao; para membros, tambem a cada 60 s com a janela visivel (pushes que nao criam execucao).
import { computed, onMounted, onUnmounted, ref, watch } from 'vue';
import { api, errMsg } from '@/api/client';
import type { ActivityItem, ActivityPage, ActivityRun, Id, PushActivity, PushPipeline } from '@/api/types';
import { fmtTime, PIPELINE_SKIP_PT, PUSH_REASON_PT, RUN_TRIGGER_PT, shortSha, STATUS_PT } from '@/lib/format';
import { useServerEvents } from '@/lib/realtime';
import { useNow } from '@/composables/useNow';
import { useCatalogStore } from '@/stores/catalog';
import { useSessionStore } from '@/stores/session';
import AppIcon from '@/components/ui/AppIcon.vue';
import EmptyState from '@/components/ui/EmptyState.vue';
import LiveDuration from '@/components/ui/LiveDuration.vue';
import RelTime from '@/components/ui/RelTime.vue';
import SegControl from '@/components/ui/SegControl.vue';
import StatusIcon from '@/components/ui/StatusIcon.vue';

const props = defineProps<{ projectId: number }>();
const catalog = useCatalogStore();
const session = useSessionStore();
const now = useNow();

const PAGE = 50;
/** Maximo que a API devolve por pagina. */
const MAX_PAGE = 200;
const KINDS: [string, string][] = [['', 'Tudo'], ['push', 'Pushes'], ['run', 'Execuções']];

const items = ref<ActivityItem[]>([]);
const nextBefore = ref<Id | null>(null);
/** '' (tudo), 'push' ou 'run'. */
const kind = ref('');
const loading = ref(false);
const error = ref<string | null>(null);
// Cada carga leva um numero; resposta de carga antiga (filtro, projeto ou evento mais novo) e descartada.
let seq = 0;

/** reset = primeira pagina (substitui a lista); senao "Carregar mais" (acrescenta). */
async function load(reset: boolean) {
  const before = reset ? null : nextBefore.value;
  if (!reset && before == null) return;
  const mine = ++seq;
  // Recarregar mantem o que ja estava carregado (ate o maximo da API), para a lista nao encolher.
  const limit = reset ? Math.min(MAX_PAGE, Math.max(PAGE, items.value.length)) : PAGE;
  let url = `/api/projects/${props.projectId}/activity?limit=${limit}`;
  if (kind.value) url += `&kind=${kind.value}`;
  if (before != null) url += `&before=${before}`;
  loading.value = true;
  try {
    const page = await api<ActivityPage>('GET', url);
    if (mine !== seq) return;
    items.value = reset ? page.items : [...items.value, ...page.items];
    nextBefore.value = page.next_before;
    error.value = null;
  } catch (e) {
    if (mine !== seq) return;
    error.value = errMsg(e);
  } finally {
    if (mine === seq) loading.value = false;
  }
}

function restart() {
  items.value = [];
  nextBefore.value = null;
  void load(true);
}

watch(kind, restart);
watch(() => props.projectId, restart);

let debounce: ReturnType<typeof setTimeout> | undefined;
function reloadSoon() {
  clearTimeout(debounce);
  debounce = setTimeout(() => { void load(true); }, 300);
}

const projectPipes = computed(() => new Set(catalog.pipesOf(props.projectId).map(p => p.id)));
useServerEvents(ev => {
  if (ev.type === 'activity_added') { if (ev.project_id === props.projectId) reloadSoon(); }
  else if (ev.type === 'run_created') { if (projectPipes.value.has(ev.run.pipeline_id)) reloadSoon(); }
  else if (ev.type === 'run_status') { if (projectPipes.value.has(ev.pipeline_id)) reloadSoon(); }
  else if (ev.type === 'reconnected') reloadSoon();
});

let poll: ReturnType<typeof setInterval> | undefined;
onMounted(() => {
  void load(true);
  // Membros nao recebem activity_added: push de tag ou sem pipeline so aparece por aqui.
  if (!session.isAdmin) {
    poll = setInterval(() => {
      if (document.visibilityState === 'visible') void load(true);
    }, 60_000);
  }
});
onUnmounted(() => {
  clearInterval(poll);
  clearTimeout(debounce);
});

// ---- agrupamento por dia local
const pad = (n: number) => String(n).padStart(2, '0');
const dayKey = (d: Date) => `${d.getFullYear()}-${pad(d.getMonth() + 1)}-${pad(d.getDate())}`;
// Muda so na virada do dia (o computed nao dispara de novo enquanto o valor e o mesmo).
const today = computed(() => dayKey(new Date(now.value)));
const yesterday = computed(() => {
  const d = new Date(now.value);
  d.setDate(d.getDate() - 1);
  return dayKey(d);
});

function dayLabel(key: string): string {
  if (key === today.value) return 'Hoje';
  if (key === yesterday.value) return 'Ontem';
  const [y, m, d] = key.split('-');
  return y && m && d ? `${d}/${m}/${y}` : 'Sem data';
}

const groups = computed(() => {
  const out: { key: string; label: string; items: ActivityItem[] }[] = [];
  for (const item of items.value) {
    const date = new Date(item.created_at);
    const key = isNaN(date.getTime()) ? '' : dayKey(date);
    let group = out[out.length - 1];
    if (!group || group.key !== key) {
      group = { key, label: dayLabel(key), items: [] };
      out.push(group);
    }
    group.items.push(item);
  }
  return out;
});

// ---- textos
function pushVerb(push: PushActivity): string {
  if (push.reason === 'branch_deleted') return 'apagou o branch';
  if (push.ref_type === 'branch') return 'fez push em';
  if (push.ref_type === 'tag') return 'enviou a tag';
  return 'enviou';
}
const triggered = (push: PushActivity) => push.pipelines.filter(p => p.run_id != null);
const skippedOf = (push: PushActivity) => push.pipelines.filter((p): p is PushPipeline & { skipped: NonNullable<PushPipeline['skipped']> } => p.skipped != null);
const reasonText = (push: PushActivity) => (push.reason ? PUSH_REASON_PT[push.reason] : 'nenhum pipeline disparado');
const warned = (run: ActivityRun) => run.status === 'success' && run.suppressed;
const runStatus = (run: ActivityRun) => (warned(run) ? 'Sucesso com aviso' : STATUS_PT[run.status] || run.status);
</script>

<template>
  <div class="feed">
    <header class="feed-head">
      <SegControl v-model="kind" :options="KINDS" />
      <span class="hint">Guarda os 1000 registros mais recentes do projeto.</span>
    </header>

    <div v-if="error && !items.length" class="empty inline">
      Não foi possível carregar a atividade: {{ error }}
      <button class="btn sm" @click="load(true)"><AppIcon name="retry" cls="sm" />Tentar de novo</button>
    </div>
    <div v-else-if="loading && !items.length" class="empty inline">Carregando…</div>
    <EmptyState v-else-if="!items.length" icon="activity" title="Nenhuma atividade ainda" text="Pushes recebidos pelo webhook e execuções dos pipelines deste projeto aparecem aqui." />

    <template v-for="(group, gi) in groups" :key="`${gi}-${group.key}`">
      <div class="day">{{ group.label }}</div>
      <template v-for="item in group.items" :key="item.id">
        <div v-if="item.kind === 'push'" class="lrow arow">
          <span class="kicon" title="Push"><AppIcon name="zap" /></span>
          <div class="body">
            <div class="line">
              <b>{{ item.push.triggered_by || 'Alguém' }}</b>
              <span>{{ pushVerb(item.push) }}</span>
              <span class="chip mono"><AppIcon name="branch" />{{ item.push.ref_name }}</span>
              <span v-if="item.push.repository" class="chip mono"><AppIcon name="book" />{{ item.push.repository }}</span>
            </div>
            <div v-if="item.push.commit" class="line sub">
              <span class="chip mono"><AppIcon name="commit" />{{ item.push.commit.slice(0, 7) }}</span>
              <span v-if="item.push.commit_message" class="msg">{{ item.push.commit_message }}</span>
            </div>
            <div class="line sub">
              <span v-if="item.outcome === 'triggered'" class="result">
                Disparou:
                <template v-for="(p, i) in triggered(item.push)" :key="p.pipeline_id"><template v-if="i">, </template><a :href="`#/runs/${p.run_id}`">{{ p.name }} #{{ p.run_number }}</a></template>
              </span>
              <span v-else class="result">Ignorado: {{ reasonText(item.push) }}</span>
              <span v-for="p in skippedOf(item.push)" :key="p.pipeline_id" class="muted">· {{ p.name }}: {{ PIPELINE_SKIP_PT[p.skipped] }}</span>
            </div>
          </div>
          <div class="when"><RelTime :at="item.created_at" /></div>
        </div>
        <div v-else class="lrow arow">
          <StatusIcon :status="item.run.status" :warn="warned(item.run)" />
          <div class="body">
            <div class="line">
              <a :href="`#/runs/${item.run.run_id}`"><b>{{ item.run.pipeline_name }}</b> #{{ item.run.number }}</a>
              <span class="muted">{{ runStatus(item.run) }}</span>
            </div>
            <div class="line sub">
              <span>{{ RUN_TRIGGER_PT[item.run.trigger] || item.run.trigger }}<template v-if="item.run.triggered_by"> por {{ item.run.triggered_by }}</template></span>
              <span v-if="item.run.branch" class="chip mono"><AppIcon name="branch" />{{ item.run.branch }}</span>
              <span v-if="item.run.commit" class="chip mono" :title="item.run.commit_message || undefined"><AppIcon name="commit" />{{ shortSha(item.run.commit) }}</span>
              <span v-if="item.run.started_at">Início {{ fmtTime(item.run.started_at) }}</span>
              <span v-if="item.run.finished_at">Fim {{ fmtTime(item.run.finished_at) }}</span>
            </div>
          </div>
          <div class="when">
            <span class="dur"><AppIcon name="timer" cls="sm" /><LiveDuration :started-at="item.run.started_at" :finished-at="item.run.finished_at" :status="item.run.status" /></span>
            <RelTime :at="item.created_at" />
          </div>
        </div>
      </template>
    </template>

    <div v-if="nextBefore || (error && items.length)" class="foot">
      <span v-if="error && items.length" class="err">{{ error }}</span>
      <button v-if="nextBefore" class="btn sm" :disabled="loading" @click="load(false)">Carregar mais</button>
    </div>
  </div>
</template>

<style scoped>
.feed-head { display: flex; align-items: center; justify-content: space-between; gap: 12px; flex-wrap: wrap; padding: 10px 16px; background: var(--panel-2); border-bottom: 1px solid var(--border); }
.feed-head .hint { font-size: 12px; color: var(--muted); }
.day { padding: 7px 16px; font-size: 11.5px; font-weight: 650; letter-spacing: .04em; text-transform: uppercase; color: var(--muted); background: var(--panel-2); border-top: 1px solid var(--border-2); border-bottom: 1px solid var(--border-2); }
.feed-head + .day, .empty + .day { border-top: 0; }
.day + .lrow { border-top: 0; }
.arow { grid-template-columns: 22px minmax(0, 1fr) auto; align-items: start; }
.body { min-width: 0; }
.line { display: flex; align-items: center; gap: 6px; flex-wrap: wrap; min-width: 0; font-size: 13px; }
.line + .line { margin-top: 5px; }
.line.sub { font-size: 12.5px; color: var(--muted); }
.line b { font-weight: 600; }
.msg { min-width: 0; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; color: var(--text-2); }
.result { color: var(--text-2); }
.kicon { width: 20px; height: 20px; border-radius: 50%; display: inline-grid; place-items: center; background: var(--accent-soft); color: var(--accent-text); }
.kicon .i { width: 12px; height: 12px; }
.when { display: flex; flex-direction: column; align-items: flex-end; gap: 4px; font-size: 12.5px; color: var(--muted); white-space: nowrap; font-variant-numeric: tabular-nums; }
.when .dur { display: inline-flex; align-items: center; gap: 5px; }
.foot { display: flex; align-items: center; justify-content: center; gap: 12px; flex-wrap: wrap; padding: 12px; border-top: 1px solid var(--border-2); }
.foot .err { font-size: 12.5px; color: var(--err); }
.empty.inline { display: flex; align-items: center; gap: 12px; flex-wrap: wrap; color: var(--muted); }
</style>
