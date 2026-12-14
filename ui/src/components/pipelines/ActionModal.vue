<script setup lang="ts">
import { computed, nextTick, onMounted, reactive, ref, type Component } from 'vue';
import { api, ApiError } from '@/api/client';
import { emptyAction, type Action, type ActionGroup, type ActionKind, type Integration, type IntegrationKind, type Id } from '@/api/types';
import ModalDialog from '@/components/ui/ModalDialog.vue';
import { combine, issue, type FieldIssue, type Validation } from '@/lib/fieldIssues';
import { toast } from '@/lib/toast';
import ActionNode from './ActionNode.vue';
import VarChips from './VarChips.vue';
import IntegrationPicker from './IntegrationPicker.vue';
import ActionControlFields from './ActionControlFields.vue';
import SshFields from './kinds/SshFields.vue';
import EarlyExitFields from './kinds/EarlyExitFields.vue';
import SftpFields from './kinds/SftpFields.vue';
import CopyFields from './kinds/CopyFields.vue';
import EmailFields from './kinds/EmailFields.vue';
import WebhookFields from './kinds/WebhookFields.vue';
import ChatFields from './kinds/ChatFields.vue';
import ApprovalFields from './kinds/ApprovalFields.vue';

// Criar/editar uma acao de um grupo. `save` grava o grupo inteiro (PUT do pipeline) e devolve false se falhar.
// Os campos de cada tipo novo ficam em ./kinds/*.vue: recebem `action` (o rascunho reativo, editado no lugar)
// e expoem `validate(): Validation`. Mesmo contrato para ActionControlFields.
const props = defineProps<{
  group: ActionGroup;
  actionNames?: string[];
  list: Action[];
  /** posicao: indice da acao editada, ou onde inserir a nova */
  index: number;
  editing: boolean;
  /** projeto do pipeline (filtra as integracoes) */
  projectId: Id;
  save: (group: ActionGroup, list: Action[]) => Promise<boolean>;
}>();
const emit = defineEmits<{ close: [] }>();

const KIND_DEFAULT_NAME: Record<ActionKind, string> = {
  shell: 'Executar script', ssh: 'Executar comandos (SSH)', webhook: 'Chamar webhook HTTP',
  teams: 'Avisar no Teams', telegram: 'Avisar no Telegram', discord: 'Avisar no Discord', slack: 'Avisar no Slack',
  email: 'Enviar e-mail', approval: 'Aprovação', sftp: 'Enviar arquivos (SFTP)', ftp: 'Enviar arquivos (FTP)', copy: 'Copiar arquivos',
  early_exit: 'Encerrar execução',
};
const shells: [string, string][] = [['', 'Padrão do sistema (bash no Linux, pwsh no Windows)'], ['bash', 'bash'], ['sh', 'sh'], ['pwsh', 'PowerShell (pwsh)'], ['cmd', 'cmd']];
const kinds: [ActionKind, string, string][] = [
  ['shell', 'Shell', 'Script no servidor'],
  ['ssh', 'SSH', 'Comandos num servidor externo'],
  ['sftp', 'SFTP', 'Enviar arquivos'],
  ['ftp', 'FTP', 'Enviar arquivos (FTP/FTPS)'],
  ['copy', 'Copiar arquivos', 'Pasta local para outra'],
  ['teams', 'Microsoft Teams', 'Cartão num canal'],
  ['telegram', 'Telegram', 'Mensagem pelo bot'],
  ['discord', 'Discord', 'Mensagem num canal'],
  ['slack', 'Slack', 'Mensagem num canal'],
  ['email', 'E-mail', 'Por SMTP'],
  ['webhook', 'Webhook HTTP', 'Chamar qualquer API'],
  ['approval', 'Aprovação', 'Esperar alguém aprovar'],
  ['early_exit', 'Encerrar execução', 'Termina o run com sucesso'],
];
const KIND_INFO = Object.fromEntries(kinds.map(([k, l, d]) => [k, { label: l, desc: d }])) as Record<ActionKind, { label: string; desc: string }>;
/** catalogo da etapa de escolha, agrupado como no Buddy */
const KIND_GROUPS: [string, ActionKind[]][] = [
  ['Executar', ['shell', 'ssh']],
  ['Arquivos', ['sftp', 'ftp', 'copy']],
  ['Avisar', ['teams', 'telegram', 'discord', 'slack', 'email']],
  ['Outros', ['webhook', 'approval', 'early_exit']],
];
/** tipo de integracao de cada tipo de acao (como ActionKind::integration_kind no servidor) */
const INTEGRATION_KIND: Partial<Record<ActionKind, IntegrationKind>> = {
  ssh: 'ssh', sftp: 'ssh', ftp: 'ftp', email: 'smtp', teams: 'teams', telegram: 'telegram', discord: 'discord', slack: 'slack', webhook: 'webhook',
};
const KIND_FIELDS: Partial<Record<ActionKind, Component>> = {
  ssh: SshFields, sftp: SftpFields, ftp: SftpFields, copy: CopyFields, email: EmailFields, webhook: WebhookFields, discord: ChatFields, slack: ChatFields, approval: ApprovalFields, early_exit: EarlyExitFields,
};

