<script setup lang="ts">
import type { Action } from '@/api/types';
import { issue, type FieldIssue } from '@/lib/fieldIssues';

const props = defineProps<{ action: Action }>();
const p = props.action.params;
p.source ??= '.';
p.delete_removed ??= 'false';
p.changed_only ??= 'false';
const tracked = () => p.changed_only === 'true';
function setTracked(v: boolean) {
  p.changed_only = v ? 'true' : 'false';
  if (v) p.delete_removed = 'false';
}
p.ignore ??= '.git';

const ABSOLUTE = /^(?:\/|[a-z]:[\\/]|\\\\[^\\/]+[\\/][^\\/]+)/i;

defineExpose({
  validate(): FieldIssue[] {
    const target = (p.target || '').trim();
    if (!target) return [issue('params.target', 'Informe a pasta de destino.')];
    if (!ABSOLUTE.test(target)) return [issue('params.target', 'Use um caminho absoluto.')];
    return [];
  },
});
</script>

<template>
  <div>
    <div class="two">
      <div class="fld" data-field="params.source">
        <label>Origem</label>
        <input v-model="p.source" type="text" placeholder="." style="font-family: var(--mono)" />
        <div class="hint">Pasta relativa à pasta de trabalho.</div>
      </div>
      <div class="fld" data-field="params.target">
        <label>Destino <span class="req-mark" aria-hidden="true" style="color: var(--err)">*</span></label>
        <input v-model="p.target" type="text" placeholder="/var/www/app" style="font-family: var(--mono)" />
        <div class="hint">Sem <code>..</code> e fora da pasta de dados do Deployer. <code>${VAR}</code> inexistente ou vazia falha o passo.</div>
      </div>
    </div>
    <div class="fld" data-field="params.changed_only" style="margin-top: 16px">
      <label class="switch-row" style="padding: 0 12px; height: 36px">
        <input :checked="tracked()" type="checkbox" role="switch" style="width: 16px; height: 16px; accent-color: var(--accent)"
          @change="setTracked(($event.target as HTMLInputElement).checked)" />
        <span class="txt"><b style="font-size: 13px">Copiar só o que mudou desde a última cópia</b></span>
      </label>
      <div class="hint">Opcional. Guarda o que já foi copiado e não precisa listar o destino a cada vez (bom para pasta de rede grande); o que sai da origem é apagado no destino. Desligado, compara cada arquivo com o destino.</div>
    </div>
    <div class="fld" data-field="params.delete_removed" style="margin-top: 8px">
      <label class="switch-row" :style="{ padding: '0 12px', height: '36px', opacity: tracked() ? 0.5 : 1 }">
        <input v-model="p.delete_removed" type="checkbox" role="switch" true-value="true" false-value="false" :disabled="tracked()"
          style="width: 16px; height: 16px; accent-color: var(--accent)" />
        <span class="txt"><b style="font-size: 13px">Apagar removidos no destino</b></span>
      </label>
      <div v-if="tracked()" class="hint">Com a cópia rastreada, o que sai da origem já é apagado.</div>
      <div v-else class="hint">Recusado se o destino for a raiz da unidade ou a pasta pessoal.</div>
    </div>
    <div class="fld" data-field="params.ignore" style="margin-top: 16px">
      <label>Ignorar</label>
      <textarea v-model="p.ignore" class="mono" spellcheck="false" rows="3" placeholder="node_modules&#10;*.log" />
      <div class="hint">Um padrão (glob) por linha, com as mesmas regras do envio por SFTP/FTP (<code>/build</code> só na raiz, <code>*.log</code> em qualquer pasta). A pasta <code>.git</code> nunca é copiada.</div>
    </div>
  </div>
</template>
