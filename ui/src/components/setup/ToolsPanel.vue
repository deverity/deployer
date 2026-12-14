<script setup lang="ts">
import { computed, nextTick, onBeforeUnmount, onMounted, ref } from 'vue';
import { api, ApiError, errMsg } from '@/api/client';
import type { SetupConfig, SetupJob, SetupTool } from '@/api/types';
import { copyText } from '@/lib/prefs';
import { toast } from '@/lib/toast';
import StatusPill from '@/components/ui/StatusPill.vue';

defineProps<{ wizard?: boolean }>();
defineEmits<{ continue: [] }>();
const changingPath = defineModel<boolean>('changingPath', { default: false });

const levels = { required: 'Obrigatória', recommended: 'Recomendada', optional: 'Opcional' };
const tools = ref<SetupTool[]>([]);
const loading = ref(false);
const loadError = ref('');
const actionError = ref('');
const pollError = ref('');
const starting = ref(false);
const activeJob = ref<string>();
const job = ref<SetupJob>();
const jobLog = ref<HTMLPreElement>();
const missingRequired = computed(() => tools.value.some(tool => tool.level === 'required' && !tool.usable));
let timer: ReturnType<typeof setTimeout> | undefined;
let disposed = false;

async function load() {
  if (loading.value) return;
  loading.value = true;
  loadError.value = '';
  try {
    tools.value = await api<SetupTool[]>('GET', '/api/setup/tools');
  } catch (e) {
    loadError.value = errMsg(e);
  } finally {
    loading.value = false;
  }
}

onMounted(load);
onBeforeUnmount(() => {
  disposed = true;
  clearTimeout(timer);
});

async function poll(id: string) {
  try {
    const result = await api<SetupJob>('GET', `/api/setup/jobs/${encodeURIComponent(id)}`);
    if (disposed) return;
    const log = jobLog.value;
    const atBottom = !log || log.scrollHeight - log.scrollTop - log.clientHeight < 16;
    job.value = result;
    pollError.value = '';
    if (atBottom) {
      void nextTick(() => {
        if (jobLog.value) jobLog.value.scrollTop = jobLog.value.scrollHeight;
      });
    }
    if (result.status !== 'running') {
      activeJob.value = undefined;
      await load();
      return;
    }
  } catch (e) {
    if (disposed) return;
    pollError.value = errMsg(e);
    if (e instanceof ApiError && (e.status === 404 || e.status === 403 || e.status === 401)) {
      activeJob.value = undefined;
      return;
    }
  }
  if (!disposed) timer = setTimeout(() => void poll(id), 1000);
}

async function install(tool: SetupTool) {
  if (starting.value || activeJob.value) return;
  actionError.value = '';
  pollError.value = '';
  starting.value = true;
  try {
    const result = await api<{ job: string }>('POST', `/api/setup/tools/${encodeURIComponent(tool.id)}/install`, {});
    if (disposed) return;
    job.value = undefined;
    activeJob.value = result.job;
    void poll(result.job);
  } catch (e) {
    actionError.value = errMsg(e);
  } finally {
    starting.value = false;
  }
}

async function addPath(path: string) {
  if (changingPath.value) return;
  const windows = /^[A-Za-z]:|^\\\\/.test(path);
  const separator = windows ? Math.max(path.lastIndexOf('\\'), path.lastIndexOf('/')) : path.lastIndexOf('/');
  if (separator < 0) {
    actionError.value = 'Não foi possível identificar a pasta da ferramenta.';
    return;
  }
  const root = separator === 0 || (windows && separator === 2 && path[1] === ':');
  const folder = path.slice(0, root ? separator + 1 : separator);
  changingPath.value = true;
  actionError.value = '';
  try {
    const { file } = await api<SetupConfig>('GET', '/api/setup/config');
    const comparable = (value: string) => windows ? value.replaceAll('/', '\\').toLowerCase() : value;
    if (file.extra_path.some(item => comparable(item) === comparable(folder))) {
      toast('Esta pasta já está no PATH extra.');
      return;
    }
    await api<SetupConfig>('PUT', '/api/setup/config', { ...file, extra_path: [...file.extra_path, folder] });
    toast('Pasta adicionada. Reinicie o Deployer para aplicar o PATH.');
  } catch (e) {
    actionError.value = errMsg(e);
  } finally {
    changingPath.value = false;
  }
}

