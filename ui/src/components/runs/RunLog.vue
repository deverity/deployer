<script setup lang="ts">
import { computed, nextTick, onBeforeUnmount, ref, shallowRef, triggerRef, watch } from 'vue';
import { api, toastApiError } from '@/api/client';
import type { Id, LogLine, RunStep } from '@/api/types';
import AppIcon from '@/components/ui/AppIcon.vue';
import LiveDuration from '@/components/ui/LiveDuration.vue';
import { ansiHtml, stripAnsi } from '@/lib/ansi';
import { fmtDur, fmtTime, STATUS_PT } from '@/lib/format';
import { placeLogLine, type LogFilter } from '@/lib/logSections';
import { copyText, pref, setPref } from '@/lib/prefs';
import { toast } from '@/lib/toast';

// pruned: as linhas de log do run foram apagadas pela retencao (run.logs_pruned).
const props = defineProps<{ runId: Id; runNumber: number; steps: RunStep[]; selected: number | null; active: boolean; pruned?: boolean }>();

// Cada linha guarda o HTML ja convertido (nao reconverte a cada render).
interface Row { seq: number; cls: string; n: number; ts: string; html: string }
type RowsByFilter = Record<LogFilter, Row[]>;
type Counts = Record<LogFilter, number>;
interface Block {
  id: number;
  title: string | null;
  startedAt: string;
  duration: number;
  chunks: RowsByFilter[];
  counts: Counts;
}
interface Entry {
  lines: LogLine[];
  blocks: Block[];
  current: Block | null;
  counts: Counts;
  collapsed: Set<number>;
  last: number;
  loaded: boolean;
  buf: LogLine[];
}

const cache = new Map<string, Entry>();
const keyOf = (rid: Id, st: number) => `${rid}:${st}`;
const pageSize = 5000;
const chunkSize = 200;
/** Quantas linhas (no maximo) viram nos no DOM; o resto fica atras de "Mostrar mais". */
const renderLimitStep = 5000;
const emptyCounts = (): Counts => ({ all: 0, errors: 0, warnings: 0 });
let activeLoad: { entry: Entry } | null = null;

function toRow(l: LogLine): Row {
  let cls = l.stream === 'err' ? 'err' : l.stream === 'sys' ? 'sys' : 'out';
  let text = l.text;
  if (l.stream === 'sys' && text.startsWith('$ ')) { cls = 'cmd'; text = text.slice(2); }
  return { seq: l.seq, cls, n: l.seq + 1, ts: fmtTime(l.ts), html: ansiHtml(text) };
}

function appendLine(entry: Entry, line: LogLine) {
  entry.lines.push(line);
  entry.last = line.seq;
  const placement = placeLogLine(line, entry.current);
  if (placement.kind === 'end') {
    // a duracao vai ate o ::endgroup::, nao so ate a ultima linha de saida
    const open = entry.current;
    if (open && open.title !== null) open.duration = Date.parse(line.ts) - Date.parse(open.startedAt);
    entry.current = null;
    return;
  }

  let block = entry.current;
  if (!block || block.id !== placement.block.id) {
    block = { ...placement.block, startedAt: line.ts, duration: 0, chunks: [], counts: emptyCounts() };
    entry.current = block;
    entry.blocks.push(block);
  }
  if (placement.kind === 'group') return;

  let chunk = block.chunks.at(-1);
  if (!chunk || chunk.all.length === chunkSize) {
    chunk = { all: [], errors: [], warnings: [] };
    block.chunks.push(chunk);
  }
  const row = toRow(line);
  chunk.all.push(row);
  if (!block.counts.all) block.startedAt = line.ts;
  if (block.title !== null) block.duration = Date.parse(line.ts) - Date.parse(block.startedAt);
  block.counts.all++;
  entry.counts.all++;
  if (placement.severity) {
    chunk[placement.severity].push(row);
    block.counts[placement.severity]++;
    entry.counts[placement.severity]++;
  }
}

const wrap = ref(pref('wrap', true));
const times = ref(pref('times', false));
const stick = ref(true);
const logEl = ref<HTMLElement | null>(null);

const curKey = ref<string | null>(null);
const curEntry = shallowRef<Entry | null>(null);
const curLoaded = ref(false);
const filter = ref<LogFilter>('all');
const filters = [
  { id: 'all', label: 'Todos' },
  { id: 'errors', label: 'Erros' },
  { id: 'warnings', label: 'Avisos' },
] as const;

