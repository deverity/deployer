<script setup lang="ts">
import { computed, nextTick, reactive, ref, watch } from 'vue';
import { api, ApiError, errMsg } from '@/api/client';
import { SECRET_MASK } from '@/api/types';
import { issue, type FieldIssue } from '@/lib/fieldIssues';
import type { Integration, IntegrationInput, IntegrationKind, TestResult } from '@/api/types';
import { toast } from '@/lib/toast';
import { useCatalogStore } from '@/stores/catalog';
import AppIcon from '@/components/ui/AppIcon.vue';
import ModalDialog from '@/components/ui/ModalDialog.vue';
import SegControl from '@/components/ui/SegControl.vue';
import KindBadge from './KindBadge.vue';
import SecretInput from './SecretInput.vue';
import { KIND_ORDER, KINDS } from './kinds';

const props = defineProps<{ item: Integration | null }>();
const emit = defineEmits<{ close: []; saved: [] }>();
const catalog = useCatalogStore();
catalog.ensureBase();

const editing = !!props.item;
const kind = ref<IntegrationKind>(props.item?.kind ?? 'ssh');
const name = ref(props.item?.name ?? '');
const scope = ref<string>(props.item?.project_id != null ? String(props.item.project_id) : '');

// campos de configuracao (todos como texto) e segredos (valor a enviar, ver SecretInput)
const st = props.item?.settings ?? {};
function defaultPort(k: IntegrationKind, tls?: string) {
  if (k === 'smtp') return '587';
  if (k === 'ftp') return tls === 'implicit' ? '990' : '21';
  return '22';
}
const f = reactive({
  host: st.host ?? '',
  port: kind.value === 'ftp' ? st.port?.trim() || defaultPort(kind.value, st.tls) : st.port ?? defaultPort(kind.value),
  username: st.username ?? '', host_key: st.host_key ?? '',
  from: st.from ?? '', tls: kind.value === 'ftp' ? st.tls?.trim() || 'explicit' : st.tls ?? 'starttls',
  mode: st.mode || 'passive', timeout_secs: st.timeout_secs ?? '',
  chat_id: st.chat_id ?? '', api_url: st.api_url ?? '',
  base_url: st.base_url ?? '', headers: st.headers ?? '',
});
const sc = props.item?.secrets ?? {};
const stored = (k: string) => !!sc[k];
const secrets = reactive<Record<string, string>>({
  password: sc.password ?? '', private_key: sc.private_key ?? '', passphrase: sc.passphrase ?? '',
  url: sc.url ?? '', token: sc.token ?? '', auth_header: sc.auth_header ?? '',
});
const auth = ref<string>(stored('private_key') ? 'key' : 'password');
const verifyCert = ref(st.verify_cert !== 'false');
// SSH: na edição, host key vazia mantém a guardada; esquecer é um pedido explícito.
const storedHostKey = (st.host_key ?? '').trim();
const forgetKey = ref(false);
function forgetHostKey() {
  forgetKey.value = true;
  f.host_key = '';
  result.value = null;
}
function undoForget() {
  forgetKey.value = false;
  f.host_key = storedHostKey;
}

const SECRET_LABELS: Record<string, string> = {
  password: 'a senha', private_key: 'a chave privada', passphrase: 'a senha da chave',
  token: 'o token', auth_header: 'o cabeçalho de autorização', url: 'a URL do webhook',
};

/** Mesma origem (esquema, host e porta) de uma URL; texto inválido vale como está. */
function origin(value: string, fallback = '') {
  const text = value.trim() || fallback;
  try { return new URL(text).origin; } catch { return text; }
}