const original: Action = props.editing ? props.list[props.index] : emptyAction();
const otherActionNames = computed(() => {
  const names = [...(props.actionNames ?? [])];
  const ownIndex = props.editing ? names.indexOf(original.name.trim()) : -1;
  if (ownIndex !== -1) names.splice(ownIndex, 1);
  return names;
});
// rascunho com todos os campos (acoes antigas sem os campos novos ganham o padrao)
const draft = reactive<Action>({ ...emptyAction(), ...JSON.parse(JSON.stringify(original)) });
const kind = computed({ get: () => draft.kind, set: (k: ActionKind) => { draft.kind = k; } });
// nova acao comeca escolhendo o tipo; editar abre direto na configuracao
const step = ref<'pick' | 'form'>(props.editing ? 'form' : 'pick');
const picked = ref(props.editing);
const tab = ref('main');
const tabs = computed(() => [
  { key: 'main', label: 'Ação' },
  { key: 'conditions', label: 'Condições', count: draft.conditions.length },
  { key: 'options', label: 'Opções' },
]);
const nameEl = ref<HTMLInputElement>();
function pick(k: ActionKind) {
  // trocar para um tipo que usa outra integracao (ex.: SFTP <-> FTP) nao deixa a anterior escolhida
  if (INTEGRATION_KIND[k] !== INTEGRATION_KIND[draft.kind]) draft.integration_id = null;
  kind.value = k;
  picked.value = true;
  step.value = 'form';
  tab.value = 'main';
  nextTick(() => nameEl.value?.focus());
}

const integrations = ref<Integration[]>([]);
onMounted(async () => {
  try { integrations.value = (await api<Integration[]>('GET', '/api/integrations')) || []; } catch { /* sem integracoes */ }
});
const integrationKind = computed(() => INTEGRATION_KIND[draft.kind]);

// campos antigos (shell / Teams / Telegram) continuam aqui
const isMsg = computed(() => draft.kind === 'teams' || draft.kind === 'telegram');
const scriptShell = ref(original.kind === 'shell' ? original.script : '');
const scriptMsg = ref(original.kind === 'teams' || original.kind === 'telegram' ? original.script : '');
const urlTeams = ref(original.kind === 'teams' ? original.url || '' : '');
const timeout = ref(original.timeout_secs != null ? String(original.timeout_secs) : '');
const timeoutEl = ref<HTMLInputElement>();
const msgEl = ref<HTMLTextAreaElement>();

type Validator = { validate?: () => Validation };
const kindFields = ref<Validator | null>(null);
const controlFields = ref<Validator | null>(null);

