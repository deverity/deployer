<script setup lang="ts">
import { computed } from 'vue';
import type { Action, ActionGroup, ActionKind, DeployTarget } from '@/api/types';
import AppIcon from '@/components/ui/AppIcon.vue';
import RelTime from '@/components/ui/RelTime.vue';
import type { IconName } from '@/lib/icons';
import ActionNode from './ActionNode.vue';

// Fluxo de acoes do grupo selecionado na aba Acoes (linhas compactas, como no Buddy).
const props = defineProps<{ group: ActionGroup; title: string; subtitle: string; icon: IconName; emptyMsg: string; list: Action[]; admin: boolean; targets?: DeployTarget[]; busy?: boolean; actionNames?: string[] }>();

function hasMissingReference(action: Action): boolean {
  const names = props.actionNames;
  if (!names) return false;
  const ownName = action.name.trim();
  return action.conditions?.some(condition => {
    if (condition.kind !== 'action_status') return false;
    const name = condition.key.trim();
    return names.filter(other => other === name).length <= Number(name === ownName);
  }) ?? false;
}
const emit = defineEmits<{ add: [pos: number]; edit: [i: number]; del: [i: number]; move: [i: number, dir: -1 | 1]; toggle: [i: number] }>();

const KIND_LABEL: Record<ActionKind, string> = {
  shell: 'Shell', ssh: 'SSH', sftp: 'SFTP', ftp: 'FTP', teams: 'Microsoft Teams', telegram: 'Telegram', discord: 'Discord',
  slack: 'Slack', email: 'E-mail', webhook: 'Webhook', approval: 'Aprovação', copy: 'Copiar arquivos', early_exit: 'Encerrar execução',
};
const MSG_KINDS: ActionKind[] = ['teams', 'telegram', 'discord', 'slack', 'email'];
const kindOf = (a: Action): ActionKind => (a.kind in KIND_LABEL ? a.kind : 'shell');
const pad = (n: number) => String(n).padStart(2, '0');
const n = computed(() => props.list.length);

/** Resumo do que a acao faz, mostrado no cartao. */
function summary(a: Action, k: ActionKind, lines: string[], empty: boolean): string {
  const p = a.params || {};
  const NL = '\n';
  if (k === 'sftp' || k === 'ftp') {
    const mode = p.changed_only === 'false' ? 'tudo' : 'só o que mudou desde o último envio';
    const del = p.delete_removed === 'true' ? ', apaga removidos' : '';
    return `${p.source || '.'}  →  ${p.target || '(sem pasta remota)'}${NL}Envia ${mode}${del}`;
  }
  if (k === 'copy') {
    const del = p.delete_removed === 'true' ? ', apaga removidos' : '';
    const mode = p.changed_only === 'true' ? 'Copia só o que mudou desde a última cópia' : 'Compara com o destino e copia o que difere';
    return `${p.source || '.'}  →  ${p.target || '(sem destino)'}${NL}${mode}${del}`;
  }
  if (k === 'webhook') return `${(p.method || 'POST').toUpperCase()} ${a.url || '(URL base da integração)'}`;
  if (k === 'early_exit') return empty ? 'Termina a execução com sucesso' : lines.slice(0, 2).join(NL);
  if (k === 'approval') return empty ? 'Aprovar para continuar?' : lines.slice(0, 4).join(NL);
  if (k === 'email') {
    const head = `Para: ${p.to || '(sem destinatário)'}` + (p.subject ? `${NL}Assunto: ${p.subject}` : '');
    return head + NL + (empty ? 'Resumo padrão da execução' : lines.slice(0, 2).join(NL));
  }
  if (MSG_KINDS.includes(k) && empty) return 'Mensagem padrão (pipeline, status, passo que falhou, commit e link)';
  return lines.slice(0, 4).join(NL);
}

function info(a: Action) {
  const k = kindOf(a);
  const lines = (a.script || '').split('\n');
  while (lines.length && !lines[lines.length - 1].trim()) lines.pop();
  const empty = !lines.join('').trim();
  const code = k === 'shell' || k === 'ssh';
  const filled = lines.filter(l => l.trim());
  return {
    k,
    code,
    // Codigo: a primeira linha util e quantas faltam; demais tipos: o resumo numa linha so.
    line: code ? (filled[0] || '(sem comando)').trim() : summary(a, k, lines, empty).split('\n').map(l => l.trim()).filter(Boolean).join('  ·  '),
    more: code ? Math.max(0, filled.length - 1) : 0,
    dim: (MSG_KINDS.includes(k) && empty) || (code && empty),
    tag: k === 'shell' ? a.shell || 'shell padrão' : k === 'ssh' ? `SSH · ${a.shell || 'bash'}` : KIND_LABEL[k],
  };
}

/** Ultimo envio desta acao (SFTP, FTP, ou Copiar com "so o que mudou"), pelo nome e tipo. */
function sent(a: Action): DeployTarget | undefined {
  const tracked = a.kind === 'sftp' || a.kind === 'ftp' || (a.kind === 'copy' && a.params?.changed_only === 'true');
  if (!tracked) return undefined;
  return (props.targets || []).find(t => t.kind === a.kind && t.action_name === a.name);
}

