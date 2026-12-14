<script setup lang="ts">
// Campos das acoes Discord e Slack (mesmos campos; textos variam por action.kind).
import { computed, nextTick, ref } from 'vue';
import type { Action } from '@/api/types';
import { issue, type Validation } from '@/lib/fieldIssues';
import VarChips from '../VarChips.vue';
const props = defineProps<{ action: Action }>();
const nome = computed(() => (props.action.kind === 'slack' ? 'Slack' : 'Discord'));
const varUrl = computed(() => '${' + nome.value.toUpperCase() + '_WEBHOOK}');
const msgEl = ref<HTMLTextAreaElement>();
defineExpose({
  validate: (): Validation => {
    if (!(props.action.url || '').trim() && !props.action.integration_id) return [issue('url', `Informe a URL do webhook do ${nome.value} ou escolha uma integração.`)];
    return null;
  },
});
function insert(t: string) {
  const ta = msgEl.value;
  const cur = props.action.script;
  const s = ta?.selectionStart ?? cur.length;
  const e = ta?.selectionEnd ?? s;
  props.action.script = cur.slice(0, s) + t + cur.slice(e);
  nextTick(() => { if (ta) { ta.focus(); ta.selectionStart = ta.selectionEnd = s + t.length; } });
}
</script>

<template>
  <div>
    <div class="fld" data-field="url"><label>URL do webhook <span v-if="!action.integration_id" class="req-mark" aria-hidden="true" style="color: var(--err)">*</span></label>
      <input :value="action.url || ''" type="text" autocomplete="off" :placeholder="action.integration_id ? 'Da integração' : varUrl" style="font-family: var(--mono)" @input="action.url = ($event.target as HTMLInputElement).value" />
      <div class="hint">Com uma integração escolhida, deixe vazio. Sem integração, guarde a URL numa variável <b>secreta</b> e use <code>{{ varUrl }}</code>.</div></div>
    <div class="fld" data-field="script" style="margin-top: 16px"><label>Mensagem</label>
      <textarea ref="msgEl" v-model="action.script" spellcheck="false" rows="4" :placeholder="`Vazio = mensagem padrão no ${nome} com pipeline, status, passo que falhou, commit e link.`" />
      <div class="hint">Clique numa variável para inserir:</div>
      <VarChips @insert="insert" /></div>
  </div>
</template>