/** O que mudou no destino dos segredos em relação ao salvo ('' = nada). Mesmas regras da API. */
function endpointChange(): string {
  if (!editing) return '';
  const t = (v: string | undefined) => (v ?? '').trim();
  const port = (v: string | undefined, def: string) => t(v) || def;
  const k = kind.value;
  if (k === 'ssh' || k === 'ftp' || k === 'smtp') {
    const def = (tls: string | undefined) => k === 'ssh' ? '22' : k === 'ftp'
      ? (t(tls) === 'implicit' ? '990' : '21')
      : (t(tls) === 'tls' ? '465' : '587');
    if (t(f.host).toLowerCase() !== t(st.host).toLowerCase()) return 'Você mudou o servidor';
    if (port(f.port, def(f.tls)) !== port(st.port, def(st.tls))) return 'Você mudou a porta';
    if (t(f.username) !== t(st.username)) return 'Você mudou o usuário';
    if (k !== 'ssh' && t(st.tls) !== 'none' && f.tls === 'none') return 'Você desligou a criptografia';
    if (k === 'ftp' && t(st.tls) !== 'none' && st.verify_cert !== 'false' && f.tls !== 'none' && !verifyCert.value) {
      return 'Você desligou a verificação do certificado';
    }
  }
  if (k === 'telegram' && origin(f.api_url, 'https://api.telegram.org') !== origin(st.api_url ?? '', 'https://api.telegram.org')) {
    return 'Você mudou a URL da API';
  }
  if (k === 'webhook' && origin(f.base_url) !== origin(st.base_url ?? '')) return 'Você mudou a URL base';
  return '';
}
const hostMoved = computed(() => kind.value === 'ssh' && !!storedHostKey && !forgetKey.value
  && (endpointChange() === 'Você mudou o servidor' || endpointChange() === 'Você mudou a porta'));
const advanced = ref(!!f.api_url || (kind.value === 'ftp' && (st.mode === 'active' || !!st.timeout_secs)));
const dialog = ref<InstanceType<typeof ModalDialog>>();

// ao trocar o tipo (so na criacao) ajusta a porta padrao se ainda nao foi mexida
function pick(k: IntegrationKind) {
  if (editing) return;
  if (k === 'ftp' && !['explicit', 'implicit', 'none'].includes(f.tls)) f.tls = 'explicit';
  if (k === 'smtp' && !['starttls', 'tls', 'none'].includes(f.tls)) f.tls = 'starttls';
  if (['ssh', 'smtp', 'ftp'].includes(k) && ['22', '587', '21', '990'].includes(f.port)) {
    f.port = defaultPort(k, f.tls);
  }
  kind.value = k;
  result.value = null;
}

watch(() => f.tls, tls => {
  if (kind.value !== 'ftp') return;
  if (f.port === '21' && tls === 'implicit') f.port = '990';
  if (f.port === '990' && tls !== 'implicit') f.port = '21';
});

