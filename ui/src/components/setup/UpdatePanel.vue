<script setup lang="ts">
// Aba Máquina > Atualizações: versões publicadas, instalar ou voltar com acompanhamento do reinício,
// origem das atualizações (repositório e token) e histórico. O estado fica na store `update`, que continua
// acompanhando a instalação mesmo se o usuário sair da aba.
import { computed, nextTick, onBeforeUnmount, onMounted, ref, watch } from 'vue';
import { ApiError, errMsg } from '@/api/client';
import { SECRET_MASK, type UpdateHistoryEntry, type UpdateInfo, type UpdatePhase } from '@/api/types';
import { confirmDialog } from '@/lib/confirm';
import { issue, type FieldIssue } from '@/lib/fieldIssues';
import { fmtDate } from '@/lib/format';
import { toast } from '@/lib/toast';
import { compareVersions, RESTART_LIMIT_MS, sameVersion, useUpdateStore, vtag } from '@/stores/update';
import AppIcon from '@/components/ui/AppIcon.vue';
import ModalDialog from '@/components/ui/ModalDialog.vue';
import RelTime from '@/components/ui/RelTime.vue';
import SecretInput from '@/components/integrations/SecretInput.vue';

const KIND_PT: Record<UpdateHistoryEntry['kind'], string> = {
  update: 'Atualização',
  rollback: 'Volta manual',
  auto_rollback: 'Volta automática',
};
const PHASE_PT: Record<UpdatePhase, string> = {
  downloading: 'Baixando o binário',
  verifying: 'Conferindo assinatura',
  backup: 'Copiando o banco',
  restarting: 'Reiniciando…',
  failed: 'Falhou',
};
const REPO_RE = /^[A-Za-z0-9_.-]+\/[A-Za-z0-9_.-]+$/;
const limitMin = Math.round(RESTART_LIMIT_MS / 60_000);

const store = useUpdateStore();
const info = computed(() => store.info);
const job = computed(() => info.value?.job ?? null);
const prev = computed(() => info.value?.previous ?? null);
const releases = computed(() => info.value?.releases ?? []);

const loading = ref(false);
const loadError = ref('');
const checking = ref(false);
const acting = ref(false);
const actionError = ref('');
const progressBox = ref<HTMLElement>();
let disposed = false;

/** Job andando no servidor (falha não conta: dá para tentar de novo). */
const jobRunning = computed(() => !!job.value && job.value.phase !== 'failed');
const busy = computed(() => jobRunning.value || store.watching || store.timedOut || store.reloading || acting.value);
const blocked = computed(() => !!info.value?.blockers.length);
const canAct = computed(() => !!info.value && !busy.value && !blocked.value);

async function load() {
  loading.value = true;
  loadError.value = '';
  try {
    const i = await store.load();
    store.follow();
    if (i.checking) void waitCheck();
  } catch (e) {
    // durante o reinício o servidor some: o acompanhamento da store cuida disso
    if (!store.watching && !(e instanceof ApiError && e.shown)) loadError.value = errMsg(e);
  } finally {
    loading.value = false;
  }
}

onMounted(load);
onBeforeUnmount(() => { disposed = true; });

// ---------------------------------------------------------------- verificar
/** Outra verificação já estava rodando no servidor: espera ela terminar (sem ficar consultando para sempre). */
async function waitCheck() {
  for (let n = 0; n < 40 && !disposed; n++) {
    await new Promise(resolve => setTimeout(resolve, 1500));
    if (disposed) return;
    try {
      if (!(await store.load()).checking) return;
    } catch {
      return;
    }
  }
}

async function check() {
  if (checking.value || info.value?.checking) return;
  checking.value = true;
  actionError.value = '';
  try {
    const i = await store.check();
    if (i.checking) await waitCheck();
  } catch (e) {
    if (!(e instanceof ApiError && e.shown)) actionError.value = errMsg(e);
  } finally {
    checking.value = false;
  }
}

// ---------------------------------------------------------------- instalar e voltar
const isCurrent = (version: string) => !!info.value && sameVersion(version, info.value.current);
/** Botão da mais nova vira "Atualizar para vX" quando ela é mais nova que a atual. */
const upgradeLabel = (version: string, index: number) =>
  index === 0 && !!info.value && compareVersions(version, info.value.current) > 0 ? `Atualizar para ${vtag(version)}` : '';

