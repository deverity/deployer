<script setup lang="ts">
import { computed, nextTick, onMounted, reactive, ref } from 'vue';
import { useRouter } from 'vue-router';
import { api, ApiError, tryApi } from '@/api/client';
import { hasBranchPattern } from '@/lib/branch';
import type { EnvKind, EnvVar, Pipeline, PipelineInput, TriggerMode } from '@/api/types';
import AppIcon from '@/components/ui/AppIcon.vue';
import EnvValueInput from '@/components/ui/EnvValueInput.vue';
import RelTime from '@/components/ui/RelTime.vue';
import ModalDialog from '@/components/ui/ModalDialog.vue';
import PipelinePermissions from '@/components/pipelines/PipelinePermissions.vue';
import ScheduleField from '@/components/pipelines/ScheduleField.vue';
import SegControl from '@/components/ui/SegControl.vue';
import { confirmDialog } from '@/lib/confirm';
import { copyText } from '@/lib/prefs';
import { publicBase } from '@/lib/publicBase';
import { toast } from '@/lib/toast';
import { useCatalogStore } from '@/stores/catalog';
import { toPipelineInput } from '@/lib/pipelineInput';
import { ENV_KEY, issue, type FieldIssue } from '@/lib/fieldIssues';
import { PIPELINE_TEMPLATES } from '@/lib/templates';
import { useSessionStore } from '@/stores/session';

// pipeline null = criar (no projeto projectId); senao edita as configuracoes.
const props = defineProps<{ pipeline: Pipeline | null; projectId?: number }>();
const emit = defineEmits<{ close: [] }>();

const catalog = useCatalogStore();
const session = useSessionStore();
const router = useRouter();
const isNew = !props.pipeline;
const p = props.pipeline;

interface EnvRow extends EnvVar {
  id: number;
  existing: boolean;
  kind: EnvKind;
  file_mode: string | null;
  persistent: boolean;
  editable: boolean;
  persist_rev: number;
  persisted_at: string | null;
}
const name = ref(p ? p.name : '');
const projectId = ref(p ? p.project_id : props.projectId ?? catalog.projects[0]?.id ?? 0);
const trigger = ref<string>(p ? p.trigger : 'manual');
const branch = ref(p?.branch ?? 'main');
const workdir = ref(p ? p.workdir : '');
const siteUrl = ref(p?.site_url ?? '');
const schedule = ref(p?.schedule ?? '');
const pauseAfter = ref(p?.pause_after_failures ?? 0);
const requireComment = ref(p?.require_comment ?? false);
const skipQueued = ref(p?.skip_queued ?? true);
const timeout = ref(p?.timeout_secs != null ? String(p.timeout_secs) : '');
const disabled = ref(p?.disabled ?? false);
const templateId = ref('');
const selectedTemplate = computed(() => PIPELINE_TEMPLATES.find(t => t.id === templateId.value));
let nextEnvId = 0;
const env = reactive<EnvRow[]>((p?.env ?? []).map(v => ({
  ...v, id: nextEnvId++, existing: true, kind: v.kind ?? 'text', file_mode: v.file_mode ?? null,
  persistent: v.persistent ?? false, editable: v.editable ?? false, persist_rev: v.persist_rev ?? 0,
  persisted_at: v.persisted_at ?? null,
})));
const tbody = ref<HTMLElement>();
const permissionsRef = ref<InstanceType<typeof PipelinePermissions> | null>(null);
const tab = ref('general');
const showPerms = !!p && session.isAdmin;
const showBadge = !!p && session.isAdmin && !!p.badge_key;
const badgeKey = ref(p?.badge_key ?? '');
const badgeBranch = ref('');
const base = ref(window.location.origin);
const bust = ref(0);
const badgeUrl = computed(() => {
  const only = badgeBranch.value.trim();
  return `${base.value}/badges/${badgeKey.value}.svg` + (only ? `?branch=${encodeURIComponent(only)}` : '');
});
// Texto alternativo do Markdown: sem quebra de linha e com \, [ e ] escapados para o trecho não quebrar.
const badgeMarkdown = computed(() => {
  const alt = (p?.name ?? '').replace(/\r\n|\r|\n/g, ' ').replace(/[\\[\]]/g, m => `\\${m}`);
  return `[![${alt}](${badgeUrl.value})](${base.value}/#/pipelines/${p?.id})`;
});
onMounted(async () => {
  if (showBadge) base.value = await publicBase();
});
async function copy(text: string, done: string) {
  if (await copyText(text)) toast(done);
  else toast('Não foi possível copiar o valor.', 'error');
}
async function newBadgeKey() {
  if (!p) return;
  if (!await confirmDialog({ title: 'Gerar nova chave do badge?', message: 'O endereço atual deixa de funcionar. Atualize os lugares onde o badge aparece.', confirm: 'Gerar nova chave' })) return;
  const r = await tryApi<{ badge_key: string }>('POST', `/api/pipelines/${p.id}/badge-key`);
  if (!r) return;
  badgeKey.value = r.badge_key;
  bust.value++;
  toast('Nova chave gerada.');
}
const tabs = computed(() => [
  { key: 'general', label: 'Geral' },
  { key: 'run', label: 'Execução' },
  { key: 'vars', label: 'Variáveis', count: env.length },
  ...(showBadge ? [{ key: 'badge', label: 'Badge' }] : []),
  ...(showPerms ? [{ key: 'perms', label: 'Permissões' }] : []),
]);
const enabled = computed({ get: () => !disabled.value, set: (v: boolean) => { disabled.value = !v; } });

