<script setup lang="ts">
import { computed, ref } from 'vue';
import { api, ApiError } from '@/api/client';
import type { Id, Pipeline } from '@/api/types';
import ModalDialog from '@/components/ui/ModalDialog.vue';
import { issue } from '@/lib/fieldIssues';

const props = defineProps<{ projectId: Id }>();
const emit = defineEmits<{
  close: [];
  imported: [pipeline: Pipeline, warnings: string[]];
}>();

const source = ref('');
const name = ref('');
const reading = ref(false);
const fileError = ref('');
const groups = [
  ['actions', 'Ao executar'],
  ['on_failure', 'Em caso de falha'],
  ['on_success', 'Em caso de sucesso'],
  ['on_recovery', 'Voltou ao normal'],
  ['on_suppressed', 'Ao ignorar erro'],
  ['on_cancel', 'Ao cancelar'],
  ['on_waiting', 'Aguardando aprovação'],
] as const;

function record(value: unknown): Record<string, unknown> | undefined {
  return value && typeof value === 'object' && !Array.isArray(value)
    ? value as Record<string, unknown>
    : undefined;
}

const document = computed(() => {
  try {
    return record(JSON.parse(source.value));
  } catch {
    return undefined;
  }
});

const preview = computed(() => {
  const doc = document.value;
  const pipeline = record(doc?.pipeline);
  if (doc?.format !== 'deployer-pipeline' || doc.version !== 1 || !pipeline) return null;
  const variables = Array.isArray(pipeline.env) ? pipeline.env : [];
  return {
    name: typeof pipeline.name === 'string' ? pipeline.name : '',
    groups: groups.map(([key, label]) => ({
      key, label, count: Array.isArray(pipeline[key]) ? pipeline[key].length : 0,
    })),
    variables: variables.map(record).filter(v => typeof v?.key === 'string'),
    integrations: Object.entries(record(doc.integrations) ?? {}).flatMap(([path, value]) => {
      const integration = record(value);
      return typeof integration?.name === 'string' && typeof integration.kind === 'string'
        ? [{ path, name: integration.name, kind: integration.kind }]
        : [];
    }),
  };
});

async function readFile(event: Event) {
  const file = (event.target as HTMLInputElement).files?.[0];
  if (!file) return;
  reading.value = true;
  fileError.value = '';
  try {
    source.value = await file.text();
  } catch {
    fileError.value = 'Não foi possível ler o arquivo.';
  } finally {
    reading.value = false;
  }
}

async function save() {
  if (reading.value) return false;
  if (fileError.value) return issue('document', fileError.value);
  if (!preview.value) return issue('document', 'Selecione ou cole um documento deployer-pipeline versão 1.');
  try {
    const result = await api<{ pipeline: Pipeline; warnings: string[] }>('POST', '/api/pipelines/import', {
      project_id: props.projectId,
      name: name.value.trim() || undefined,
      document: document.value,
    });
    emit('imported', result.pipeline, result.warnings);
  } catch (error) {
    if (error instanceof ApiError && error.field && error.field !== 'name' && error.field !== 'project_id') {
      return issue('document', error.field === 'document' ? error.message : `${error.field}: ${error.message}`);
    }
    throw error;
  }
}
</script>

<template>
  <ModalDialog title="Importar pipeline" submit="Importar" :save="save" @close="emit('close')">
    <div class="fld" data-field="document">
      <label for="pipeline-import-file">Arquivo JSON</label>
      <input id="pipeline-import-file" type="file" accept=".json,application/json" :disabled="reading" @change="readFile" />
      <label for="pipeline-import-json">Ou cole o JSON</label>
      <textarea id="pipeline-import-json" v-model="source" rows="5" spellcheck="false" :disabled="reading" @input="fileError = ''" />
    </div>
    <div class="fld" data-field="name">
      <label for="pipeline-import-name">Novo nome (opcional)</label>
      <input id="pipeline-import-name" v-model="name" type="text" :placeholder="preview?.name" />
    </div>
    <section v-if="preview" aria-label="Prévia da importação">
      <h3>{{ preview.name || 'Pipeline' }}</h3>
      <ul>
        <li v-for="group in preview.groups" :key="group.key">{{ group.label }} · {{ group.count }} {{ group.count === 1 ? 'ação' : 'ações' }}</li>
      </ul>
      <strong>Variáveis</strong>
      <ul v-if="preview.variables.length">
        <li v-for="(variable, index) in preview.variables" :key="index">{{ variable?.key }}<span v-if="variable?.secret === true"> (secreta)</span></li>
      </ul>
      <p v-else>Nenhuma variável.</p>
      <strong>Integrações referenciadas</strong>
      <ul v-if="preview.integrations.length">
        <li v-for="integration in preview.integrations" :key="integration.path">{{ integration.name }} ({{ integration.kind }})</li>
      </ul>
      <p v-else>Nenhuma integração referenciada.</p>
    </section>
  </ModalDialog>
</template>