async function start(action: () => Promise<void>) {
  acting.value = true;
  actionError.value = '';
  try {
    await action();
  } catch (e) {
    if (!(e instanceof ApiError && e.shown)) actionError.value = errMsg(e);
    // bloqueado, job de outra pessoa ou versão que sumiu: mostra o estado atual
    if (e instanceof ApiError && (e.status === 400 || e.status === 409)) store.load().catch(() => {});
    return;
  } finally {
    acting.value = false;
  }
  await nextTick();
  progressBox.value?.focus();
}

async function install(version: string) {
  const i = info.value;
  if (!i || !canAct.value) return;
  const older = compareVersions(version, i.current) < 0;
  const steps = 'O deployer baixa o binário, confere a assinatura, faz uma cópia do banco e reinicia. Fica fora do ar alguns segundos. '
    + `Se a versão nova não subir, ele volta sozinho para a ${vtag(i.current)}.`;
  const ok = await confirmDialog(older
    ? {
        title: `Instalar a ${vtag(version)}?`,
        message: 'Versão mais antiga que a atual. O banco fica como está; se a versão atual mudou o banco, '
          + `prefira Voltar para a anterior com restauração do banco. ${steps}`,
        confirm: `Instalar ${vtag(version)}`,
        danger: true,
      }
    : { title: `Atualizar para ${vtag(version)}?`, message: steps, confirm: 'Atualizar', danger: false });
  if (ok) await start(() => store.install(version));
}

const rollbackOpen = ref(false);
const restoreDb = ref(false);
const rollbackBtn = ref<HTMLButtonElement>();
const rollbackBody = ref<HTMLElement>();
const restoreBox = ref<HTMLInputElement>();

async function openRollback() {
  if (!prev.value || !canAct.value) return;
  restoreDb.value = false;
  rollbackOpen.value = true;
  await nextTick();
  // o modal só foca campo de texto sozinho: aqui vai para a caixa do banco ou para o botão de confirmar
  if (restoreBox.value) restoreBox.value.focus();
  else rollbackBody.value?.closest('form')?.querySelector<HTMLButtonElement>('button[type=submit]')?.focus();
}

async function closeRollback() {
  rollbackOpen.value = false;
  await nextTick();
  if (store.watching) progressBox.value?.focus();
  else rollbackBtn.value?.focus();
}

async function doRollback() {
  actionError.value = '';
  try {
    await store.rollback(restoreDb.value && !!prev.value?.backup_at);
  } catch (e) {
    if (e instanceof ApiError && e.status === 409) store.load().catch(() => {});
    throw e;
  }
}

/** Job que falhou: refaz o mesmo pedido (com a confirmação de novo). */
function retryJob() {
  const j = job.value;
  if (!j) return;
  if (j.kind === 'rollback') void openRollback();
  else void install(j.version);
}

// ---------------------------------------------------------------- progresso
const progressVisible = computed(() => store.watching || store.timedOut || store.reloading || jobRunning.value);
/** Destino mostrado no progresso: o que a store acompanha ou, sem isso, o job do servidor. */
const progressTarget = computed(() => {
  if ((store.watching || store.timedOut || store.reloading) && store.target) return store.target;
  return job.value ? { version: job.value.version, kind: job.value.kind } : null;
});
const progressTitle = computed(() => {
  const t = progressTarget.value;
  if (!t) return 'Atualização';
  return t.kind === 'rollback' ? `Voltando para a ${vtag(t.version)}` : `Atualizando para a ${vtag(t.version)}`;
});
const phaseText = computed(() => {
  if (store.reloading) return 'Versão nova no ar. Recarregando a interface…';
  const phase = job.value?.phase;
  if (store.unreachable) {
    return phase === 'downloading' || phase === 'verifying' ? 'Sem resposta do servidor. Tentando de novo…' : 'Reiniciando…';
  }
  if (!phase || phase === 'failed') return 'Reiniciando…';
  return phase === 'downloading' && info.value?.asset ? `Baixando ${info.value.asset}` : PHASE_PT[phase];
});
const showBar = computed(() => job.value?.phase === 'downloading' && !store.unreachable && !store.timedOut && !store.reloading);
const percent = computed(() => {
  const j = job.value;
  if (!j?.total) return null;
  return Math.min(100, Math.max(0, Math.round((j.downloaded / j.total) * 100)));
});
const bytesText = computed(() => {
  const j = job.value;
  if (!j) return '';
  return j.total ? `${fmtBytes(j.downloaded)} de ${fmtBytes(j.total)} (${percent.value}%)` : `${fmtBytes(j.downloaded)} baixados`;
});
const timeoutText = computed(() => store.unreachable
  ? `O servidor não voltou depois de ${limitMin} minutos. Confira na máquina se o serviço do deployer está rodando e veja os logs dele.`
  : `O deployer ainda não reiniciou depois de ${limitMin} minutos. Confira os logs do deployer na máquina.`);

