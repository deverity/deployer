<script setup lang="ts">
// Criar/editar projeto (so admin). Criar abre o projeto novo; editar recarrega a tela; remover volta ao inicio.
import { computed, onMounted, ref } from 'vue';
import { useRouter } from 'vue-router';
import { api, errMsg } from '@/api/client';
import { issue } from '@/lib/fieldIssues';
import type { EnvVar, Project, ProjectInput, SetupConfig, User } from '@/api/types';
import { confirmDialog } from '@/lib/confirm';
import { copyText } from '@/lib/prefs';
import { randomSecret } from '@/lib/secret';
import { toast } from '@/lib/toast';
import { useCatalogStore } from '@/stores/catalog';
import ModalDialog from '@/components/ui/ModalDialog.vue';
import AppIcon from '@/components/ui/AppIcon.vue';
import EnvTable from '@/components/ui/EnvTable.vue';
import AvatarBadge from '@/components/ui/AvatarBadge.vue';

const props = defineProps<{ project: Project | null }>();
const emit = defineEmits<{ close: [] }>();
const router = useRouter();
const catalog = useCatalogStore();

const name = ref(props.project?.name ?? '');
const description = ref(props.project?.description ?? '');
const repo = ref(props.project?.repo ?? '');
const env = ref<EnvVar[]>((props.project?.env ?? []).map(v => ({ ...v, value: v.secret ? '' : v.value })));
const users = ref<User[]>([]);
const members = ref<Set<number>>(new Set(props.project?.members ?? []));
const dlg = ref<InstanceType<typeof ModalDialog>>();
const tab = ref('general');
const tabs = computed(() => [
  { key: 'general', label: 'Geral' },
  { key: 'webhook', label: 'Webhook' },
  { key: 'vars', label: 'Variáveis', count: env.value.length },
  { key: 'members', label: 'Membros', count: users.value.filter(u => u.role === 'admin' || members.value.has(u.id)).length },
]);

// Webhook do projeto: URL com chave aleatoria (/hooks/{chave}) e segredo proprio. O segredo salvo
// volta mascarado. O servidor reconhece GitHub, GitLab e Gitea sozinho; a escolha aqui so muda o
// passo a passo mostrado.
const masked = '********';
const webhookSecret = ref(props.project?.webhook_secret ?? '');
const server = ref<SetupConfig>();
const hookUrl = computed(() => {
  const base = server.value?.effective.public_url.value || window.location.origin;
  const key = props.project?.webhook_key;
  return key ? `${base.replace(/\/+$/, '')}/hooks/${key}` : '';
});
const providers = [
  { key: 'github', label: 'GitHub' },
  { key: 'gitlab', label: 'GitLab' },
  { key: 'gitea', label: 'Gitea / Forgejo' },
] as const;
const provider = ref<(typeof providers)[number]['key']>('github');
const repoLabel = computed(() => repo.value.trim() || 'do projeto');
const pushPipelines = computed(() => props.project
  ? catalog.pipesOf(props.project.id).filter(p => p.trigger === 'on_push' && !p.disabled)
  : []);

async function copy(text: string, done: string) {
  if (await copyText(text)) toast(done);
  else toast('Não foi possível copiar o valor.', 'error');
}

onMounted(async () => {
  // URL publica configurada no servidor; sem ela, o endereco desta aba.
  api<SetupConfig>('GET', '/api/setup/config').then(config => (server.value = config)).catch(() => {});
  try {
    users.value = (await api<User[]>('GET', '/api/users')) || [];
  } catch (e) {
    toast(errMsg(e), 'error');
    emit('close');
  }
});

function toggle(id: number, on: boolean) {
  const s = new Set(members.value);
  if (on) s.add(id); else s.delete(id);
  members.value = s;
}