async function copyCommand(command: string) {
  if (await copyText(command)) toast('Comando copiado.');
  else toast('Não foi possível copiar o comando.', 'error');
}

function manualUrl(manual: string) {
  return manual.match(/^https?:\/\/[^\s]+/i)?.[0];
}
</script>

<template>
  <section class="card panel">
    <header class="panel-head solo">
      <h1>Ferramentas</h1>
      <button type="button" class="btn" :disabled="loading" @click="load">
        <span v-if="loading" class="spin" />Verificar de novo
      </button>
    </header>
    <div class="setup-body">
      <div v-if="loading && !tools.length" class="loading" role="status" aria-label="Carregando ferramentas">
        <span class="spin" />
      </div>
      <p v-if="loadError" class="err-msg" role="alert">{{ loadError }}</p>
      <div v-if="missingRequired" class="setup-warning" role="status">
        Algumas ferramentas obrigatórias ainda não estão disponíveis para as ações.
      </div>
      <article v-for="tool in tools" :key="tool.id" class="setup-tool">
        <div class="setup-actions">
          <strong>{{ tool.name }}</strong>
          <span class="pill none">{{ levels[tool.level] }}</span>
          <span class="pill" :class="tool.usable ? 'success' : tool.found ? 'queued' : 'failed'">
            {{ tool.usable ? (tool.version ? `Versão ${tool.version}` : 'Disponível') : tool.found ? 'Encontrado fora do PATH' : 'Não encontrado' }}
          </span>
          <span v-if="tool.found && !tool.usable && tool.version" class="hint">Versão {{ tool.version }}</span>
        </div>
        <p class="hint">{{ tool.purpose }}</p>
        <p v-if="tool.path" class="hint"><code>{{ tool.path }}</code></p>
        <div v-if="!tool.usable && (tool.install.available || (tool.needs_path && tool.path))" class="setup-actions">
          <button v-if="!tool.found && tool.install.available" type="button" class="btn"
            :disabled="starting || !!activeJob" @click="install(tool)">Instalar</button>
          <button v-if="tool.needs_path && tool.path" type="button" class="btn"
            :disabled="changingPath" @click="addPath(tool.path)">Adicionar ao PATH</button>
        </div>
        <template v-if="!tool.usable && !tool.found">
          <template v-if="tool.install.command">
            <p class="hint">Rode num terminal como administrador.</p>
            <div class="setup-actions">
              <code>{{ tool.install.command }}</code>
              <button type="button" class="btn" @click="copyCommand(tool.install.command)">Copiar</button>
            </div>
          </template>
          <p v-if="tool.install.manual" class="hint">
            <template v-if="manualUrl(tool.install.manual)">
              <a :href="manualUrl(tool.install.manual)" target="_blank" rel="noopener noreferrer">{{ manualUrl(tool.install.manual) }}</a>{{ tool.install.manual.slice(manualUrl(tool.install.manual)?.length) }}
            </template>
            <template v-else>{{ tool.install.manual }}</template>
          </p>
        </template>
      </article>
      <p v-if="actionError" class="err-msg" role="alert">{{ actionError }}</p>
      <div v-if="activeJob || job || pollError" class="setup-stack">
        <div class="setup-actions" role="status">
          <strong>Log de instalação</strong>
          <StatusPill v-if="activeJob || job" :status="job?.status ?? 'running'" />
          <span v-if="job?.exit_code != null" class="hint">Código de saída {{ job.exit_code }}</span>
        </div>
        <pre ref="jobLog" class="setup-code" tabindex="0" aria-label="Log de instalação">{{ job?.log.join('\n') }}</pre>
        <p v-if="job?.hint" class="hint">{{ job.hint }}</p>
        <p v-if="pollError" class="err-msg" role="alert">{{ pollError }}</p>
      </div>
    </div>
    <footer v-if="wizard" class="panel-foot setup-actions">
      <slot name="back" />
      <button type="button" class="btn primary" :disabled="changingPath" @click="$emit('continue')">
        {{ missingRequired || loadError ? 'Continuar mesmo assim' : 'Continuar' }}
      </button>
    </footer>
  </section>
</template>

