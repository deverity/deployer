<script setup lang="ts">
import { computed, onMounted, ref, watch } from 'vue';
import { tryApi } from '@/api/client';
import type { Id, RunValue, Status } from '@/api/types';
import AppIcon from '@/components/ui/AppIcon.vue';
import { isFinal } from '@/lib/format';
import { toast } from '@/lib/toast';

const props = defineProps<{ runId: Id; status: Status }>();
const values = ref<RunValue[]>();
const loading = ref(true);
const filter = ref('');
const filtered = computed(() => {
  const query = filter.value.trim().toLowerCase();
  return values.value?.filter(value => value.key.toLowerCase().includes(query)) ?? [];
});

const sources = new Map([
  ['global', 'Global'],
  ['project', 'Projeto'],
  ['run', 'Execução'],
  ['pipeline', 'Pipeline'],
  ['deployer', 'Deployer'],
  ['action', 'Ação'],
]);

// Valores so mudam enquanto o run anda: carrega no mount e de novo quando o status chega ao fim.
let request = 0;
async function load() {
  const token = ++request;
  const data = await tryApi<RunValue[]>('GET', `/api/runs/${props.runId}/values`);
  if (token !== request) return;
  values.value = data;
  loading.value = false;
}
onMounted(load);
watch(() => props.status, status => { if (isFinal(status)) void load(); });

const isFile = (value: RunValue) => value.kind === 'file' || value.kind === 'ssh_key';

async function copyValue(value: RunValue) {
  if (value.secret && !isFile(value)) return;
  try {
    await navigator.clipboard.writeText(value.value);
    toast('Valor copiado.');
  } catch {
    toast('Não foi possível copiar o valor.', 'error');
  }
}
</script>

<template>
  <div class="card">
    <div v-if="loading" class="empty inline"><span class="spin" /> Carregando valores...</div>
    <div v-else-if="!values" class="empty inline">Não foi possível carregar os valores.</div>
    <div v-else-if="!values.length" class="empty inline">Este run não guardou valores.</div>
    <template v-else>
      <div class="fld values-search">
        <label for="run-values-search">Buscar por nome</label>
        <input id="run-values-search" v-model="filter" type="text" placeholder="Ex.: VERSAO" autocomplete="off" />
      </div>
      <div class="table-wrap">
        <table v-if="filtered.length" class="tbl">
          <thead><tr><th>Nome</th><th>Valor</th><th>Origem</th></tr></thead>
          <tbody>
            <tr v-for="value in filtered" :key="value.key">
              <td><code>{{ value.key }}</code></td>
              <td>
                <code class="value-text">{{ value.secret && !isFile(value) ? '••••••' : value.value }}</code>
                <span v-if="isFile(value)" class="chip value-tool"><AppIcon v-if="value.secret" name="lock" />{{ value.kind === 'ssh_key' ? 'chave SSH' : 'arquivo' }}</span>
                <span v-else-if="value.secret" class="chip value-tool"><AppIcon name="lock" />secreto</span>
                <button v-if="value.value && (!value.secret || isFile(value))" type="button" class="btn icon sm ghost value-tool" :aria-label="`Copiar valor de ${value.key}`" title="Copiar valor" @click="copyValue(value)">
                  <AppIcon name="copy" />
                </button>
              </td>
              <td>{{ sources.get(value.source) ?? value.source }}</td>
            </tr>
          </tbody>
        </table>
        <div v-else class="empty inline">Nenhum valor com esse nome.</div>
      </div>
    </template>
    <div class="hint values-help">
      Para definir um valor em uma ação, escreva no arquivo de ambiente da execução.
      <div>Bash <code>echo "VERSAO=1.2.3" &gt;&gt; "$DEPLOYER_ENV_FILE"</code></div>
      <div>PowerShell <code>Add-Content $env:DEPLOYER_ENV_FILE "VERSAO=1.2.3"</code></div>
    </div>
  </div>
</template>

<style scoped>
.values-search, .values-help { padding: 12px 16px; }
.values-help { border-top: 1px solid var(--border); }
.values-help code, .value-text { white-space: pre-wrap; overflow-wrap: anywhere; }
.value-tool { margin-left: 8px; }
</style>