async function save() {
  const n = name.value.trim();
  if (!n) return issue('name', 'Informe o nome do projeto.');
  const input: ProjectInput = {
    name: n,
    description: description.value.trim(),
    repo: repo.value.trim() || null,
    env: env.value.map(variable => ({ ...variable })),
    members: users.value.filter(u => u.role !== 'admin' && members.value.has(u.id)).map(u => u.id),
    webhook_secret: webhookSecret.value.trim(),
  };
  const saved = props.project
    ? await api<Project>('PUT', `/api/projects/${props.project.id}`, input)
    : await api<Project>('POST', '/api/projects', input);
  if (props.project) {
    for (const variable of input.env) {
      if (!variable.persistent) continue;
      const current = saved.env.find(v => v.key.toUpperCase() === variable.key.toUpperCase());
      if (current && (current.persist_rev ?? 0) !== (variable.persist_rev ?? 0)) {
        toast(`${variable.key} foi gravada por uma execução enquanto esta tela estava aberta; o valor da execução foi mantido.`, 'error');
      }
    }
  }
  await catalog.refreshBase();
  toast(props.project ? 'Projeto salvo.' : 'Projeto criado.');
  if (!props.project) router.push('/projects/' + saved.id);
}

async function remove() {
  const p = props.project;
  if (!p) return;
  if (!await confirmDialog({ title: 'Remover projeto?', message: `O projeto "${p.name}" será removido. Só é possível remover projetos sem pipelines.`, confirm: 'Remover' })) return;
  try { await api('DELETE', `/api/projects/${p.id}`); }
  catch (e) { dlg.value?.setError(errMsg(e)); return; }
  await catalog.refreshBase();
  toast('Projeto removido.');
  emit('close');
  router.push('/');
}
</script>