// insere texto no cursor do textarea e devolve o novo valor
function insertAt(ta: HTMLTextAreaElement | undefined, cur: string, text: string, set: (v: string) => void) {
  const s = ta?.selectionStart ?? cur.length;
  const e = ta?.selectionEnd ?? s;
  set(cur.slice(0, s) + text + cur.slice(e));
  nextTick(() => {
    if (!ta) return;
    ta.focus();
    ta.selectionStart = ta.selectionEnd = s + text.length;
  });
}
function setParam(key: 'parse_mode' | 'attach_log', value: string) {
  draft.params = { ...draft.params, [key]: value };
}
function onTab(ev: KeyboardEvent) {
  if (ev.key !== 'Tab' || ev.shiftKey) return;
  ev.preventDefault();
  insertAt(ev.target as HTMLTextAreaElement, scriptShell.value, '  ', v => (scriptShell.value = v));
}

async function doSave() {
  if (step.value === 'pick') return 'Escolha o tipo da ação.';
  const k = draft.kind;
  const issues: FieldIssue[] = [];
  const name = draft.name.trim() || KIND_DEFAULT_NAME[k];
  if (!name) issues.push(issue('name', 'Informe o nome da ação.'));
  const to = timeout.value.trim();
  const timeoutSecs = to === '' ? null : Number(to);
  const invalidTimeout = k !== 'early_exit' && (timeoutEl.value?.validity.badInput
    || (timeoutSecs !== null && (!Number.isInteger(timeoutSecs) || timeoutSecs < 1 || timeoutSecs > 604800)));
  const act: Action = JSON.parse(JSON.stringify(draft));
  act.name = name;
  act.timeout_secs = timeoutSecs;
  if (!integrationKind.value) act.integration_id = null;
  if (k !== 'shell') act.shell = null;
  if (k === 'early_exit') {
    // So a mensagem vale: o servidor ignora o resto, entao zera para nao deixar valor escondido.
    act.continue_on_error = false;
    act.timeout_secs = null;
    act.retries = 0;
    act.retry_interval_secs = 0;
    act.workdir = null;
    act.url = act.token = act.chat_id = null;
    act.params = {};
  }
  if (k === 'shell') {
    if (!scriptShell.value.trim()) issues.push(issue('script', 'Informe o script da ação.'));
    act.script = scriptShell.value;
    act.workdir = (draft.workdir || '').trim() || null;
    act.url = act.token = act.chat_id = null;
  } else if (k === 'teams' || k === 'telegram') {
    act.script = scriptMsg.value;
    act.workdir = null;
    if (k === 'teams') {
      const url = urlTeams.value.trim();
      if (!url && !act.integration_id) issues.push(issue('url', 'Informe a URL do webhook ou escolha uma integração.'));
      act.url = url || null;
      act.token = act.chat_id = null;
    } else {
      const tk = (draft.token || '').trim();
      const ch = (draft.chat_id || '').trim();
      if (!act.integration_id) {
        if (!tk) issues.push(issue('token', 'Informe o token do bot ou escolha uma integração.'));
        if (!ch) issues.push(issue('chat_id', 'Informe o Chat ID.'));
      }
      act.token = tk || null;
      act.chat_id = ch || null;
      // so o formato e o anexo do log; remove restos de outro tipo
      act.params = {};
      for (const key of ['parse_mode', 'attach_log'] as const) {
        const value = draft.params?.[key];
        if (value) act.params[key] = value;
      }
      if (original.kind === 'telegram') act.url = original.url || null; // base da API (opcional, so pela API) continua
      else act.url = null;
    }
  }
  const validation = combine(
    issues,
    kindFields.value?.validate?.(),
    invalidTimeout ? issue('timeout_secs', 'Use de 1 a 604800 segundos') : null,
    controlFields.value?.validate?.(),
  );
  if (validation) return validation;

  const next = props.list.slice();
  const index = props.editing ? props.index : Math.min(props.index, next.length);
  if (props.editing) next[index] = act;
  else next.splice(index, 0, act);
  try {
    if (!(await props.save(props.group, next))) return 'Não foi possível salvar.';
  } catch (error) {
    if (error instanceof ApiError && error.field) {
      const prefix = `${props.group}.${index}.`;
      return error.field.startsWith(prefix) ? issue(error.field.slice(prefix.length), error.message) : error.message;
    }
    throw error;
  }
  toast(props.editing ? 'Ação salva.' : 'Ação adicionada.');
}
</script>

