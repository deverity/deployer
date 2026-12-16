<script setup lang="ts">
import type { EnvVar } from '@/api/types';
import type { FieldIssue } from '@/lib/fieldIssues';
import { fileLang } from '@/lib/highlight';
import CodeEditor from './CodeEditor.vue';

const props = defineProps<{ row: EnvVar; index: number; placeholder?: string; issues?: FieldIssue[] }>();
const emit = defineEmits<{ clearIssue: [field: string] }>();
const field = (name: 'value' | 'file_mode') => `env.${props.index}.${name}`;
const error = (name: 'value' | 'file_mode') => props.issues?.find(it => it.field === field(name))?.message;
</script>

<template>
  <div :data-field="field('value')" :data-error="error('value')">
    <input v-if="!row.kind || row.kind === 'text'" v-model="row.value"
      :data-field="field('value')" :type="row.secret ? 'password' : 'text'" :placeholder="placeholder"
      :aria-label="`Valor da variável ${index + 1}`" autocomplete="off" @input="emit('clearIssue', field('value'))" />
    <CodeEditor v-else v-model="row.value" :lang="row.kind === 'ssh_key' ? 'text' : fileLang(row.value)" compact :data-field="field('value')" rows="3"
      autocomplete="off" :aria-label="`Valor da variável ${index + 1}`"
      :placeholder="placeholder ?? (row.kind === 'ssh_key' ? '-----BEGIN OPENSSH PRIVATE KEY-----' : 'Conteúdo do arquivo')"
      @input="emit('clearIssue', field('value'))" />
  </div>
  <div v-if="row.kind && row.kind !== 'text'" class="file-mode"
    :data-field="field('file_mode')" :data-error="error('file_mode')">
    <label>
      Permissão
      <input v-model="row.file_mode" :data-field="field('file_mode')" type="text" inputmode="numeric" maxlength="4"
        placeholder="600" :aria-label="`Permissão do arquivo da variável ${index + 1}`"
        @input="emit('clearIssue', field('file_mode'))" />
    </label>
  </div>
</template>

<style scoped>
.file-mode { margin-top: 6px; }
.file-mode label { display: flex; align-items: center; gap: 8px; }
.file-mode input { width: 5em; }
</style>
