<script setup lang="ts">
// Escolher a integracao da acao (so do tipo `kind`, globais ou do projeto), com link para cadastrar.
import { computed, ref, watch } from 'vue';
import { api, ApiError, errMsg } from '@/api/client';
import AppIcon from '@/components/ui/AppIcon.vue';
import { useSessionStore } from '@/stores/session';
import type { Id, Integration, IntegrationKind, TestResult } from '@/api/types';
const props = defineProps<{ kind?: IntegrationKind; integrations: Integration[]; projectId: Id; required?: boolean }>();
const model = defineModel<Id | null>({ required: true });
const ofKind = computed(() => props.integrations.filter(x => x.kind === props.kind));
const globals = computed(() => ofKind.value.filter(x => x.project_id == null));
const locals = computed(() => ofKind.value.filter(x => x.project_id === props.projectId));
const available = computed(() => globals.value.length + locals.value.length);
// id escolhido que nao existe mais (ou nao serve a este projeto/tipo)
const missing = computed(() => model.value != null && !globals.value.concat(locals.value).some(x => x.id === model.value));

const session = useSessionStore();
const testUnavailable = ref(false);
const testing = ref(false);
const result = ref<Pick<TestResult, 'ok' | 'message'> | null>(null);
let selectionVersion = 0;
watch([model, () => props.kind], () => {
  selectionVersion++;
  result.value = null;
}, { flush: 'sync' });

async function testConnection() {
  const id = model.value;
  if (id == null || missing.value || testing.value || testUnavailable.value) return;
  const version = selectionVersion;
  testing.value = true;
  result.value = null;
  try {
    const response = await api<TestResult>('POST', `/api/integrations/${id}/test`);
    if (version === selectionVersion) result.value = response;
  } catch (error) {
    if (session.me?.role === 'member' && error instanceof ApiError && (error.status === 403 || error.status === 404)) {
      testUnavailable.value = true;
    } else if (version === selectionVersion && !(error instanceof ApiError && error.shown)) {
      result.value = { ok: false, message: errMsg(error) };
    }
  } finally {
    testing.value = false;
  }
}
</script>

<template>
  <div v-if="kind" class="fld" data-field="integration_id">
    <label>Integração{{ required ? ' (obrigatória)' : ' (opcional)' }} <span v-if="required" class="req-mark" aria-hidden="true" style="color: var(--err)">*</span></label>
    <div class="integration-row">
      <select :value="model ?? ''" @change="model = ($event.target as HTMLSelectElement).value ? Number(($event.target as HTMLSelectElement).value) : null">
        <option value="">{{ required ? 'Escolha uma integração' : '—' }}</option>
        <option v-if="missing" :value="model ?? ''" disabled>(integração removida)</option>
        <optgroup v-if="globals.length" label="Globais"><option v-for="i in globals" :key="i.id" :value="i.id">{{ i.name }}</option></optgroup>
        <optgroup v-if="locals.length" label="Deste projeto"><option v-for="i in locals" :key="i.id" :value="i.id">{{ i.name }}</option></optgroup>
      </select>
      <button v-if="model != null && !missing && !testUnavailable" type="button" class="btn sm" :disabled="testing" @click="testConnection">
        {{ testing ? 'Testando…' : 'Testar conexão' }}
      </button>
    </div>
    <div v-if="result" class="test-result" :class="{ ok: result.ok }" role="status">
      <AppIcon :name="result.ok ? 'check' : 'alert'" />
      <span>{{ result.message }}</span>
    </div>
    <div v-if="missing" class="hint" style="color: var(--danger, #dc2626)">A integração escolhida não existe mais. Escolha outra.</div>
    <div v-if="!available" class="hint">Nenhuma integração deste tipo. <a href="#/admin/integrations">Cadastrar integração</a></div>
  </div>
</template>

<style scoped>
.integration-row { display: flex; align-items: center; gap: 8px; }
.integration-row select { flex: 1; min-width: 0; }
.integration-row button { flex-shrink: 0; }
.test-result { display: flex; align-items: center; gap: 6px; font-size: 12px; color: var(--err); }
.test-result.ok { color: var(--ok); }
</style>