/** Monta o corpo a enviar ou devolve as falhas de validação por campo. */
function build(): IntegrationInput | FieldIssue[] {
  const n = name.value.trim();
  const errors: FieldIssue[] = [];
  if (!n) errors.push(issue('name', 'Informe o nome.'));
  else if ([...n].length > 80) errors.push(issue('name', 'Use até 80 caracteres.'));
  const t = (v: string) => v.trim();
  const settings: Record<string, string> = {};
  const secs: Record<string, string> = {};
  const need = (field: string, value: string, message: string) => {
    if (!t(value)) errors.push(issue(field, message));
  };
  const checkPort = () => {
    const port = t(f.port);
    if (!/^\d+$/.test(port) || Number(port) < 1 || Number(port) > 65535) {
      errors.push(issue('port', 'Informe uma porta de 1 a 65535.'));
    }
  };
  const checkUrl = (field: string, value: string) => {
    try {
      if (['http:', 'https:'].includes(new URL(t(value)).protocol)) return;
    } catch {
      // URLs malformadas recebem a mesma orientação que protocolos inválidos.
    }
    errors.push(issue(field, 'Informe uma URL HTTP ou HTTPS.'));
  };
  switch (kind.value) {
    case 'ssh': {
      const key = auth.value === 'key';
      need('host', f.host, 'Informe o servidor.');
      if (/\s/.test(t(f.host))) errors.push(issue('host', 'Remova os espaços do host.'));
      checkPort();
      need('username', f.username, 'Informe o usuário.');
      if (key) need('private_key', secrets.private_key, 'Informe a chave privada.');
      else need('password', secrets.password, 'Informe a senha.');
      Object.assign(settings, { host: t(f.host), port: t(f.port), username: t(f.username), host_key: t(f.host_key) });
      Object.assign(secs, key
        ? { password: '', private_key: secrets.private_key, passphrase: secrets.passphrase }
        : { password: secrets.password, private_key: '', passphrase: '' });
      break;
    }
    case 'ftp': {
      need('host', f.host, 'Informe o servidor.');
      if (/\s/.test(t(f.host))) errors.push(issue('host', 'Remova os espaços do host.'));
      checkPort();
      need('username', f.username, 'Informe o usuário.');
      need('password', secrets.password, 'Informe a senha.');
      const timeout_secs = t(f.timeout_secs);
      if (timeout_secs && (!/^\d+$/.test(timeout_secs) || Number(timeout_secs) < 1 || Number(timeout_secs) > 600)) {
        errors.push(issue('timeout_secs', 'Use de 1 a 600 segundos.'));
      }
      Object.assign(settings, {
        host: t(f.host), port: t(f.port), username: t(f.username), tls: f.tls,
        verify_cert: verifyCert.value ? 'true' : 'false', mode: f.mode, timeout_secs,
      });
      secs.password = secrets.password;
      break;
    }
    case 'smtp': {
      need('host', f.host, 'Informe o servidor SMTP.');
      checkPort();
      const from = t(f.from);
      const address = /^[^<>]*<([^<>]+)>$/.exec(from)?.[1]?.trim() ?? from;
      if (!/^[^\s@<>]+@[^\s@<>]+$/.test(address)) errors.push(issue('from', 'Informe um e-mail válido.'));
      Object.assign(settings, { host: t(f.host), port: t(f.port), tls: f.tls, username: t(f.username), from: t(f.from) });
      secs.password = secrets.password;
      break;
    }
    case 'telegram':
      need('token', secrets.token, 'Informe o token do bot.');
      need('chat_id', f.chat_id, 'Informe o chat_id.');
      if (t(f.api_url)) checkUrl('api_url', f.api_url);
      Object.assign(settings, { chat_id: t(f.chat_id), api_url: t(f.api_url) });
      secs.token = secrets.token;
      break;
    case 'webhook':
      checkUrl('base_url', f.base_url);
      Object.assign(settings, { base_url: t(f.base_url), headers: f.headers });
      secs.auth_header = secrets.auth_header;
      break;
    default:
      if (secrets.url !== SECRET_MASK || !stored('url')) checkUrl('url', secrets.url);
      secs.url = secrets.url;
  }
  // Segredo guardado só vai para o mesmo destino: mudou o servidor, digite de novo.
  const moved = endpointChange();
  if (moved) {
    for (const [key, value] of Object.entries(secs)) {
      if (value === SECRET_MASK && stored(key)) {
        errors.push(issue(key, `${moved}: por segurança, digite ${SECRET_LABELS[key] ?? 'o segredo'} de novo.`));
      }
    }
  }
  if (errors.length) return errors;
  const body: IntegrationInput = { project_id: scope.value ? Number(scope.value) : null, kind: kind.value, name: n, settings, secrets: secs };
  if (kind.value === 'ssh' && forgetKey.value) body.forget_host_key = true;
  return body;
}

function apiIssue(e: unknown): FieldIssue | undefined {
  if (!(e instanceof ApiError) || !e.field) return;
  const field = kind.value === 'ssh' && auth.value === 'key' && e.field === 'password'
    ? 'private_key'
    : e.field;
  return issue(field, e.message);
}

async function revealFields(errors: FieldIssue[]) {
  if (errors.some(error => ['api_url', 'timeout_secs', 'mode'].includes(error.field)) && !advanced.value) {
    advanced.value = true;
    await nextTick();
  }
}

