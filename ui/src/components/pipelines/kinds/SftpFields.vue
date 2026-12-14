<script setup lang="ts">
// Campos das acoes SFTP e FTP: envio de arquivos do workspace para o servidor remoto.
import { computed, onMounted } from 'vue';
import type { Action } from '@/api/types';
import { issue, type Validation, type FieldIssue } from '@/lib/fieldIssues';
const props = defineProps<{ action: Action }>();
const p = props.action.params;
// padroes para acao nova (ou antiga sem os campos)
onMounted(() => {
  if (p.changed_only == null) p.changed_only = 'true';
  if (p.source == null) p.source = '.';
});
const changedOnly = () => p.changed_only !== 'false';
const ftp = computed(() => props.action.kind === 'ftp');
const OCTAL = /^[0-7]{3,4}$/;
defineExpose({
  validate: (): Validation => {
    const issues: FieldIssue[] = [];
    if (!props.action.integration_id) issues.push(issue('integration_id', ftp.value ? 'Escolha a integração FTP.' : 'Escolha a integração SSH.'));
    if (!(p.target || '').trim()) issues.push(issue('params.target', 'Informe a pasta de destino.'));
    // o FTP nao tem permissoes (chmod_* sao ignorados no servidor)
    if (!ftp.value) {
      for (const [k, l] of [['chmod_files', 'arquivos'], ['chmod_dirs', 'pastas']] as const) {
        const v = (p[k] || '').trim();
        if (v && !OCTAL.test(v)) issues.push(issue(`params.${k}`, `Permissão de ${l} inválida: use 3 ou 4 dígitos octais (ex.: 644).`));
      }
    }
    return issues;
  },
});
function setChanged(v: boolean) {
  p.changed_only = v ? 'true' : 'false';
  if (v) p.delete_removed = 'false';
}
</script>

<template>
  <div>
    <div class="two">
      <div class="fld" data-field="params.source"><label>Origem</label><input v-model="p.source" type="text" placeholder="." style="font-family: var(--mono)" />
        <div class="hint">Pasta ou arquivo, relativo ao workspace do pipeline.</div></div>
      <div class="fld" data-field="params.target"><label>Destino remoto <span class="req-mark" aria-hidden="true" style="color: var(--err)">*</span></label><input v-model="p.target" type="text" :placeholder="ftp ? '/public_html' : '/var/www/app'" style="font-family: var(--mono)" />
        <div class="hint">Sem <code>..</code>. <code>${VAR}</code> inexistente ou vazia falha o passo.</div></div>
    </div>
    <div class="fld" data-field="params.changed_only" style="margin-top: 16px"><label class="switch-row" style="padding: 0 12px; height: 36px">
      <input :checked="changedOnly()" type="checkbox" style="width: 16px; height: 16px; accent-color: var(--accent)" @change="setChanged(($event.target as HTMLInputElement).checked)" />
      <span class="txt"><b style="font-size: 13px">Enviar só o que mudou</b></span></label>
      <div class="hint">Cada destino guarda o que já recebeu: sobem só os arquivos novos ou alterados desde o último envio, e os que saíram da origem são apagados no servidor. O primeiro envio manda tudo. O servidor não precisa de git.</div></div>
    <div class="fld" data-field="params.delete_removed" style="margin-top: 8px"><label class="switch-row" :style="{ padding: '0 12px', height: '36px', opacity: changedOnly() ? 0.5 : 1 }">
      <input :checked="p.delete_removed === 'true'" :disabled="changedOnly()" type="checkbox" style="width: 16px; height: 16px; accent-color: var(--accent)" @change="p.delete_removed = ($event.target as HTMLInputElement).checked ? 'true' : 'false'" />
      <span class="txt"><b style="font-size: 13px">Apagar no destino o que não existe na origem</b></span></label>
      <div class="hint">Cuidado: arquivos que só existem no servidor serão apagados. Disponível só ao enviar tudo. Recusado com destino <code>/</code>, <code>.</code>, <code>~</code> ou vazio.</div></div>
    <div class="fld" data-field="params.ignore" style="margin-top: 16px"><label>Ignorar</label>
      <textarea v-model="p.ignore" class="mono" spellcheck="false" rows="3" placeholder=".git&#10;node_modules&#10;*.log" />
      <div class="hint">Um padrão (glob) por linha.</div></div>
    <details style="margin-top: 16px">
      <summary>Avançado</summary>
      <div v-if="ftp" class="fld" data-field="params.temp_upload" style="margin-top: 12px"><label class="switch-row" style="padding: 0 12px; height: 36px">
        <input :checked="p.temp_upload !== 'false'" type="checkbox" style="width: 16px; height: 16px; accent-color: var(--accent)" @change="p.temp_upload = ($event.target as HTMLInputElement).checked ? 'true' : 'false'" />
        <span class="txt"><b style="font-size: 13px">Enviar para um arquivo temporário e renomear</b></span></label>
        <div class="hint">Cada arquivo sobe com um nome temporário na mesma pasta e só substitui o antigo no fim, então o site nunca vê um arquivo pela metade. Desligue se o servidor não permite renomear ou recusa nomes que começam com ponto.</div></div>
      <template v-else>
        <div class="two" style="margin-top: 12px">
          <div class="fld" data-field="params.chmod_files"><label>Permissão dos arquivos</label><input v-model="p.chmod_files" type="text" placeholder="644" style="font-family: var(--mono)" /></div>
          <div class="fld" data-field="params.chmod_dirs"><label>Permissão das pastas</label><input v-model="p.chmod_dirs" type="text" placeholder="755" style="font-family: var(--mono)" /></div>
        </div>
        <div class="hint">Opcional. Dígitos octais; vazio mantém o padrão do servidor.</div>
      </template>
    </details>
  </div>
</template>