const step = computed(() => props.steps.find(s => s.index === props.selected));
const liveBlock = computed(() => step.value?.status === 'running' ? curEntry.value?.current : null);
const info = computed(() => {
  const st = step.value;
  if (!st) return '';
  return (STATUS_PT[st.status] || st.status) + (st.exit_code != null ? ' · código ' + st.exit_code : '');
});
const emptyMsg = computed(() => {
  const s = step.value?.status;
  if (props.pruned && s !== 'queued' && s !== 'running') return 'Log removido pela retenção.';
  return s === 'queued' ? 'Aguardando a vez deste passo...' : s === 'skipped' ? 'Este passo não rodou.' : s === 'running' ? '' : 'Sem saída.';
});

const renderLimit = ref(renderLimitStep);
interface ShownChunk { key: number; rows: Row[] }
interface ShownBlock { block: Block; chunks: ShownChunk[] }
/** So as ultimas linhas do passo, no filtro atual; o que sobra vira a faixa "N linhas anteriores ocultas". */
const view = computed<{ blocks: ShownBlock[]; hidden: number }>(() => {
  const entry = curEntry.value;
  if (!entry) return { blocks: [], hidden: 0 };
  const f = filter.value;
  const limit = renderLimit.value;
  const blocks: ShownBlock[] = [];
  let shown = 0;
  let full = false;
  for (let bi = entry.blocks.length - 1; bi >= 0 && !full; bi--) {
    const block = entry.blocks[bi];
    if (f !== 'all' && !block.counts[f]) continue;
    const chunks: ShownChunk[] = [];
    for (let ci = block.chunks.length - 1; ci >= 0; ci--) {
      const rows = block.chunks[ci][f];
      if (!rows.length) continue;
      // o chunk entra inteiro; o que nao cabe no teto fica atras de "Mostrar mais"
      if (rows.length > limit - shown) { full = true; break; }
      chunks.push({ key: rows[0].seq, rows });
      shown += rows.length;
      if (shown >= limit) full = true;
    }
    if (chunks.length) blocks.push({ block, chunks: chunks.reverse() });
  }
  blocks.reverse();
  return { blocks, hidden: Math.max(0, entry.counts[f] - shown) };
});
function showMore() {
  renderLimit.value += renderLimitStep;
  if (stick.value) scrollSoon();
}

function scrollLog() {
  const el = logEl.value;
  if (el && stick.value) el.scrollTop = el.scrollHeight;
}
let scrollQueued = false;
function scrollSoon() {
  if (scrollQueued) return;
  scrollQueued = true;
  nextTick(() => { scrollQueued = false; scrollLog(); });
}
/** Linhas ao vivo agrupadas por quadro: um triggerRef e um scroll so; com a aba oculta, nenhum dos dois. */
let liveFrame = 0;
function scheduleLive() {
  if (!props.active || liveFrame) return;
  liveFrame = requestAnimationFrame(() => {
    liveFrame = 0;
    if (!props.active) return;
    triggerRef(curEntry);
    scrollSoon();
  });
}
watch(() => props.active, on => {
  if (!on) return;
  triggerRef(curEntry);
  scrollSoon();
});
function onScroll() {
  const el = logEl.value;
  if (el) stick.value = el.scrollHeight - el.scrollTop - el.clientHeight < 30;
}
function follow() { stick.value = true; scrollLog(); }

function setFilter(value: LogFilter) {
  if (filter.value === value) return;
  filter.value = value;
  if (stick.value) scrollSoon();
  else if (logEl.value) logEl.value.scrollTop = 0;
}

function isExpanded(block: Block) {
  return filter.value !== 'all' || !curEntry.value?.collapsed.has(block.id);
}

function toggleBlock(block: Block) {
  const entry = curEntry.value;
  if (!entry || filter.value !== 'all') return;
  if (!entry.collapsed.delete(block.id)) entry.collapsed.add(block.id);
  triggerRef(curEntry);
}

function showCurrent(c: Entry) {
  curEntry.value = c;
  curLoaded.value = c.loaded;
  triggerRef(curEntry);
  stick.value = true;
  scrollSoon();
}

function select() {
  activeLoad = null;
  renderLimit.value = renderLimitStep;
  if (props.selected == null) {
    curKey.value = null;
    curEntry.value = null;
    curLoaded.value = false;
    return;
  }
  const key = keyOf(props.runId, props.selected);
  let c = cache.get(key);
  if (!c) {
    c = { lines: [], blocks: [], current: null, counts: emptyCounts(), collapsed: new Set(), last: -1, loaded: false, buf: [] };
    cache.set(key, c);
  }
  curKey.value = key;
  showCurrent(c);
  if (!c.loaded || c.buf.length) void loadLog(props.runId, props.selected);
}