async function save() {
  const b = build();
  if (Array.isArray(b)) {
    await revealFields(b);
    return b;
  }
  try {
    if (props.item) await api('PUT', `/api/integrations/${props.item.id}`, b);
    else await api('POST', '/api/integrations', b);
  } catch (e) {
    const error = apiIssue(e);
    if (!error) throw e;
    await revealFields([error]);
    return error;
  }
  toast(editing ? 'Integração salva.' : 'Integração criada.');
  emit('saved');
}

const result = ref<TestResult | null>(null);
const testing = ref(false);
async function test() {
  result.value = null;
  const b = build();
  if (Array.isArray(b)) {
    await revealFields(b);
    dialog.value?.showIssues(b);
    result.value = { ok: false, message: 'Corrija os campos destacados.', host_key: null };
    return;
  }
  testing.value = true;
  try {
    result.value = await api<TestResult>('POST', '/api/integrations/test', props.item ? { ...b, id: props.item.id } : b);
  } catch (e) {
    const error = apiIssue(e);
    if (error) {
      await revealFields([error]);
      dialog.value?.showIssues([error]);
    }
    result.value = { ok: false, message: errMsg(e), host_key: null };
  } finally { testing.value = false; }
}
// Chave apresentada pelo servidor que ainda não é a da integração (o teste sem host key só faz o
// handshake: nenhuma credencial é enviada antes de o usuário confiar na chave).
const fingerprintOffer = computed(() => {
  const hk = result.value?.host_key;
  if (kind.value !== 'ssh' || !hk || hk === f.host_key.trim()) return '';
  if (!f.host_key.trim() && !forgetKey.value && hk === storedHostKey) return '';
  return hk;
});
function trustKey() {
  if (!fingerprintOffer.value) return;
  f.host_key = fingerprintOffer.value;
  forgetKey.value = false;
  void test();
}
</script>