<template>
  <ModalDialog
    ref="dlg" v-model:tab="tab" :title="project ? 'Configurações do projeto' : 'Novo projeto'" :subtitle="project?.name"
    :tabs="tabs" :save="save" @close="emit('close')"
  >
    <template v-if="project" #left>
      <button type="button" class="btn danger" @click="remove"><AppIcon name="trash" />Remover projeto</button>
    </template>
    <div v-show="tab === 'general'" data-tab-pane="general" class="pane">
    <div class="fld" data-field="name"><label class="req">Nome <span class="req-mark" aria-hidden="true" style="color: var(--err)">*</span></label><input v-model="name" type="text" name="name" placeholder="Ex.: Loja"></div>
    <div class="fld" data-field="description"><label>Descrição</label><input v-model="description" type="text" name="description" placeholder="Opcional"></div>
    <div class="fld" data-field="repo">
      <label>Repositório</label>
      <input v-model="repo" type="text" name="repo" placeholder="dono/nome" autocomplete="off" style="font-family: var(--mono)">
      <div class="hint">Ex.: <code>minha-org/loja</code> (no GitLab, <code>grupo/projeto</code>). Se preenchido, o webhook do projeto só aceita pushes desse repositório.</div>
    </div>
    </div>
    <div v-show="tab === 'webhook'" data-tab-pane="webhook" class="pane">
      <div class="fld">
        <label for="project-hook-url">URL do webhook</label>
        <div v-if="hookUrl" class="setup-input-actions">
          <input id="project-hook-url" :value="hookUrl" type="text" readonly style="font-family: var(--mono)">
          <button type="button" class="btn" @click="copy(hookUrl, 'URL copiada.')">Copiar</button>
        </div>
        <div v-else class="hint">A URL aparece aqui depois de criar o projeto.</div>
      </div>
      <div class="fld" data-field="webhook_secret">
        <label for="project-hook-secret">Segredo</label>
        <div class="setup-input-actions">
          <input id="project-hook-secret" v-model="webhookSecret" type="password" name="webhook_secret"
            autocomplete="new-password" spellcheck="false" style="font-family: var(--mono)">
          <button type="button" class="btn" @click="webhookSecret = randomSecret()">Gerar</button>
          <button type="button" class="btn" :disabled="!webhookSecret || webhookSecret === masked"
            @click="copy(webhookSecret, 'Segredo copiado.')">Copiar</button>
        </div>
        <div v-if="!webhookSecret" class="hint">Sem segredo, o webhook deste projeto fica desligado.</div>
        <div v-else-if="webhookSecret === masked" class="hint">Segredo salvo. Ele não é mostrado de novo: para trocar, gere outro e atualize no repositório.</div>
        <div v-else class="hint">Copie antes de salvar: depois de salvo, o segredo não é mostrado de novo.</div>
      </div>
      <div class="fld">
        <span id="project-hook-provider" class="lbl">Configurar no repositório</span>
        <div class="seg" role="group" aria-labelledby="project-hook-provider">
          <button v-for="p in providers" :key="p.key" type="button" :class="{ sel: provider === p.key }"
            :aria-pressed="provider === p.key" @click="provider = p.key">{{ p.label }}</button>
        </div>
        <div v-if="provider === 'github'" class="hint">
          No repositório <code>{{ repoLabel }}</code>: Settings → Webhooks → Add webhook. Cole a URL em <b>Payload URL</b>,
          escolha <b>application/json</b> em <b>Content type</b>, cole o segredo em <b>Secret</b> e deixe <b>Just the push event</b>.
        </div>
        <div v-else-if="provider === 'gitlab'" class="hint">
          No projeto <code>{{ repoLabel }}</code>: Settings → Webhooks → Add new webhook. Cole a URL em <b>URL</b>, o segredo em
          <b>Secret token</b> e marque <b>Push events</b>. O GitLab envia o segredo como está no cabeçalho: use uma URL pública com HTTPS.
        </div>
        <div v-else class="hint">
          No repositório <code>{{ repoLabel }}</code>: Configurações → Webhooks → Adicionar webhook → Gitea (ou Forgejo).
          Cole a URL em <b>URL de destino</b> e o segredo em <b>Segredo</b>, mantenha <b>POST</b> e <b>application/json</b> e escolha o evento <b>Push</b>.
        </div>
        <div v-if="!repo.trim()" class="hint">Sem repositório na aba Geral, qualquer repositório com esta URL e este segredo dispara os pipelines.</div>
      </div>
      <div v-if="project" class="fld">
        <span class="lbl">Pipelines disparados</span>
        <ul v-if="pushPipelines.length" class="hook-pipes">
          <li v-for="p in pushPipelines" :key="p.id">{{ p.name }} <span class="chip mono">{{ p.branch }}</span></li>
        </ul>
        <div v-else class="hint">Nenhum pipeline ligado com gatilho "Ao fazer push" neste projeto.</div>
      </div>
    </div>
    <div v-show="tab === 'vars'" data-tab-pane="vars" class="pane">
      <EnvTable v-model="env" persistent />
    </div>
    <div v-show="tab === 'members'" data-tab-pane="members" class="pane">
    <div class="fld" data-field="members">
      <div class="members">
        <label v-for="u in users" :key="u.id" class="member">
          <input type="checkbox" :checked="members.has(u.id) || u.role === 'admin'" :disabled="u.role === 'admin'" @change="toggle(u.id, ($event.target as HTMLInputElement).checked)">
          <AvatarBadge :name="u.name" cls="round" />
          <span class="who"><b>{{ u.name }}</b><span>{{ u.username }}{{ u.role === 'admin' ? ' · administrador, acesso total' : '' }}{{ u.active ? '' : ' · inativo' }}</span></span>
        </label>
        <div v-if="!users.length" class="empty inline">Nenhum usuário.</div>
      </div>
      <div class="hint">Membros veem e executam os pipelines do projeto (dá para restringir por pipeline nas Permissões dele). Só administradores editam.</div>
    </div>
    </div>
  </ModalDialog>
</template>

<style scoped>
.hook-pipes { margin: 6px 0 0; padding-left: 18px; display: grid; gap: 4px; }
.fld .seg { margin-bottom: 6px; }
</style>