/** Clique na linha abre a edicao (menos nos botoes). */
function onRow(ev: MouseEvent, i: number) {
  if (!props.admin || (ev.target as HTMLElement).closest('a,button,input,label')) return;
  emit('edit', i);
}
</script>

<template>
  <div class="flow" role="tabpanel">
    <p class="flow-sub">{{ subtitle }}</p>
    <div v-if="!n" class="flow-empty">
      <span>{{ emptyMsg }}</span>
      <button v-if="admin" class="btn sm" @click="emit('add', 0)"><AppIcon name="plus" cls="sm" />Adicionar ação</button>
    </div>
    <template v-else>
      <template v-for="(a, i) in list" :key="i">
        <div v-if="admin" class="flow-add" :class="{ first: i === 0 }">
          <button class="addbtn" :title="i === 0 ? 'Adicionar ação no início' : 'Adicionar ação aqui'" @click="emit('add', i)"><AppIcon name="plus" /></button>
        </div>
        <div v-else-if="i > 0" class="flow-gap"></div>
        <div class="arow" :class="{ off: a.disabled, click: admin }" :title="admin ? 'Clique para editar' : undefined" @click="onRow($event, i)">
          <ActionNode :kind="info(a).k" />
          <div class="arow-main">
            <div class="arow-hd">
              <span class="n">{{ pad(i + 1) }}</span><span class="ttl">{{ a.name }}</span>
              <span class="chip" :class="{ mono: info(a).code }">{{ info(a).tag }}</span>
              <span v-if="a.disabled" class="chip">Desligada</span>
            </div>
            <div class="arow-sum" :class="{ mono: info(a).code && !info(a).dim, dim: info(a).dim }">{{ info(a).line }}<span v-if="info(a).more" class="more">+{{ info(a).more }} {{ info(a).more === 1 ? 'linha' : 'linhas' }}</span></div>
            <div v-if="sent(a) || a.conditions?.length || a.retries || a.continue_on_error || a.timeout_secs != null || (info(a).code && a.workdir) || (info(a).k === 'telegram' && (a.chat_id || a.params?.attach_log))" class="flags">
              <span v-if="sent(a)" class="chip ok" :title="`${sent(a)!.target} · ${sent(a)!.files} arquivos` + (sent(a)!.commit_sha ? ` · commit ${sent(a)!.commit_sha!.slice(0, 7)}` : '')"><AppIcon name="check" />Enviado <RelTime :at="sent(a)!.updated_at" /></span>
              <span v-if="a.conditions?.length" class="chip" :class="{ warn: hasMissingReference(a) }"
                :title="hasMissingReference(a) ? 'Condição sobre uma ação que não existe mais neste pipeline' : undefined"
              >{{ a.conditions.length }} {{ a.conditions.length === 1 ? 'condição' : 'condições' }}<template v-if="a.condition_mode === 'any' && a.conditions.length > 1"> (qualquer uma)</template></span>
              <span v-if="a.retries" class="chip">{{ a.retries }} {{ a.retries === 1 ? 'tentativa' : 'tentativas' }}</span>
              <span v-if="a.continue_on_error" class="chip warn"><AppIcon name="alert" />Continua em erro</span>
              <span v-if="a.timeout_secs != null" class="chip"><AppIcon name="timer" />Limite {{ a.timeout_secs }}s</span>
              <span v-if="info(a).code && a.workdir" class="chip mono"><AppIcon name="folder" />{{ a.workdir }}</span>
              <span v-if="info(a).k === 'telegram' && a.chat_id" class="chip mono">chat {{ a.chat_id }}</span>
              <span v-if="info(a).k === 'telegram' && a.params?.attach_log" class="chip mono">log</span>
            </div>
          </div>
          <div v-if="admin" class="arow-tools">
            <div class="hover-tools">
              <button class="btn icon sm ghost" title="Mover para cima" :disabled="busy || i === 0" @click="emit('move', i, -1)"><AppIcon name="up" /></button>
              <button class="btn icon sm ghost" title="Mover para baixo" :disabled="busy || i === n - 1" @click="emit('move', i, 1)"><AppIcon name="down" /></button>
              <button class="btn icon sm ghost" title="Editar" @click="emit('edit', i)"><AppIcon name="pencil" /></button>
              <button class="btn icon sm ghost danger" title="Remover" @click="emit('del', i)"><AppIcon name="trash" /></button>
            </div>
            <button class="switch" role="switch" :aria-checked="!a.disabled" :aria-label="a.disabled ? 'Ligar ação' : 'Desligar ação'" :title="a.disabled ? 'Ligar ação' : 'Desligar ação'" :disabled="busy" @click="emit('toggle', i)"><span></span></button>
          </div>
        </div>
      </template>
      <div v-if="admin" class="flow-add last">
        <button class="addbtn" title="Adicionar ação no fim" @click="emit('add', n)"><AppIcon name="plus" /></button>
        <button class="lbl" @click="emit('add', n)">Adicionar ação</button>
      </div>
    </template>
  </div>
</template>