<template>
  <ModalDialog ref="dialog" :title="editing ? 'Editar integração' : 'Nova integração'" :save="save" wide @close="emit('close')">
    <div v-if="!editing" class="fld" data-field="kind">
      <span class="lbl">Tipo</span>
      <div class="kinds">
        <button v-for="k in KIND_ORDER" :key="k" type="button" class="kcard" :class="{ sel: k === kind }" @click="pick(k)">
          <KindBadge :kind="k" :size="30" /><b>{{ KINDS[k].label }}</b><span>{{ KINDS[k].desc }}</span>
        </button>
      </div>
    </div>
    <div v-else class="fld"><span class="lbl">Tipo</span><div class="curkind"><KindBadge :kind="kind" :size="28" /><b>{{ KINDS[kind].label }}</b></div></div>

    <div class="two">
      <div class="fld" data-field="name"><label class="req">Nome <span class="req-mark" aria-hidden="true" style="color: var(--err)">*</span></label><input v-model="name" type="text" name="name" autocomplete="off" placeholder="Servidor de produção" /></div>
      <div class="fld" data-field="project_id"><label>Escopo</label>
        <select v-model="scope" name="scope">
          <option value="">Global (todos os projetos)</option>
          <option v-for="p in catalog.projects" :key="p.id" :value="String(p.id)">Projeto: {{ p.name }}</option>
        </select>
      </div>
    </div>

    <template v-if="kind === 'ssh'">
      <div class="two3">
        <div class="fld" data-field="host"><label class="req">Servidor (host) <span class="req-mark" aria-hidden="true" style="color: var(--err)">*</span></label><input v-model="f.host" type="text" autocomplete="off" placeholder="srv.exemplo.com" /></div>
        <div class="fld" data-field="port"><label class="req">Porta <span class="req-mark" aria-hidden="true" style="color: var(--err)">*</span></label><input v-model="f.port" type="text" inputmode="numeric" autocomplete="off" /></div>
      </div>
      <div class="fld" data-field="username"><label class="req">Usuário <span class="req-mark" aria-hidden="true" style="color: var(--err)">*</span></label><input v-model="f.username" type="text" autocomplete="off" autocapitalize="none" placeholder="deploy" /></div>
      <div class="fld"><span class="lbl">Autenticação</span>
        <SegControl v-model="auth" :options="[['password', 'Senha'], ['key', 'Chave privada']]" />
      </div>
      <div v-if="auth === 'password'" class="fld" data-field="password"><label class="req">Senha <span class="req-mark" aria-hidden="true" style="color: var(--err)">*</span></label><SecretInput v-model="secrets.password" :stored="stored('password')" /></div>
      <template v-else>
        <div class="fld" data-field="private_key"><label class="req">Chave privada <span class="req-mark" aria-hidden="true" style="color: var(--err)">*</span></label><SecretInput v-model="secrets.private_key" multiline :stored="stored('private_key')" placeholder="-----BEGIN OPENSSH PRIVATE KEY-----" /></div>
        <div class="fld" data-field="passphrase"><label>Senha da chave (passphrase)</label><SecretInput v-model="secrets.passphrase" :stored="stored('passphrase')" placeholder="Opcional" /></div>
      </template>
      <div class="fld" data-field="host_key"><label>Impressão digital do servidor (host key)</label>
        <div class="hk">
          <input v-model="f.host_key" type="text" class="monoin" autocomplete="off" :placeholder="forgetKey ? 'Será esquecida ao salvar' : storedHostKey ? 'Vazio mantém a chave guardada' : 'SHA256:...'" />
          <template v-if="storedHostKey">
            <button v-if="!forgetKey" type="button" class="btn sm danger" @click="forgetHostKey">Esquecer chave</button>
            <button v-else type="button" class="btn sm" @click="undoForget">Desfazer</button>
          </template>
        </div>
        <div v-if="forgetKey" class="hint">Ao salvar, a chave guardada é apagada; o próximo acesso grava a chave do servidor depois de autenticar. Antes disso, use “Testar conexão” para conferir e confiar na chave nova.</div>
        <div v-else-if="hostMoved" class="hint warn">A chave guardada é do servidor anterior. Se trocou de servidor, clique em “Esquecer chave” ou teste a conexão e confie na chave nova.</div>
        <div v-else-if="storedHostKey" class="hint">Só esta chave é aceita. Deixar o campo vazio mantém a chave guardada.</div>
        <div v-else class="hint">Opcional. Vazio: “Testar conexão” mostra a chave do servidor sem enviar a senha, para você confiar nela; a primeira execução grava a chave depois de autenticar.</div></div>
    </template>

    <template v-else-if="kind === 'ftp'">
      <div class="two3">
        <div class="fld" data-field="host"><label class="req">Servidor (host) <span class="req-mark" aria-hidden="true" style="color: var(--err)">*</span></label><input v-model="f.host" type="text" autocomplete="off" placeholder="ftp.exemplo.com" /></div>
        <div class="fld" data-field="port"><label class="req">Porta <span class="req-mark" aria-hidden="true" style="color: var(--err)">*</span></label><input v-model="f.port" type="text" inputmode="numeric" autocomplete="off" /></div>
      </div>
      <div class="fld" data-field="username"><label class="req">Usuário <span class="req-mark" aria-hidden="true" style="color: var(--err)">*</span></label><input v-model="f.username" type="text" autocomplete="off" autocapitalize="none" placeholder="deploy" /></div>
      <div class="fld" data-field="password"><label class="req">Senha <span class="req-mark" aria-hidden="true" style="color: var(--err)">*</span></label><SecretInput v-model="secrets.password" :stored="stored('password')" /></div>
      <div class="fld" data-field="tls">
        <label>Segurança</label>
        <select v-model="f.tls">
          <option value="explicit">TLS explícito (AUTH TLS) — recomendado</option>
          <option value="implicit">TLS implícito (FTPS, porta 990)</option>
          <option value="none">Sem TLS</option>
        </select>
        <div v-if="f.tls === 'none'" class="hint">Sem TLS, a senha e os arquivos trafegam sem criptografia. Use só em rede confiável.</div>
      </div>
      <div class="fld" data-field="verify_cert">
        <label class="switch-row" :style="{ padding: '0 12px', height: '36px', opacity: f.tls === 'none' ? 0.5 : 1 }">
          <input v-model="verifyCert" type="checkbox" :disabled="f.tls === 'none'" style="width: 16px; height: 16px; accent-color: var(--accent)" />
          <span class="txt"><b style="font-size: 13px">Verificar o certificado do servidor</b></span>
        </label>
        <div class="hint">Desligue só se o servidor usa certificado autoassinado.</div>
      </div>
      <button type="button" class="btn sm ghost adv" @click="advanced = !advanced">{{ advanced ? 'Ocultar avançado' : 'Avançado' }}</button>
      <template v-if="advanced">
        <div class="fld" data-field="mode">
          <label>Modo de conexão</label>
          <select v-model="f.mode">
            <option value="passive">Passivo (recomendado)</option>
            <option value="active">Ativo</option>
          </select>
          <div class="hint">No modo ativo, o servidor abre a conexão de dados de volta para a máquina do Deployer.</div>
        </div>
        <div class="fld" data-field="timeout_secs">
          <label>Tempo limite</label>
          <div class="timeout-input"><input v-model="f.timeout_secs" type="text" inputmode="numeric" placeholder="30" /><span>segundos</span></div>
          <div class="hint">Tempo máximo de cada etapa (conexão, login, cada comando, cada bloco enviado). Padrão: 30.</div>
        </div>
      </template>
    </template>

    <template v-else-if="kind === 'smtp'">
      <div class="two3">
        <div class="fld" data-field="host"><label class="req">Servidor SMTP <span class="req-mark" aria-hidden="true" style="color: var(--err)">*</span></label><input v-model="f.host" type="text" autocomplete="off" placeholder="smtp.exemplo.com" /></div>
        <div class="fld" data-field="port"><label class="req">Porta <span class="req-mark" aria-hidden="true" style="color: var(--err)">*</span></label><input v-model="f.port" type="text" inputmode="numeric" autocomplete="off" /></div>
      </div>
      <div class="fld" data-field="tls"><label>Criptografia</label>
        <select v-model="f.tls"><option value="starttls">STARTTLS</option><option value="tls">TLS</option><option value="none">Sem criptografia</option></select></div>
      <div class="two">
        <div class="fld" data-field="username"><label>Usuário</label><input v-model="f.username" type="text" autocomplete="off" autocapitalize="none" /></div>
        <div class="fld" data-field="password"><label>Senha</label><SecretInput v-model="secrets.password" :stored="stored('password')" /></div>
      </div>
      <div class="fld" data-field="from"><label class="req">Remetente <span class="req-mark" aria-hidden="true" style="color: var(--err)">*</span></label><input v-model="f.from" type="text" autocomplete="off" placeholder="deploy@exemplo.com" /></div>
    </template>

    <template v-else-if="kind === 'telegram'">
      <div class="fld" data-field="token"><label class="req">Token do bot <span class="req-mark" aria-hidden="true" style="color: var(--err)">*</span></label><SecretInput v-model="secrets.token" :stored="stored('token')" placeholder="Token fornecido pelo BotFather" /></div>
      <div class="fld" data-field="chat_id"><label class="req">Chat (chat_id) <span class="req-mark" aria-hidden="true" style="color: var(--err)">*</span></label><input v-model="f.chat_id" type="text" autocomplete="off" placeholder="-1001234567890" /></div>
      <button type="button" class="btn sm ghost adv" @click="advanced = !advanced">{{ advanced ? 'Ocultar avançado' : 'Avançado' }}</button>
      <div v-if="advanced" class="fld" data-field="api_url"><label>URL da API</label><input v-model="f.api_url" type="text" autocomplete="off" placeholder="https://api.telegram.org" />
        <div class="hint">Opcional. Só para servidores da API próprios.</div></div>
    </template>

    <template v-else-if="kind === 'webhook'">
      <div class="fld" data-field="base_url"><label class="req">URL base <span class="req-mark" aria-hidden="true" style="color: var(--err)">*</span></label><input v-model="f.base_url" type="text" autocomplete="off" placeholder="https://api.exemplo.com" /></div>
      <div class="fld" data-field="headers"><label>Cabeçalhos</label><textarea v-model="f.headers" class="mono" rows="3" spellcheck="false" placeholder="X-Origem: deployer" />
        <div class="hint">Um por linha, no formato <code>Nome: valor</code>.</div></div>
      <div class="fld" data-field="auth_header"><label>Cabeçalho de autorização</label><SecretInput v-model="secrets.auth_header" :stored="stored('auth_header')" placeholder="Bearer ..." />
        <div class="hint">Enviado como <code>Authorization</code>. Opcional.</div></div>
    </template>

    <template v-else>
      <div class="fld" data-field="url"><label class="req">URL do webhook <span class="req-mark" aria-hidden="true" style="color: var(--err)">*</span></label><SecretInput v-model="secrets.url" :stored="stored('url')" placeholder="https://..." />
        <div class="hint">Gerada no canal de destino. Guardada como segredo.</div></div>
    </template>

    <div v-if="result" class="res" :class="result.ok ? 'ok' : fingerprintOffer && !f.host_key.trim() ? 'ask' : 'bad'">
      <AppIcon :name="result.ok ? 'check' : 'alert'" />
      <span>{{ result.message }}
        <template v-if="fingerprintOffer"><br />Impressão do servidor: <code>{{ fingerprintOffer }}</code>
          <button type="button" class="btn sm" style="margin-left: 8px" :disabled="testing" @click="trustKey">Confiar nesta chave</button></template>
      </span>
    </div>

    <template #left>
      <button type="button" class="btn" :disabled="testing" @click="test"><AppIcon name="pulse" />{{ testing ? 'Testando…' : 'Testar conexão' }}</button>
    </template>
  </ModalDialog>
