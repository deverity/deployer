<script setup lang="ts">
// Campos da acao Webhook HTTP: metodo, URL, cabecalhos e corpo.
import { computed, onMounted, ref } from 'vue';
import type { Action } from '@/api/types';
import CodeEditor from '@/components/ui/CodeEditor.vue';
import { issue, type Validation } from '@/lib/fieldIssues';
import VarChips from '../VarChips.vue';
const props = defineProps<{ action: Action }>();
const p = props.action.params;
const bodyEl = ref<InstanceType<typeof CodeEditor>>();
// sem Content-Type o servidor manda application/json
const bodyLang = computed(() => (!p.content_type?.trim() || /json/i.test(p.content_type) ? 'json' : 'text'));
onMounted(() => { if (!p.method) p.method = 'POST'; });
defineExpose({
  validate: (): Validation => {
    const url = (props.action.url || '').trim();
    if (!props.action.integration_id) {
      if (!url) return [issue('url', 'Informe a URL do webhook.')];
      if (!/^https?:\/\/[^\s/]+/i.test(url)) return [issue('url', 'A URL deve ser absoluta (http:// ou https://).')];
    }
    return null;
  },
});
</script>

<template>
  <div>
    <div class="two" style="grid-template-columns: 140px 1fr">
      <div class="fld" data-field="params.method"><label>Método</label>
        <select v-model="p.method"><option v-for="m in ['GET', 'POST', 'PUT', 'PATCH', 'DELETE']" :key="m" :value="m">{{ m }}</option></select></div>
      <div class="fld" data-field="url"><label>URL <span v-if="!action.integration_id" class="req-mark" aria-hidden="true" style="color: var(--err)">*</span></label>
        <input :value="action.url || ''" type="text" autocomplete="off" :placeholder="action.integration_id ? 'Vazio = base da integração; ou caminho, ex.: /deploy' : 'https://api.exemplo.com/deploy'" style="font-family: var(--mono)" @input="action.url = ($event.target as HTMLInputElement).value" />
        <div v-if="action.integration_id" class="hint">Com integração, pode ser um caminho relativo à URL base; uma URL completa precisa estar no mesmo servidor (esquema, host e porta) da base.</div></div>
    </div>
    <div class="fld" data-field="params.headers" style="margin-top: 16px"><label>Cabeçalhos</label>
      <textarea v-model="p.headers" class="mono" spellcheck="false" rows="3" placeholder="Authorization: Bearer ${API_TOKEN}&#10;X-Origem: deployer" />
      <div class="hint">Um por linha, no formato <code>Nome: valor</code>. Guarde segredos em variáveis secretas.</div></div>
    <div class="two" style="margin-top: 16px">
      <div class="fld" data-field="params.content_type"><label>Content-Type</label><input v-model="p.content_type" type="text" placeholder="application/json" style="font-family: var(--mono)" /></div>
      <div class="fld" data-field="params.expect_status"><label>Status esperado</label><input v-model="p.expect_status" type="text" placeholder="2xx" style="font-family: var(--mono)" /><div class="hint">Ex.: <code>2xx</code>, <code>200</code> ou <code>200,204</code>.</div></div>
    </div>
    <div class="fld" data-field="script" style="margin-top: 16px"><label>Corpo</label>
      <CodeEditor ref="bodyEl" v-model="action.script" :lang="bodyLang" rows="5" placeholder="{&quot;pipeline&quot;: &quot;${DEPLOYER_PIPELINE}&quot;, &quot;status&quot;: &quot;${DEPLOYER_STATUS}&quot;}" />
      <div class="hint">Com Content-Type JSON, cada <code>${VAR}</code> entra escapada para string JSON: use-a entre aspas. Variável inexistente ou vazia na URL falha o passo.</div>
      <div class="hint">Clique numa variável para inserir:</div>
      <VarChips @insert="t => bodyEl?.insert(t)" /></div>
  </div>
</template>
