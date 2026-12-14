<script setup lang="ts">
import { watch } from 'vue';
import type { EnvKind, EnvVar } from '@/api/types';
import type { FieldIssue } from '@/lib/fieldIssues';
import AppIcon from '@/components/ui/AppIcon.vue';
import EnvValueInput from '@/components/ui/EnvValueInput.vue';
import RelTime from '@/components/ui/RelTime.vue';

defineProps<{ label?: string; issues?: FieldIssue[]; persistent?: boolean }>();
const rows = defineModel<EnvVar[]>({ required: true });
const emit = defineEmits<{ clearIssues: [field?: string] }>();
let saved = new WeakSet<EnvVar>();
watch(rows, loaded => { saved = new WeakSet(loaded); }, { immediate: true });

function changeKind(row: EnvVar, index: number, event: Event) {
  row.kind = (event.target as HTMLSelectElement).value as EnvKind;
  if (row.kind === 'ssh_key') row.secret = true;
  if (row.kind === 'text') row.file_mode = null;
  else row.persistent = false;
  emit('clearIssues', `env.${index}.value`);
  emit('clearIssues', `env.${index}.file_mode`);
  emit('clearIssues', `env.${index}.persistent`);
}
</script>

<template>
  <div class="fld">
    <span v-if="label" class="lbl">{{ label }}</span>
    <table v-if="rows.length" class="envtbl">
      <thead><tr><th>Nome</th><th>Tipo</th><th>Valor</th><th>Segredo</th><th v-if="persistent">Persistente</th><th></th></tr></thead>
      <tbody>
        <tr v-for="(row, i) in rows" :key="i">
          <td :data-field="`env.${i}.key`" :data-error="issues?.find(it => it.field === `env.${i}.key`)?.message">
            <input v-model="row.key" type="text" data-k placeholder="NOME" :aria-label="`Nome da variável ${i + 1}`" @input="emit('clearIssues', `env.${i}.key`)" />
          </td>
          <td>
            <select :value="row.kind ?? 'text'" :aria-label="`Tipo da variável ${i + 1}`" @change="changeKind(row, i, $event)">
              <option value="text">Texto</option>
              <option value="file">Arquivo</option>
              <option value="ssh_key">Chave SSH</option>
            </select>
          </td>
          <td>
            <EnvValueInput :row="row" :index="i" :issues="issues"
              :placeholder="row.secret && saved.has(row) && !row.value ? '•••••• (mantido)' : undefined"
              @clear-issue="emit('clearIssues', $event)" />
            <div v-if="persistent && row.persisted_at" class="hint">Gravada por uma execução <RelTime :at="row.persisted_at" /></div>
          </td>
          <td class="c"><input v-model="row.secret" type="checkbox" :aria-label="`Segredo da variável ${i + 1}`"
            :disabled="row.kind === 'ssh_key'" :title="row.kind === 'ssh_key' ? 'Chave SSH é sempre secreta' : undefined" /></td>
          <td v-if="persistent" class="c" :data-field="`env.${i}.persistent`" :data-error="issues?.find(it => it.field === `env.${i}.persistent`)?.message">
            <input v-model="row.persistent" type="checkbox" :aria-label="`Persistente da variável ${i + 1}`"
              :disabled="(row.kind ?? 'text') !== 'text'"
              :title="(row.kind ?? 'text') !== 'text' ? 'Só variáveis do tipo texto podem ser persistentes' : undefined"
              @change="emit('clearIssues', `env.${i}.persistent`)" />
          </td>
          <td class="x"><button type="button" class="btn icon sm ghost danger" title="Remover variável" aria-label="Remover variável" data-clears-errors @click="rows.splice(i, 1); emit('clearIssues')"><AppIcon name="x" /></button></td>
        </tr>
      </tbody>
    </table>
    <div><button type="button" class="btn sm" @click="rows.push({ key: '', value: '', secret: false, kind: 'text', persist_rev: 0 })"><AppIcon name="plus" />Adicionar variável</button></div>
    <div class="hint">Pipelines herdam estas variáveis; uma variável com o mesmo nome no pipeline vence.</div>
    <div class="hint">Deixe o valor vazio para manter um segredo já salvo.</div>
    <div class="hint">Arquivo e Chave SSH: o conteúdo vira um arquivo temporário em cada execução (permissão 600 por padrão) e a variável recebe o caminho dele. O arquivo é apagado no fim da execução.</div>
    <div v-if="persistent" class="hint">Persistente: se uma ação escrever NOME=valor em $DEPLOYER_ENV_FILE e a execução terminar com sucesso, o novo valor fica salvo para as próximas execuções. Se uma execução gravar enquanto esta tela está aberta, o valor gravado por ela é mantido.</div>
  </div>
</template>