function fmtBytes(n: number) {
  if (n >= 1024 * 1024) return `${(n / (1024 * 1024)).toLocaleString('pt-BR', { minimumFractionDigits: 1, maximumFractionDigits: 1 })} MB`;
  return `${Math.max(0, Math.round(n / 1024)).toLocaleString('pt-BR')} KB`;
}

const reloadNow = () => window.location.reload();

// ---------------------------------------------------------------- origem das atualizações
const settingsForm = ref<HTMLFormElement>();
const draft = ref({ repo: '', token: '' });
/** Havia token salvo quando o rascunho foi montado (controla o "Remover" do campo). */
const draftTokenStored = ref(false);
/** Remonta o SecretInput depois de salvar (ele guarda o próprio estado). */
const secretKey = ref(0);
const savingSettings = ref(false);
const settingsError = ref('');
const fieldIssue = ref<FieldIssue>();
const repoEnv = computed(() => info.value?.repo.source === 'env');
const tokenEnv = computed(() => info.value?.token.source === 'env');
let filled = false;

function fillDraft(i: UpdateInfo) {
  draftTokenStored.value = i.token.source !== 'env' && i.token.value === SECRET_MASK;
  draft.value = {
    // valor padrão não vai para o campo: vazio continua seguindo o padrão
    repo: i.repo.source === 'file' ? i.repo.value : '',
    token: draftTokenStored.value ? SECRET_MASK : '',
  };
  secretKey.value++;
  filled = true;
}

// monta o rascunho uma vez; as consultas seguintes não apagam o que o usuário está digitando
watch(info, i => { if (i && !filled) fillDraft(i); }, { immediate: true });

function clearIssue(field?: string) {
  if (!field || fieldIssue.value?.field === field) fieldIssue.value = undefined;
}

async function focusIssue() {
  await nextTick();
  const el = settingsForm.value?.querySelector<HTMLElement>('[data-field][data-error] :is(input, textarea)');
  if (el && !(el as HTMLInputElement).disabled) el.focus();
  else if (!el && fieldIssue.value) settingsError.value = fieldIssue.value.message;
}

async function saveSettings() {
  const i = info.value;
  if (!i || savingSettings.value) return;
  settingsError.value = '';
  clearIssue();
  // campo vindo de variável de ambiente não é editável: repo manda o valor em uso, token mantém o salvo
  const repo = repoEnv.value ? i.repo.value : draft.value.repo.trim();
  if (!repoEnv.value && repo && !REPO_RE.test(repo)) {
    fieldIssue.value = issue('repo', 'Use o formato dono/repositorio.');
    await focusIssue();
    return;
  }
  savingSettings.value = true;
  try {
    fillDraft(await store.saveSettings({ repo, token: tokenEnv.value ? SECRET_MASK : draft.value.token }));
    toast('Origem das atualizações salva.');
  } catch (e) {
    if (e instanceof ApiError && e.field) fieldIssue.value = issue(e.field, e.message);
    else if (!(e instanceof ApiError && e.shown)) settingsError.value = errMsg(e);
  } finally {
    savingSettings.value = false;
  }
  if (fieldIssue.value) await focusIssue();
}
</script>