async function loadLog(runId: Id, st: number) {
  const key = keyOf(runId, st);
  const c = cache.get(key);
  if (!c || curKey.value !== key || activeLoad) return;
  const request = { entry: c };
  activeLoad = request;
  c.loaded = false;
  curLoaded.value = false;
  const current = () => activeLoad === request && props.runId === runId && props.selected === st;
  try {
    while (current()) {
      const lines = (await api<LogLine[] | null>('GET', `/api/runs/${runId}/steps/${st}/logs?from=${c.last + 1}&limit=${pageSize}`)) || [];
      if (!current()) return;
      for (const l of lines) if (l.seq > c.last) appendLine(c, l);
      if (props.active) { triggerRef(curEntry); scrollSoon(); }
      if (lines.length < pageSize) break;
    }
    c.loaded = true;
    const buf = c.buf;
    c.buf = [];
    activeLoad = null;
    curLoaded.value = true;
    for (const l of buf) applyTo(c, l);
  } catch (e) {
    if (!current()) return;
    activeLoad = null;
    toastApiError(e);
  }
}

function applyTo(c: Entry, l: LogLine) {
  if (l.seq <= c.last) return;
  if (!c.loaded || activeLoad?.entry === c) { c.buf.push(l); return; }
  if (l.seq > c.last + 1) { // buraco: rebusca a partir do ultimo
    c.buf.push(l);
    void loadLog(l.run_id, l.step);
    return;
  }
  appendLine(c, l);
  if (curKey.value === keyOf(l.run_id, l.step)) scheduleLive();
}

/** Linha ao vivo (evento `log`). */
function applyLine(l: LogLine) {
  const c = cache.get(keyOf(l.run_id, l.step));
  if (c) applyTo(c, l);
}

/** Descarta o cache (a conexao caiu e voltou) e carrega de novo o passo atual. */
function reset() {
  cache.clear();
  select();
}

watch(() => [props.runId, props.selected], select, { immediate: true });
onBeforeUnmount(() => {
  activeLoad = null;
  if (liveFrame) cancelAnimationFrame(liveFrame);
  liveFrame = 0;
});
defineExpose({ applyLine, reset });

function currentText(): string {
  const c = curKey.value ? cache.get(curKey.value) : undefined;
  return c ? c.lines.map(l => stripAnsi(l.text)).join('\n') : '';
}

function toggleTimes() { times.value = !times.value; setPref('times', times.value); }
function toggleWrap() { wrap.value = !wrap.value; setPref('wrap', wrap.value); }
async function copy() { toast((await copyText(currentText())) ? 'Log copiado.' : 'Não foi possível copiar.'); }
function download() {
  const st = step.value;
  const blob = new Blob([currentText() + '\n'], { type: 'text/plain' });
  const a = document.createElement('a');
  a.href = URL.createObjectURL(blob);
  a.download = `execucao-${props.runNumber}-passo-${(props.selected ?? 0) + 1}${st ? '-' + st.name.toLowerCase().replace(/[^a-z0-9]+/g, '-') : ''}.log`;
  a.click();
  setTimeout(() => URL.revokeObjectURL(a.href), 1000);
}
</script>