const placeholder = (v: EnvRow) => v.secret && !isNew && v.value === '' && v.existing
  ? '•••••• (mantido)' : v.kind === 'text' ? 'valor' : undefined;

function addVar() {
  env.push({
    id: nextEnvId++, key: '', value: '', secret: false, existing: false, kind: 'text', file_mode: null,
    persistent: false, editable: false, persist_rev: 0, persisted_at: null,
  });
  nextTick(() => {
    const ks = tbody.value?.querySelectorAll<HTMLInputElement>('[data-k]');
    ks?.[ks.length - 1]?.focus();
  });
}

// Preenchido pelo ScheduleField (erro do editor ou do servidor); impede salvar.
const scheduleError = ref('');

function validSiteUrl(value: string) {
  try {
    return ['http:', 'https:'].includes(new URL(value).protocol);
  } catch {
    return false;
  }
}

async function save() {
  const n = name.value.trim();
  const errors: FieldIssue[] = [];
  const url = siteUrl.value.trim();
  if (!n) errors.push(issue('name', 'Informe o nome do pipeline.'));
  if (!Number(projectId.value)) errors.push(issue('project_id', 'Selecione o projeto.'));
  if (url && !validSiteUrl(url)) errors.push(issue('site_url', 'Informe uma URL HTTP ou HTTPS.'));
  if (!Number.isInteger(pauseAfter.value) || pauseAfter.value < 0 || pauseAfter.value > 100) {
    errors.push(issue('pause_after_failures', 'Use um número inteiro de 0 a 100.'));
  }
  if (scheduleError.value) errors.push(issue('schedule', scheduleError.value));
  // v-model de input number pode entregar numero; vazio = sem limite
  const timeoutText = String(timeout.value ?? '').trim();
  const timeoutSecs = timeoutText === '' ? 0 : Number(timeoutText);
  if (timeoutText !== '' && !(Number.isInteger(timeoutSecs) && timeoutSecs >= 1 && timeoutSecs <= 604800)) {
    errors.push(issue('timeout_secs', 'Use de 1 a 604800 segundos.'));
  }
  if (hasBranchPattern(branch.value) && schedule.value.trim()) {
    errors.push(issue('schedule', 'O agendamento precisa de um branch fixo (sem *, ? ou vírgula).'));
  }

  const seen = new Set<string>();
  // nomes que ja estavam salvos continuam aceitos (o servidor faz o mesmo), para nao travar a edicao
  const legacy = new Set((p?.env ?? []).map(v => v.key));
  const sentRows = env.flatMap((row, index) => {
    const key = row.key.trim();
    const normalized = key.toUpperCase();
    const field = `env.${index}.key`;
    if (!key) {
      if (row.value) errors.push(issue(field, 'Informe o nome'));
      return [];
    }
    if (!legacy.has(key) && !ENV_KEY.test(key)) errors.push(issue(field, 'Use letras, números e _'));
    else if (!legacy.has(key) && normalized.startsWith('DEPLOYER_')) errors.push(issue(field, 'Reservado'));
    else if (seen.has(normalized)) errors.push(issue(field, 'Repetida'));
    seen.add(normalized);
    const variable: EnvVar = {
      key, value: row.value, secret: row.secret, kind: row.kind,
      persistent: row.persistent, persist_rev: row.persist_rev,
    };
    // So texto nao secreto pode ser alterado ao executar (o servidor limpa nos demais).
    if (row.editable && row.kind === 'text' && !row.secret) variable.editable = true;
    if (row.kind !== 'text') variable.file_mode = row.file_mode?.trim() || null;
    return [{ row, variable }];
  });
  if (errors.length) return errors;

  async function persist(method: 'POST' | 'PUT', path: string, input: PipelineInput) {
    try {
      return await api<Pipeline>(method, path, input);
    } catch (e) {
      const match = e instanceof ApiError && e.field?.match(/^env\.(\d+)\.(key|value|file_mode|persistent)$/);
      if (e instanceof ApiError && match) {
        const sent = sentRows[Number(match[1])];
        const index = sent ? env.indexOf(sent.row) : -1;
        if (index >= 0) throw new ApiError(e.message, e.status, e.shown, `env.${index}.${match[2]}`);
        throw new ApiError(e.message, e.status, e.shown);
      }
      throw e;
    }
  }
  const base = {
    project_id: Number(projectId.value),
    name: n,
    branch: branch.value.trim(),
    trigger: trigger.value as TriggerMode,
    workdir: workdir.value.trim(),
    site_url: url,
    schedule: schedule.value.trim(),
    pause_after_failures: pauseAfter.value,
    require_comment: requireComment.value,
    skip_queued: skipQueued.value,
    disabled: disabled.value,
    timeout_secs: timeoutSecs,
    env: sentRows.map(({ variable }) => variable),
  };
  if (!p) {
    const fill = selectedTemplate.value?.build();
    const keys = new Set(base.env.map(v => v.key.toUpperCase()));
    const input: PipelineInput = {
      actions: [], on_failure: [], on_success: [], on_recovery: [], on_cancel: [], on_waiting: [], on_suppressed: [],
      ...fill,
      ...base,
      env: [...base.env, ...(fill?.env.filter(v => !keys.has(v.key.toUpperCase())) ?? [])],
    };
    const created = await persist('POST', '/api/pipelines', input);
    await catalog.loadPipelines();
    toast(fill ? 'Pipeline criado com o modelo.' : 'Pipeline criado. Agora adicione as ações.');
    router.push(`/pipelines/${created.id}`);
    return;
  }
  const saved = await persist('PUT', `/api/pipelines/${p.id}`, toPipelineInput(p, base));
  for (const variable of base.env) {
    if (!variable.persistent) continue;
    const current = saved.env.find(v => v.key === variable.key);
    if (current && (current.persist_rev ?? 0) !== variable.persist_rev) {
      toast(`${variable.key} foi gravada por uma execução enquanto esta tela estava aberta; o valor da execução foi mantido.`, 'error');
    }
  }
  await permissionsRef.value?.saveIfChanged();
  await catalog.loadPipelines();
  toast('Configurações salvas.');
}