</template>

<style scoped>
.kinds { display: grid; grid-template-columns: repeat(auto-fill, minmax(150px, 1fr)); gap: 8px; }
.kcard { display: flex; flex-direction: column; align-items: flex-start; gap: 3px; padding: 10px; border: 1px solid var(--border); border-radius: 10px; background: var(--panel); color: var(--text); font: inherit; text-align: left; cursor: pointer; }
.kcard:hover { background: var(--hover); }
.kcard.sel { border-color: var(--accent); box-shadow: var(--ring); background: var(--accent-soft); }
.kcard b { font-size: 13px; margin-top: 4px; }
.kcard span { font-size: 11.5px; color: var(--muted); }
.curkind { display: flex; align-items: center; gap: 10px; }
.two3 { display: grid; grid-template-columns: 1fr 110px; gap: 14px; }
.monoin, textarea.mono { font-family: var(--mono); font-size: 12.5px; }
.adv { margin-bottom: 10px; }
.timeout-input { display: flex; align-items: center; gap: 8px; }
.timeout-input input { width: 110px; }
.res { padding: 8px 10px; border-radius: 8px; font-size: 12.5px; display: flex; gap: 8px; align-items: flex-start; word-break: break-word; }
.res .i { width: 15px; height: 15px; flex-shrink: 0; margin-top: 1px; }
.res.ok { background: var(--ok-soft); color: var(--ok); }
.res.bad { background: var(--err-soft); color: var(--err); }
.res.ask { background: var(--warn-soft); color: var(--warn); }
.hk { display: flex; gap: 6px; align-items: flex-start; }
.hk input { flex: 1; min-width: 0; }
.hk .btn { flex-shrink: 0; margin-top: 2px; }
.hint.warn { color: var(--warn); }
</style>
