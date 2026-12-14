<script setup lang="ts">
import { computed, markRaw, onMounted, reactive, ref } from 'vue';
import { api, apiText, errMsg, toastApiError } from '@/api/client';
import type { Changeset, ChangeFile, Id } from '@/api/types';
import AppIcon from '@/components/ui/AppIcon.vue';
import EmptyState from '@/components/ui/EmptyState.vue';
import RelTime from '@/components/ui/RelTime.vue';
import { shortSha } from '@/lib/format';

const props = defineProps<{ runId: Id }>();
// Quantidade de arquivos (null enquanto nao ha mudancas) para o contador da aba.
const emit = defineEmits<{ count: [n: number | null] }>();

const CHANGE_PT: Record<string, [string, string]> = {
  A: ['Adicionado', 'add'], M: ['Alterado', 'mod'], D: ['Removido', 'del'], R: ['Renomeado', 'ren'], C: ['Copiado', 'ren'], T: ['Tipo alterado', 'mod'],
};

interface DiffRow { cls: string; a: number | ''; b: number | ''; text: string }
type DiffState = { rows: DiffRow[] } | { error: string };

const loaded = ref(false);
const data = ref<Changeset | null>(null);
const filter = ref('');
const open = reactive<Record<string, boolean>>({});
const diffs = reactive<Record<string, DiffState>>({});

async function reload() {
  try {
    const d = await api<Changeset | null>('GET', `/api/runs/${props.runId}/changes`);
    const same = data.value && d && data.value.head === d.head;
    if (!same) {
      for (const k of Object.keys(open)) delete open[k];
      for (const k of Object.keys(diffs)) delete diffs[k];
    }
    data.value = d;
    loaded.value = true;
    emit('count', d ? d.total_files : null);
  } catch (e) {
    toastApiError(e);
  }
}
onMounted(reload);
defineExpose({ reload });

const origin = computed(() => {
  const c = data.value;
  if (!c) return '';
  return c.from_previous_run ? 'desde o último deploy com sucesso'
    : c.base ? 'comparado com o commit anterior (primeiro deploy deste pipeline)' : 'primeiro commit do repositório';
});
const none = computed(() => !!data.value && !data.value.total_commits && !data.value.total_files);

const groups = computed(() => {
  const c = data.value;
  if (!c) return [];
  const q = filter.value.trim().toLowerCase();
  const files = c.files.filter(f => !q || f.path.toLowerCase().includes(q) || (f.old_path || '').toLowerCase().includes(q));
  const g: Record<string, ChangeFile[]> = {};
  for (const f of files) {
    const k = f.path.includes('/') ? f.path.slice(0, f.path.lastIndexOf('/')) : '/';
    (g[k] = g[k] || []).push(f);
  }
  return Object.keys(g).sort().map(folder => ({ folder, files: g[folder].sort((a, b) => a.path.localeCompare(b.path)) }));
});

function diffRows(text: string): DiffState {
  let o = 0, n = 0, hunks = 0;
  const rows: DiffRow[] = [];
  for (const line of text.replace(/\n$/, '').split('\n')) {
    const m = line.match(/^@@ -(\d+)(?:,\d+)? \+(\d+)(?:,\d+)? @@/);
    if (m) { o = +m[1]; n = +m[2]; hunks++; rows.push({ cls: 'hunk', a: '', b: '', text: line }); continue; }
    if (!hunks) continue;
    if (line.startsWith('+')) rows.push({ cls: 'add', a: '', b: n++, text: line });
    else if (line.startsWith('-')) rows.push({ cls: 'del', a: o++, b: '', text: line });
    else if (line.startsWith('\\')) rows.push({ cls: 'meta', a: '', b: '', text: line });
    else if (line !== '' || o || n) rows.push({ cls: 'ctx', a: o++, b: n++, text: line });
  }
  if (hunks) return { rows };
  const error = /Binary files/.test(text) ? 'Arquivo binário: sem diff de texto.' : 'Sem diferença de conteúdo (só renomeado ou mudança de permissão).';
  return { error };
}

async function toggleDiff(path: string) {
  open[path] = !open[path];
  if (!open[path] || diffs[path]) return;
  const id = props.runId;
  let d: DiffState;
  try {
    d = markRaw(diffRows(await apiText(`/api/runs/${id}/diff?path=${encodeURIComponent(path)}`)));
  } catch (e) {
    d = { error: errMsg(e) };
  }
  diffs[path] = d;
}
function diffErr(path: string): string | null {
  const d = diffs[path];
  return d && 'error' in d ? d.error : null;
}
function diffRowsOf(path: string): DiffRow[] {
  const d = diffs[path];
  return d && 'rows' in d ? d.rows : [];
}
</script>