async function del() {
  if (!p) return;
  if (!await confirmDialog({ title: 'Excluir pipeline?', message: `"${p.name}" e todo o histórico de execuções serão apagados. Não dá para desfazer.`, confirm: 'Excluir' })) return;
  if (await tryApi('DELETE', `/api/pipelines/${p.id}`) === undefined) return;
  delete catalog.lastRun[p.id];
  await catalog.loadPipelines();
  toast('Pipeline excluído.');
  emit('close');
  router.push(`/projects/${p.project_id}`);
}
</script>

<template>
  <ModalDialog
    v-model:tab="tab" :title="isNew ? 'Novo pipeline' : 'Configurações do pipeline'" :subtitle="isNew ? undefined : p?.name"
    :tabs="tabs" wide :save="save" @close="emit('close')"
  >
    <template v-if="!isNew" #left>
      <button type="button" class="btn danger" @click="del"><AppIcon name="trash" />Excluir pipeline</button>
    </template>
    <div v-show="tab === 'general'" data-tab-pane="general" class="pane">
    <div class="two">
      <div class="fld" data-field="name"><label class="req">Nome <span class="req-mark" aria-hidden="true" style="color: var(--err)">*</span></label><input v-model="name" type="text" placeholder="Ex.: Deploy DEV" /></div>
      <div class="fld" data-field="project_id"><label class="req">Projeto <span class="req-mark" aria-hidden="true" style="color: var(--err)">*</span></label><select v-model="projectId"><option v-for="pr in catalog.projects" :key="pr.id" :value="pr.id">{{ pr.name }}</option></select></div>
    </div>
    <div class="two">
      <div class="fld" data-field="trigger"><span class="lbl">Gatilho</span><SegControl v-model="trigger" :options="[['manual', 'Manual'], ['on_push', 'Ao fazer push']]" /></div>
      <div class="fld" data-field="branch"><label>Branch</label><input v-model="branch" type="text" style="font-family: var(--mono)" /><div class="hint">No gatilho por push, roda quando chega push neste branch. Aceita padrões como release/* e feature/** e vários separados por vírgula.</div></div>
    </div>
    <div class="fld" data-field="workdir"><label>Pasta de trabalho</label><input v-model="workdir" type="text" placeholder="/var/www/loja" style="font-family: var(--mono)" /><div class="hint">Onde as ações rodam, a não ser que a ação defina outra.</div></div>
    <div v-if="isNew" class="fld">
      <label for="pipeline-template">Modelo</label>
      <select id="pipeline-template" v-model="templateId">
        <option value="">Em branco</option>
        <option v-for="item in PIPELINE_TEMPLATES" :key="item.id" :value="item.id">{{ item.name }}</option>
      </select>
      <div v-if="selectedTemplate" class="hint">
        {{ selectedTemplate.description }}
        <ul><li v-for="item in selectedTemplate.todo" :key="item">{{ item }}</li></ul>
      </div>
    </div>
    <div class="fld" data-field="site_url">
      <label for="pipeline-site">Link do site</label>
      <input id="pipeline-site" v-model="siteUrl" type="url" placeholder="https://..." />
      <div class="hint">Aparece como atalho no pipeline e na lista do projeto.</div>
    </div>
    </div>

    <div v-show="tab === 'run'" data-tab-pane="run" class="pane">
    <div class="optbox fld" data-field="schedule">
      <span class="k">Agendamento</span>
      <ScheduleField v-model="schedule" v-model:error="scheduleError" />
    </div>
    <div class="optbox">
      <span class="k">Ao executar</span>
      <label class="radio" data-field="require_comment"><input v-model="requireComment" type="checkbox" />Exigir comentário<small>quem executa precisa dizer o motivo</small></label>
      <label class="radio" data-field="skip_queued"><input v-model="skipQueued" type="checkbox" />Fila esperta<small>um push ou agendamento novo pula os do mesmo branch que ainda estão na fila</small></label>
    </div>
    <div class="optbox fld" data-field="pause_after_failures">
      <label for="pipeline-pause" class="k">Pausar após falhas</label>
      <input id="pipeline-pause" v-model.number="pauseAfter" type="number" min="0" max="100" step="1" style="width: 120px" />
      <div class="hint">Depois de tantas execuções seguidas com falha, push e agendamento param de disparar este pipeline até alguém retomar ou uma execução dar certo. Executar pelo botão continua funcionando. 0 desliga.</div>
    </div>
    <div class="optbox fld" data-field="timeout_secs">
      <label for="pipeline-timeout" class="k">Tempo limite da execução</label>
      <div class="unit"><input id="pipeline-timeout" v-model="timeout" type="number" min="1" max="604800" step="1" placeholder="Sem limite" /><span>segundos</span></div>
      <div class="hint">Conta do início da execução até o resultado, sem o tempo esperando aprovação; <b>Em caso de falha</b> e <b>Ao cancelar</b> não contam. Ao estourar, a ação em andamento é interrompida e a execução falha; se for em <b>Ao executar</b>, <b>Em caso de falha</b> roda em seguida.</div>
    </div>
    <div class="optbox" data-field="disabled">
      <span class="k">Situação</span>
      <label class="radio"><input v-model="enabled" type="checkbox" />Pipeline ligado<small>desligado não roda por push, agendamento nem pelo botão</small></label>
    </div>
    </div>

    <div v-if="showBadge && p" v-show="tab === 'badge'" data-tab-pane="badge" class="pane">
      <div class="fld">
        <span class="lbl">Prévia</span>
        <img :src="`${badgeUrl}${badgeUrl.includes('?') ? '&' : '?'}v=${bust}`" :alt="`Badge do pipeline ${p.name}`" style="height: 20px; align-self: flex-start" />
      </div>
      <div v-if="hasBranchPattern(branch)" class="fld">
        <label for="badge-branch">Branch <span class="opt">(opcional)</span></label>
        <input id="badge-branch" v-model="badgeBranch" type="text" placeholder="release/1.2" style="font-family: var(--mono)" />
        <div class="hint">Mostra o resultado da última execução deste branch.</div>
      </div>
      <div class="fld">
        <label for="badge-url">Endereço da imagem</label>
        <div class="setup-input-actions">
          <input id="badge-url" :value="badgeUrl" type="text" readonly style="font-family: var(--mono)" />
          <button type="button" class="btn" @click="copy(badgeUrl, 'Endereço copiado.')">Copiar</button>
        </div>
      </div>
      <div class="fld">
        <label for="badge-md">Markdown</label>
        <div class="setup-input-actions">
          <input id="badge-md" :value="badgeMarkdown" type="text" readonly style="font-family: var(--mono)" />
          <button type="button" class="btn" @click="copy(badgeMarkdown, 'Markdown copiado.')">Copiar</button>
        </div>
        <div class="hint">Cole no README do repositório. Qualquer pessoa com este endereço vê o nome do pipeline e o resultado da última execução, sem login. A imagem não fica em cache.</div>
      </div>
      <div class="fld">
        <button type="button" class="btn" @click="newBadgeKey"><AppIcon name="retry" />Gerar nova chave</button>
        <div class="hint">Use se o endereço vazou ou não deve mais funcionar.</div>
      </div>
    </div>

    <div v-if="showPerms && p" v-show="tab === 'perms'" data-tab-pane="perms" class="pane">
      <PipelinePermissions ref="permissionsRef" :pipeline-id="p.id" />
    </div>

    <div v-show="tab === 'vars'" data-tab-pane="vars" class="pane">
    <div class="fld">
      <table class="envtbl">
        <thead><tr><th>Nome</th><th>Tipo</th><th>Valor</th><th style="text-align: center">Segredo</th><th style="text-align: center">Persistente</th><th style="text-align: center; max-width: 110px; white-space: normal">Pode ser alterada ao executar</th><th></th></tr></thead>
        <tbody ref="tbody">
          <tr v-for="(v, i) in env" :key="v.id">
            <td :data-field="`env.${i}.key`"><input v-model="v.key" type="text" data-k placeholder="NOME" /></td>
            <td>
              <select v-model="v.kind" :aria-label="`Tipo da variável ${i + 1}`" data-clears-errors
                @change="v.secret = v.kind === 'ssh_key' || v.secret; if (v.kind !== 'text') v.persistent = false">
                <option value="text">Texto</option>
                <option value="file">Arquivo</option>
                <option value="ssh_key">Chave SSH</option>
              </select>
            </td>
            <td>
              <EnvValueInput :row="v" :index="i" :placeholder="placeholder(v)" />
              <div v-if="v.persisted_at" class="hint">Gravada por uma execução <RelTime :at="v.persisted_at" /></div>
            </td>
            <td class="c" :data-field="`env.${i}.secret`"><input v-model="v.secret" type="checkbox" :disabled="v.kind === 'ssh_key'"
              :title="v.kind === 'ssh_key' ? 'Chave SSH é sempre secreta' : 'Segredo'" style="width: 16px; height: 16px; accent-color: var(--accent)" /></td>
            <td class="c" :data-field="`env.${i}.persistent`">
              <input v-model="v.persistent" type="checkbox" :aria-label="`Persistente da variável ${i + 1}`"
                :disabled="v.kind !== 'text'" :title="v.kind !== 'text' ? 'Só variáveis do tipo texto podem ser persistentes' : 'Persistente'"
                style="width: 16px; height: 16px; accent-color: var(--accent)" />
            </td>
            <td class="c" :data-field="`env.${i}.editable`">
              <input :checked="v.editable && v.kind === 'text' && !v.secret" type="checkbox" :aria-label="`Pode ser alterada ao executar: variável ${i + 1}`"
                :disabled="v.kind !== 'text' || v.secret"
                :title="v.kind !== 'text' || v.secret ? 'Só variáveis de texto que não são segredo podem ser alteradas ao executar' : 'Pode ser alterada ao executar'"
                style="width: 16px; height: 16px; accent-color: var(--accent)"
                @change="v.editable = ($event.target as HTMLInputElement).checked" />
            </td>
            <td class="x"><button type="button" class="btn icon sm ghost danger" title="Remover" data-clears-errors @click="env.splice(i, 1)"><AppIcon name="x" /></button></td>
          </tr>
        </tbody>
      </table>
      <button type="button" class="btn sm" @click="addVar"><AppIcon name="plus" cls="sm" />Variável</button>
      <div class="hint">Valem só para este pipeline e vencem as do projeto e as globais. Segredos nunca voltam para a tela e aparecem como <code>***</code> nos logs. As <code>DEPLOYER_*</code> (pipeline, número, status, passo que falhou, link...) já existem em todas as ações.</div>
      <div class="hint">Arquivo e Chave SSH: o conteúdo vira um arquivo temporário em cada execução (permissão 600 por padrão) e a variável recebe o caminho dele. O arquivo é apagado no fim da execução.</div>
      <div class="hint">Persistente: se uma ação escrever NOME=valor em $DEPLOYER_ENV_FILE e a execução terminar com sucesso, o novo valor fica salvo para as próximas execuções. Se uma execução gravar enquanto esta tela está aberta, o valor gravado por ela é mantido.</div>
      <div class="hint">Pode ser alterada ao executar: membros com nível Executar podem trocar o valor desta variável em <b>Executar com opções</b>. Sem a marca, só administradores trocam. Vale só para texto que não é segredo. Não marque variáveis que mudam o destino do deploy, entram em comandos ou decidem aprovações.</div>
    </div>
    </div>
  </ModalDialog>
</template>

<style scoped>
.pane { display: flex; flex-direction: column; gap: 16px; }
.optbox > label.k { margin: 0; }
.unit input { max-width: 180px; }
.opt { font-weight: 400; color: var(--faint); margin-left: 4px; }
</style>
