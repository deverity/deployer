<script setup lang="ts">
// Campos da acao SSH: script remoto, pasta remota e shell. Edita `action` no lugar.
import type { Action } from '@/api/types';
import { issue, type Validation, type FieldIssue } from '@/lib/fieldIssues';
const props = defineProps<{ action: Action }>();
defineExpose({
  validate: (): Validation => {
    const issues: FieldIssue[] = [];
    if (!props.action.integration_id) issues.push(issue('integration_id', 'Escolha a integração SSH.'));
    if (!props.action.script.trim()) issues.push(issue('script', 'Informe o script da ação.'));
    return issues;
  },
});
// Tab insere 2 espacos (como no shell)
function onTab(ev: KeyboardEvent) {
  if (ev.key !== 'Tab' || ev.shiftKey) return;
  ev.preventDefault();
  const ta = ev.target as HTMLTextAreaElement;
  const s = ta.selectionStart;
  props.action.script = ta.value.slice(0, s) + '  ' + ta.value.slice(ta.selectionEnd);
  requestAnimationFrame(() => { ta.selectionStart = ta.selectionEnd = s + 2; });
}
</script>

<template>
  <div>
    <div class="fld" data-field="script"><label>Script <span class="req-mark" aria-hidden="true" style="color: var(--err)">*</span></label>
      <textarea v-model="action.script" class="code" spellcheck="false" placeholder="cd /var/www/app&#10;git pull&#10;sudo systemctl restart app" @keydown="onTab" />
      <div class="hint">Cada linha roda no servidor remoto, pela conexão da integração. As variáveis do pipeline e as <code>DEPLOYER_*</code> ficam disponíveis. Os comandos não leem o script como entrada: <code>cat</code> ou <code>read</code> sem redirecionamento recebem entrada vazia.</div></div>
    <div class="two" style="margin-top: 16px">
      <div class="fld" data-field="workdir"><label>Pasta remota</label><input :value="action.workdir || ''" type="text" placeholder="Pasta inicial do usuário" style="font-family: var(--mono)" @input="action.workdir = ($event.target as HTMLInputElement).value" />
        <div class="hint"><code>${VAR}</code> inexistente ou vazia falha o passo.</div></div>
      <div class="fld" data-field="shell"><label>Shell</label>
        <select :value="action.shell || 'bash'" @change="action.shell = ($event.target as HTMLSelectElement).value"><option value="bash">bash</option><option value="sh">sh</option></select></div>
    </div>
  </div>
</template>