<template>
  <section class="card panel">
    <header class="panel-head solo">
      <div>
        <h1>Atualizações</h1>
        <div class="lead">Novas versões do deployer publicadas no GitHub.</div>
      </div>
      <button type="button" class="btn" :disabled="!info || checking || info.checking || busy" @click="check">
        <span v-if="checking || info?.checking" class="spin" />Verificar agora
      </button>
    </header>

    <div class="setup-body">
      <div v-if="loading && !info" class="loading" role="status" aria-label="Carregando atualizações"><span class="spin" /></div>
      <div v-if="loadError" class="setup-stack">
        <p class="err-msg" role="alert">{{ loadError }}</p>
        <div><button type="button" class="btn" :disabled="loading" @click="load">Tentar de novo</button></div>
      </div>

      <template v-if="info">
        <div class="upd-facts">
          <div><span class="fact-k">Versão atual</span><strong>{{ vtag(info.current) }}</strong></div>
          <div><span class="fact-k">Plataforma</span><code>{{ info.platform }}</code></div>
          <div v-if="info.asset"><span class="fact-k">Binário</span><code>{{ info.asset }}</code></div>
        </div>

        <div class="upd-status">
          <!-- só o resultado da verificação é anunciado; o "há X min" muda sozinho e ficaria repetindo -->
          <div class="upd-status" aria-live="polite">
            <p v-if="info.update_available && info.latest" class="upd-new">
              <AppIcon name="rocket" />Nova versão disponível: <strong>{{ vtag(info.latest) }}</strong>
            </p>
            <p v-else-if="info.checked_at && !info.check_error && releases.length" class="hint">Você está na versão mais recente.</p>
            <p v-if="checking || info.checking" class="hint upd-checked"><span class="spin" />Verificando no GitHub…</p>
          </div>
          <template v-if="!checking && !info.checking">
            <p v-if="info.checked_at" class="hint">Verificado <RelTime :at="info.checked_at" />.</p>
            <p v-else class="hint">Ainda não verificado. Clique em Verificar agora.</p>
          </template>
          <p v-if="info.check_error" class="err-msg" role="alert">Falha ao verificar: {{ info.check_error }}</p>
          <p v-if="!info.asset && info.checked_at && releases.length" class="hint">
            Nenhum binário publicado para esta plataforma (<code>{{ info.platform }}</code>).
          </p>
        </div>

        <div v-if="progressVisible" ref="progressBox" class="upd-progress" role="region" tabindex="-1" aria-labelledby="update-progress-title">
          <strong id="update-progress-title">{{ progressTitle }}</strong>
          <p v-if="!store.timedOut" class="upd-phase" aria-live="polite" aria-atomic="true">
            <span v-if="!store.reloading" class="spin" />{{ phaseText }}
          </p>
          <template v-if="showBar">
            <div class="upd-bar" :class="{ indeterminate: percent == null }" role="progressbar" aria-label="Download do binário"
              aria-valuemin="0" aria-valuemax="100" :aria-valuenow="percent ?? undefined" :aria-valuetext="bytesText">
              <span :style="percent != null ? { width: `${percent}%` } : undefined" />
            </div>
            <p class="hint">{{ bytesText }}</p>
          </template>
          <p v-if="store.unreachable && !store.timedOut" class="hint">
            O servidor fica fora do ar alguns segundos enquanto reinicia. A página recarrega sozinha quando a versão nova responder.
          </p>
          <p v-if="store.pollError" class="hint warn">{{ store.pollError }}{{ store.watching ? ' Tentando de novo…' : '' }}</p>
          <template v-if="store.timedOut">
            <p class="err-msg" role="alert">{{ timeoutText }}</p>
            <div class="setup-actions">
              <button type="button" class="btn" @click="store.keepWaiting()">Esperar mais {{ limitMin }} minutos</button>
              <button type="button" class="btn" @click="reloadNow">Recarregar a página</button>
            </div>
          </template>
        </div>

        <div v-if="store.failure" class="upd-error" role="alert">
          <strong>{{ store.failure.title }}</strong>
          <p v-if="store.failure.detail">{{ store.failure.detail }}</p>
          <div><button type="button" class="btn sm" @click="store.dismissFailure()">Fechar aviso</button></div>
        </div>
        <div v-else-if="job?.phase === 'failed' && !store.watching" class="upd-error" role="alert">
          <strong>{{ job.kind === 'rollback' ? `Não deu para voltar para a ${vtag(job.version)}.` : `Não deu para atualizar para a ${vtag(job.version)}.` }}</strong>
          <p v-if="job.error">{{ job.error }}</p>
          <div><button type="button" class="btn sm" :disabled="!canAct" @click="retryJob">Tentar de novo</button></div>
        </div>

        <div v-if="info.blockers.length" class="setup-warning" role="status">
          <strong>Instalar e voltar de versão estão bloqueados agora:</strong>
          <ul class="upd-blockers">
            <li v-for="blocker in info.blockers" :key="blocker">{{ blocker }}</li>
          </ul>
        </div>

        <p v-if="actionError" class="err-msg" role="alert">{{ actionError }}</p>

        <div v-if="prev" class="setup-actions upd-prev">
          <span>Versão anterior guardada: <strong>{{ vtag(prev.version) }}</strong> (desde {{ fmtDate(prev.since) }})</span>
          <button ref="rollbackBtn" type="button" class="btn" :disabled="!canAct" @click="openRollback">
            <AppIcon name="clockBack" />Voltar para {{ vtag(prev.version) }}
          </button>
        </div>
      </template>
    </div>

    <template v-if="info">
      <div class="panel-sub"><h2>Versões publicadas</h2><span class="count">{{ releases.length }}</span></div>
      <div v-if="!releases.length" class="setup-body">
        <p class="hint">{{ info.checked_at ? 'Nenhuma versão publicada no repositório.' : 'Clique em Verificar agora para buscar as versões publicadas.' }}</p>
      </div>
      <article v-for="(release, index) in releases" :key="release.tag" class="upd-release" :class="{ current: isCurrent(release.version) }"
        :aria-label="`Versão ${vtag(release.version)}`">
        <div class="setup-actions">
          <strong>{{ vtag(release.version) }}</strong>
          <span v-if="release.name && release.name !== release.tag && release.name !== release.version" class="upd-name">{{ release.name }}</span>
          <span v-if="isCurrent(release.version)" class="pill success">Atual</span>
          <span v-if="release.prerelease" class="pill queued">Pré-release</span>
          <span v-if="release.published_at" class="hint">publicada <RelTime :at="release.published_at" /></span>
          <span class="upd-spacer" />
          <a class="btn sm ghost" :href="release.url" target="_blank" rel="noopener noreferrer"
            :aria-label="`Página da ${vtag(release.version)} no GitHub (abre em nova aba)`">
            <AppIcon name="external" cls="sm" />GitHub
          </a>
          <template v-if="!isCurrent(release.version)">
            <button v-if="release.installable" type="button" class="btn sm" :class="{ primary: upgradeLabel(release.version, index) }"
              :disabled="!canAct" :aria-label="upgradeLabel(release.version, index) || `Instalar ${vtag(release.version)}`"
              @click="install(release.version)">
              {{ upgradeLabel(release.version, index) || 'Instalar' }}
            </button>
            <span v-else-if="release.reason" class="hint">{{ release.reason }}</span>
          </template>
        </div>
        <details v-if="(release.notes || '').trim()" :open="index === 0">
          <summary>Notas da versão</summary>
          <div class="upd-notes">{{ release.notes }}</div>
        </details>
        <p v-else class="hint">Sem notas.</p>
      </article>

      <div class="panel-sub"><h2>Origem das atualizações</h2></div>
      <form ref="settingsForm" novalidate @submit.prevent="saveSettings">
        <fieldset class="setup-body" :disabled="savingSettings">
          <div class="fld" data-field="repo" :data-error="fieldIssue?.field === 'repo' ? fieldIssue.message : undefined"
            @input="clearIssue('repo')">
            <label for="update-repo">Repositório</label>
            <input v-if="repoEnv" id="update-repo" :value="info.repo.value" type="text" disabled aria-describedby="update-repo-env" />
            <input v-else id="update-repo" v-model="draft.repo" type="text" spellcheck="false" autocomplete="off" autocapitalize="none"
              :placeholder="info.repo.source === 'default' ? info.repo.value : 'dono/repositorio'" aria-describedby="update-repo-hint" />
            <div v-if="repoEnv" id="update-repo-env" class="hint">
              Definido por variável de ambiente. Para editar aqui, remova a variável e reinicie o deployer.
            </div>
            <div v-else id="update-repo-hint" class="hint">
              No formato <code>dono/repositorio</code> do GitHub. Vazio usa o repositório padrão.
            </div>
          </div>
          <div class="fld" data-field="token" :data-error="fieldIssue?.field === 'token' ? fieldIssue.message : undefined"
            @input="clearIssue('token')" @change="clearIssue('token')">
            <label for="update-token">Token (opcional)</label>
            <input v-if="tokenEnv" id="update-token" :value="info.token.value" type="password" disabled aria-describedby="update-token-env" />
            <SecretInput v-else :key="secretKey" v-model="draft.token" :stored="draftTokenStored" input-id="update-token"
              placeholder="Só para repositório privado" />
            <div v-if="tokenEnv" id="update-token-env" class="hint">
              Definido por variável de ambiente. Para editar aqui, remova a variável e reinicie o deployer.
            </div>
            <div v-else class="hint">Só para repositório privado: token do GitHub com leitura do conteúdo do repositório.</div>
          </div>
          <p v-if="settingsError" class="err-msg" role="alert">{{ settingsError }}</p>
          <div class="setup-actions">
            <button type="submit" class="btn primary" :disabled="savingSettings || (repoEnv && tokenEnv)">
              {{ savingSettings ? 'Salvando…' : 'Salvar origem' }}
            </button>
          </div>
        </fieldset>
      </form>

      <div class="panel-sub"><h2>Histórico</h2><span class="count">{{ info.history.length }}</span></div>
      <div v-if="!info.history.length" class="setup-body">
        <p class="hint">Nenhuma atualização feita por aqui ainda.</p>
      </div>
      <div v-else class="table-wrap">
        <table class="tbl">
          <thead><tr><th>Quando</th><th>Tipo</th><th>Versões</th><th>Resultado</th><th>Mensagem</th></tr></thead>
          <tbody>
            <tr v-for="(entry, index) in info.history" :key="`${entry.at}-${index}`">
              <td class="num">{{ fmtDate(entry.at) }}</td>
              <td>{{ KIND_PT[entry.kind] ?? entry.kind }}</td>
              <td class="upd-versions">
                <code>{{ entry.from ? vtag(entry.from) : '—' }}</code><span aria-hidden="true"> → </span><span class="sr-only"> para </span><code>{{ entry.to ? vtag(entry.to) : '—' }}</code>
              </td>
              <td><span class="pill" :class="entry.ok ? 'success' : 'failed'">{{ entry.ok ? 'Sucesso' : 'Falhou' }}</span></td>
              <td class="upd-msg">{{ entry.message ?? '' }}</td>
            </tr>
          </tbody>
        </table>
      </div>
    </template>

    <ModalDialog v-if="rollbackOpen && prev" :title="`Voltar para ${vtag(prev.version)}?`" :submit="`Voltar para ${vtag(prev.version)}`"
      narrow :save="doRollback" @close="closeRollback">
      <template #left><span /></template>
      <div ref="rollbackBody" class="upd-modal-body">
        <p>O deployer volta para o binário da {{ vtag(prev.version) }} guardado nesta máquina e reinicia. Fica fora do ar alguns segundos.</p>
        <label v-if="prev.backup_at" class="switch-row">
          <input ref="restoreBox" v-model="restoreDb" type="checkbox" style="width: 16px; height: 16px; accent-color: var(--accent)" />
          <span class="txt">
            <b>Restaurar também o banco de {{ fmtDate(prev.backup_at) }}</b>
            <span>Perde execuções, logs e alterações feitas depois.</span>
          </span>
        </label>
        <p v-else class="hint">Não há cópia do banco guardada dessa versão; o banco fica como está.</p>
      </div>
    </ModalDialog>
  </section>
</template>
