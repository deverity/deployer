<script setup lang="ts">
// Campos da acao E-mail (SMTP): destinatarios, assunto e corpo.
import { nextTick, ref } from 'vue';
import type { Action } from '@/api/types';
import { issue, type Validation, type FieldIssue } from '@/lib/fieldIssues';
import VarChips from '../VarChips.vue';
const props = defineProps<{ action: Action }>();
const p = props.action.params;
const bodyEl = ref<HTMLTextAreaElement>();
const MAIL = /^[^\s@,;]+@[^\s@,;]+\.[^\s@,;]+$/;
const split = (s: string) => s.split(/[,;\n]/).map(x => x.trim()).filter(Boolean);
defineExpose({
  validate: (): Validation => {
    const issues: FieldIssue[] = [];
    if (!props.action.integration_id) issues.push(issue('integration_id', 'Escolha a integração SMTP.'));
    const to = split(p.to || '');
    if (!to.length) issues.push(issue('params.to', 'Informe ao menos um destinatário.'));
    else if (to.some(x => !MAIL.test(x))) issues.push(issue('params.to', 'Há um e-mail inválido em Para.'));
    if (split(p.cc || '').some(x => !MAIL.test(x))) issues.push(issue('params.cc', 'Há um e-mail inválido em Cc.'));
    return issues;
  },
});
function insert(t: string) {
  const ta = bodyEl.value;
  const cur = props.action.script;
  const s = ta?.selectionStart ?? cur.length;
  const e = ta?.selectionEnd ?? s;
  props.action.script = cur.slice(0, s) + t + cur.slice(e);
  nextTick(() => { if (ta) { ta.focus(); ta.selectionStart = ta.selectionEnd = s + t.length; } });
}
</script>

<template>
  <div>
    <div class="two">
      <div class="fld" data-field="params.to"><label>Para <span class="req-mark" aria-hidden="true" style="color: var(--err)">*</span></label><input v-model="p.to" type="text" placeholder="time@empresa.com, outro@empresa.com" /><div class="hint">Separe vários endereços por vírgula.</div></div>
      <div class="fld" data-field="params.cc"><label>Cc</label><input v-model="p.cc" type="text" placeholder="Opcional" /></div>
    </div>
    <div class="fld" data-field="params.subject" style="margin-top: 16px"><label>Assunto</label><input v-model="p.subject" type="text" placeholder="[${DEPLOYER_STATUS}] ${DEPLOYER_PIPELINE} #${DEPLOYER_RUN_NUMBER}" />
      <div class="hint">Vazio = assunto padrão com status, pipeline e número do run.</div></div>
    <div class="fld" data-field="params.html" style="margin-top: 16px"><label class="switch-row" style="padding: 0 12px; height: 36px">
      <input :checked="p.html === 'true'" type="checkbox" style="width: 16px; height: 16px; accent-color: var(--accent)" @change="p.html = ($event.target as HTMLInputElement).checked ? 'true' : 'false'" />
      <span class="txt"><b style="font-size: 13px">Corpo em HTML</b></span></label>
      <div v-if="p.html === 'true'" class="hint">As variáveis entram escapadas (<code>&lt;</code> vira <code>&amp;lt;</code>): o HTML vem só do texto do corpo.</div></div>
    <div class="fld" data-field="script" style="margin-top: 8px"><label>Corpo</label>
      <textarea ref="bodyEl" v-model="action.script" spellcheck="false" rows="5" placeholder="Vazio = resumo padrão com pipeline, status, passo que falhou, commit e link." />
      <div class="hint">Clique numa variável para inserir:</div>
      <VarChips @insert="insert" /></div>
  </div>
</template>