<template>
  <div class="term-wrap">
    <div class="term">
      <div class="term-bar">
        <span class="ttl">{{ step ? step.name : '' }}</span><span class="info">{{ info }}</span>
        <div class="tools">
          <button class="tbtn" :class="{ on: times }" title="Mostrar horário" @click="toggleTimes"><AppIcon name="clock" /></button>
          <button class="tbtn" :class="{ on: wrap }" title="Quebrar linhas" @click="toggleWrap"><AppIcon name="wrap" /></button>
          <button class="tbtn" title="Copiar log" :disabled="!curLoaded" @click="copy"><AppIcon name="copy" /></button>
          <button class="tbtn" title="Baixar log" :disabled="!curLoaded" @click="download"><AppIcon name="download" /></button>
        </div>
      </div>
      <div v-if="selected != null" class="log-filters" role="group" aria-label="Filtros do log">
        <button
          v-for="option in filters" :key="option.id" type="button" class="log-filter"
          :aria-pressed="filter === option.id" @click="setFilter(option.id)"
        >
          {{ option.label }}<template v-if="option.id !== 'all'"> ({{ curEntry?.counts[option.id] ?? 0 }})</template>
        </button>
      </div>
      <div ref="logEl" class="log" :class="{ wrap, times }" :style="{ '--nd': Math.max(4, String(curEntry?.counts.all ?? 0).length) }" @scroll="onScroll">
        <div v-if="selected == null" class="log-empty">Selecione um passo.</div>
        <div v-else-if="!curLoaded && !curEntry?.blocks.length" class="log-empty"><span class="spin" />Carregando log...</div>
        <div v-else-if="!curEntry?.blocks.length" class="log-empty"><template v-if="step?.status === 'running'"><span class="spin" />Esperando saída...</template><template v-else>{{ emptyMsg }}</template></div>
        <div v-else-if="filter !== 'all' && !curEntry.counts[filter]" class="log-empty">Nenhuma linha corresponde ao filtro.</div>
        <div v-else :key="curKey ?? undefined">
          <div v-if="view.hidden" class="log-more">
            <span>{{ view.hidden === 1 ? '1 linha anterior oculta' : view.hidden.toLocaleString('pt-BR') + ' linhas anteriores ocultas' }}</span>
            <button type="button" class="btn sm" @click="showMore">Mostrar mais {{ renderLimitStep }}</button>
          </div>
          <div
            v-for="shown in view.blocks" :key="shown.block.id"
            v-memo="[curEntry, filter, shown.block.counts.all, isExpanded(shown.block), liveBlock === shown.block, renderLimit, shown.chunks[0]?.key]"
            :class="{ 'log-block': shown.block.title !== null }"
          >
            <button
              v-if="shown.block.title !== null" type="button" class="log-section"
              :aria-expanded="isExpanded(shown.block)" :aria-disabled="filter !== 'all'"
              @click="toggleBlock(shown.block)"
            >
              <span class="section-arrow" aria-hidden="true">▸</span>
              <span class="section-title">{{ shown.block.title || 'Seção sem título' }}</span>
              <span v-if="shown.block.counts.errors" class="section-error" role="img" aria-label="Contém erros" title="Contém erros">●</span>
              <LiveDuration
                v-if="liveBlock === shown.block"
                class="section-duration" :started-at="shown.block.startedAt" :finished-at="null" status="running"
              />
              <span v-else class="section-duration">{{ fmtDur(shown.block.duration) }}</span>
            </button>
            <template v-if="isExpanded(shown.block)">
              <div
                v-for="chunk in shown.chunks" :key="chunk.key"
                v-memo="[curEntry, filter, chunk.rows.length, renderLimit, chunk.key]"
              >
                <div v-for="l in chunk.rows" :key="l.seq" class="ll" :class="l.cls"><span class="n">{{ l.n }}</span><span class="ts">{{ l.ts }}</span><span class="t" v-html="l.html" /></div>
              </div>
            </template>
          </div>
        </div>
      </div>
    </div>
    <button class="btn sm follow" :class="{ hidden: stick }" @click="follow"><AppIcon name="arrowDown" cls="sm" />Ir para o fim</button>
  </div>
</template>

<style scoped>
.log-filters {
  display: flex;
  gap: 6px;
  padding: 5px 10px;
  background: var(--term-bar);
  border-bottom: 1px solid var(--term-line);
}
.log-filter, .log-section {
  border: 0;
  background: transparent;
  color: var(--term-text);
  font: inherit;
  cursor: pointer;
}
.log-filter {
  padding: 3px 8px;
  border-radius: 5px;
  font-size: 12px;
}
.log-filter:hover, .log-filter[aria-pressed='true'], .log-section:hover {
  background: var(--term-hover);
}
.log-filter[aria-pressed='true'] {
  box-shadow: inset 0 -2px var(--accent);
}
.log-more {
  display: flex;
  align-items: center;
  gap: 10px;
  padding: 6px 16px;
  border-bottom: 1px solid var(--term-line);
  background: var(--term-bar);
  color: var(--term-text);
  font-size: 12px;
}
.log-section {
  display: flex;
  align-items: baseline;
  gap: 8px;
  width: 100%;
  padding: 4px 16px;
  border-block: 1px solid var(--term-line);
  background: var(--term-bar);
  text-align: left;
}
.log-section[aria-disabled='true'] { cursor: default; }
/* corpo da secao com fundo proprio e linha de fechamento: deixa claro onde o ::endgroup:: terminou */
.log-block { border-bottom: 1px solid var(--term-line); }
.log-block .ll { background: color-mix(in srgb, var(--term-bar) 45%, transparent); }
.log-section[aria-expanded='true'] .section-arrow { transform: rotate(90deg); }
.section-title { overflow-wrap: anywhere; }
.section-error { color: var(--err); }
.section-duration { margin-left: auto; white-space: nowrap; font-variant-numeric: tabular-nums; }
</style>