<template>
  <ModalDialog
    v-if="step === 'pick'" :title="editing ? 'Trocar tipo da ação' : 'Nova ação'" subtitle="Escolha o que a ação faz"
    wide hide-submit :save="doSave" @close="emit('close')"
  >
    <template #left><span class="kbd-hint">Clique no tipo para continuar</span></template>
    <template v-if="picked" #head-right>
      <button type="button" class="btn sm ghost" @click="step = 'form'">Voltar</button>
    </template>
    <div v-for="[title, list] in KIND_GROUPS" :key="title" class="kgroup">
      <span class="kgroup-t">{{ title }}</span>
      <div class="kinds">
        <button v-for="k in list" :key="k" type="button" class="kind" :class="{ sel: picked && k === kind }" @click="pick(k)">
          <ActionNode :kind="k" /><span><b>{{ KIND_INFO[k].label }}</b><small>{{ KIND_INFO[k].desc }}</small></span>
        </button>
      </div>
    </div>
  </ModalDialog>

  <ModalDialog
    v-else v-model:tab="tab" :title="editing ? draft.name || KIND_DEFAULT_NAME[kind] : 'Nova ação'"
    :subtitle="`${KIND_INFO[kind].label} · ${KIND_INFO[kind].desc}`" :tabs="tabs" wide :save="doSave" @close="emit('close')"
  >
    <template #icon><ActionNode :kind="kind" /></template>
    <template #head-right>
      <button type="button" class="btn sm ghost" @click="step = 'pick'">Trocar tipo</button>
    </template>

    <div v-show="tab === 'main'" data-tab-pane="main" class="pane">
      <div class="fld" data-field="name"><label>Nome da ação</label><input ref="nameEl" v-model="draft.name" type="text" :placeholder="KIND_DEFAULT_NAME[kind]" /></div>

      <IntegrationPicker v-model="draft.integration_id" :kind="integrationKind" :integrations="integrations" :project-id="projectId" :required="kind !== 'teams' && kind !== 'telegram' && kind !== 'discord' && kind !== 'slack' && kind !== 'webhook'" />

      <div v-if="kind === 'shell'" class="pane">
        <div class="fld" data-field="script"><label>Script <span class="req-mark" aria-hidden="true" style="color: var(--err)">*</span></label>
          <textarea v-model="scriptShell" class="code" spellcheck="false" placeholder="git fetch origin develop&#10;git reset --hard FETCH_HEAD&#10;./bin/cake migrations migrate" @keydown="onTab" />
          <div class="hint">Cada linha roda no shell escolhido, na máquina do Deployer. As variáveis do pipeline e as <code>DEPLOYER_*</code> estão no ambiente.</div></div>
        <div class="two">
          <div class="fld" data-field="workdir"><label>Pasta</label><input :value="draft.workdir || ''" type="text" placeholder="Pasta do pipeline" style="font-family: var(--mono)" @input="draft.workdir = ($event.target as HTMLInputElement).value" /></div>
          <div class="fld" data-field="shell"><label>Shell</label><select :value="draft.shell || ''" @change="draft.shell = ($event.target as HTMLSelectElement).value || null"><option v-for="[v, l] in shells" :key="v" :value="v">{{ l }}</option></select></div>
        </div>
      </div>
      <div v-else-if="kind === 'teams'">
        <div class="fld" data-field="url"><label>URL do webhook <span v-if="!draft.integration_id" class="req-mark" aria-hidden="true" style="color: var(--err)">*</span></label><input v-model="urlTeams" type="text" autocomplete="off" :placeholder="draft.integration_id ? 'Da integração' : '${TEAMS_WEBHOOK}'" style="font-family: var(--mono)" />
          <div class="hint">Com uma integração escolhida, deixe vazio. Sem integração, guarde a URL numa variável <b>secreta</b> e use <code>${TEAMS_WEBHOOK}</code>.</div></div>
      </div>
      <div v-else-if="kind === 'telegram'">
        <div class="two">
          <div class="fld" data-field="token"><label>Token do bot <span v-if="!draft.integration_id" class="req-mark" aria-hidden="true" style="color: var(--err)">*</span></label><input :value="draft.token || ''" type="text" autocomplete="off" :placeholder="draft.integration_id ? 'Da integração' : '${TELEGRAM_TOKEN}'" style="font-family: var(--mono)" @input="draft.token = ($event.target as HTMLInputElement).value" /><div class="hint">Use uma integração ou uma variável secreta.</div></div>
          <div class="fld" data-field="chat_id"><label>Chat ID <span v-if="!draft.integration_id" class="req-mark" aria-hidden="true" style="color: var(--err)">*</span></label><input :value="draft.chat_id || ''" type="text" autocomplete="off" :placeholder="draft.integration_id ? 'Da integração' : '-1001234567890'" style="font-family: var(--mono)" @input="draft.chat_id = ($event.target as HTMLInputElement).value" /></div>
        </div>
        <div class="two">
          <div class="fld" data-field="params.parse_mode"><label>Formato da mensagem</label>
            <select :value="draft.params?.parse_mode ?? ''" @change="setParam('parse_mode', ($event.target as HTMLSelectElement).value)">
              <option value="">Texto puro</option>
              <option value="markdown">Markdown</option>
              <option value="markdown_v2">MarkdownV2</option>
              <option value="html">HTML</option>
            </select>
            <div class="hint">A mensagem padrão e os valores de ${VAR} são escapados para o formato escolhido. O texto que você escrever vai como está; não use ${VAR} dentro de código, links ou atributos.</div></div>
          <div class="fld" data-field="params.attach_log"><label>Anexar log</label>
            <select :value="draft.params?.attach_log ?? ''" @change="setParam('attach_log', ($event.target as HTMLSelectElement).value)">
              <option value="">Não anexar</option>
              <option value="failed_step">Do passo que falhou</option>
              <option value="run">Da execução inteira</option>
            </select>
            <div class="hint">Vai como arquivo .txt logo depois da mensagem, com segredos mascarados. Até 1 MB: se passar, vão as últimas linhas.</div></div>
        </div>
      </div>
      <component :is="KIND_FIELDS[kind]" v-else-if="KIND_FIELDS[kind]" ref="kindFields" :action="draft" />

      <div v-if="isMsg">
        <div class="fld" data-field="script"><label>Mensagem</label>
          <textarea ref="msgEl" v-model="scriptMsg" spellcheck="false" rows="4" placeholder="Vazio = mensagem padrão com pipeline, status, passo que falhou, commit e link." />
          <div class="hint">Clique numa variável para inserir:</div>
          <VarChips @insert="t => insertAt(msgEl, scriptMsg, t, v => (scriptMsg = v))" /></div>
      </div>
    </div>

    <div v-show="tab === 'options'" data-tab-pane="options" class="pane">
      <div v-if="kind !== 'early_exit'" class="optbox" data-field="continue_on_error">
        <span class="k">Se a ação falhar</span>
        <label class="radio"><input v-model="draft.continue_on_error" type="radio" name="on-fail" :value="false" />Parar o pipeline</label>
        <label class="radio"><input v-model="draft.continue_on_error" type="radio" name="on-fail" :value="true" />Seguir para a próxima ação<small>a falha fica como erro ignorado e roda Ao ignorar erro no fim</small></label>
      </div>
      <div v-if="kind !== 'early_exit'" class="optbox fld" data-field="timeout_secs">
        <span class="k">Tempo limite</span>
        <div class="unit"><input ref="timeoutEl" :value="timeout" type="number" min="1" max="604800" step="1" placeholder="Sem limite" aria-label="Tempo limite em segundos" @input="timeout = ($event.target as HTMLInputElement).value" /><span>segundos</span></div>
      </div>
    </div>
    <ActionControlFields ref="controlFields" :action="draft" :group="group" :tab="tab" :action-names="otherActionNames" />
  </ModalDialog>
</template>

<style scoped>
.pane { display: flex; flex-direction: column; gap: 16px; }
.kgroup { display: flex; flex-direction: column; gap: 8px; }
.kgroup-t { font-size: 10.5px; font-weight: 650; letter-spacing: .07em; text-transform: uppercase; color: var(--muted); }
.unit input { max-width: 180px; }
</style>