<template>
  <div v-if="!loaded" class="card empty inline"><span class="spin" /> Carregando mudanças...</div>
  <div v-else-if="!data" class="card">
    <EmptyState icon="commit" title="Sem mudanças registradas"
      text="O deployer compara os commits com git na pasta de trabalho do pipeline. Esta pasta não é um repositório git, ou a execução ainda não começou." />
  </div>
  <template v-else>
    <div class="card chg-head">
      <div class="chg-range">
        <AppIcon name="commit" />
        <code v-if="data.base" :title="data.base">{{ shortSha(data.base) }}</code><span v-else class="muted">início</span>
        <AppIcon name="chevR" cls="sm" /><code :title="data.head">{{ shortSha(data.head) }}</code><span class="muted">{{ origin }}</span>
      </div>
      <p v-if="none" class="muted chg-none">Nada mudou: o código continua no commit <code>{{ shortSha(data.head) }}</code>.</p>
      <div v-else class="chg-stats">
        <div><b>{{ data.total_commits }}</b>{{ data.total_commits === 1 ? 'commit' : 'commits' }}</div>
        <div><b>{{ data.total_files }}</b>{{ data.total_files === 1 ? 'arquivo' : 'arquivos' }}</div>
        <div class="add"><b>{{ data.added }}</b>adicionados</div><div class="mod"><b>{{ data.changed }}</b>alterados</div><div class="del"><b>{{ data.deleted }}</b>removidos</div>
        <div><b><span class="plus">+{{ data.additions }}</span> <span class="minus">−{{ data.deletions }}</span></b>linhas</div>
      </div>
    </div>
    <template v-if="!none">
      <div class="card chg-sec">
        <div class="chg-title"><AppIcon name="commit" />Commits<span class="count">{{ data.total_commits }}</span></div>
        <div v-for="k in data.commits" :key="k.sha" class="chg-commit">
          <code class="sha" :title="k.sha">{{ k.short }}</code><span class="subj">{{ k.subject }}</span>
          <span class="who">{{ k.author }}</span><RelTime class="when" :at="k.date" />
        </div>
        <div v-if="data.total_commits > data.commits.length" class="chg-more">... e mais {{ data.total_commits - data.commits.length }} commits</div>
      </div>
      <div class="card chg-sec">
        <div class="chg-title"><AppIcon name="folder" />Arquivos<span class="count">{{ data.total_files }}</span>
          <input v-model="filter" type="text" class="chg-filter" placeholder="Filtrar por caminho"></div>
        <div>
          <template v-for="g in groups" :key="g.folder">
            <div class="chg-folder"><AppIcon name="folder" cls="sm" />{{ g.folder }}</div>
            <template v-for="f in g.files" :key="f.path">
              <div class="chg-file" :class="{ open: open[f.path] }" :title="f.path" @click="toggleDiff(f.path)">
                <AppIcon :name="open[f.path] ? 'down' : 'chevR'" cls="sm" />
                <span class="badge" :class="(CHANGE_PT[f.status] || [f.status, 'mod'])[1]">{{ (CHANGE_PT[f.status] || [f.status, 'mod'])[0] }}</span>
                <span class="fname"><span v-if="f.old_path" class="muted">{{ f.old_path }} → </span>{{ f.path.slice(f.path.lastIndexOf('/') + 1) }}</span>
                <span class="fstat"><span v-if="f.additions == null" class="muted">binário</span><template v-else><span class="plus">+{{ f.additions }}</span> <span class="minus">−{{ f.deletions }}</span></template></span>
              </div>
              <div v-if="open[f.path]" class="diff">
                <div v-if="!diffs[f.path]" class="dl meta"><span class="tx"><span class="spin" /> Carregando diff...</span></div>
                <div v-else-if="diffErr(f.path)" class="dl meta"><span class="tx">{{ diffErr(f.path) }}</span></div>
                <template v-else>
                  <div v-for="(r, i) in diffRowsOf(f.path)" :key="i" class="dl" :class="r.cls"><span class="ln">{{ r.a }}</span><span class="ln">{{ r.b }}</span><span class="tx">{{ r.text }}</span></div>
                </template>
              </div>
            </template>
          </template>
          <div v-if="!groups.length" class="empty inline">Nenhum arquivo com esse filtro.</div>
        </div>
        <div v-if="data.total_files > data.files.length" class="chg-more">... e mais {{ data.total_files - data.files.length }} arquivos (a lista guarda até {{ data.files.length }})</div>
      </div>
    </template>
  </template>
</template>
