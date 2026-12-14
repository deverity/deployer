<script setup lang="ts">
import { nextTick, onMounted, ref } from 'vue';
import { api, ApiError, errMsg } from '@/api/client';
import type { EnvVar } from '@/api/types';
import { issue, type FieldIssue } from '@/lib/fieldIssues';
import { useSessionStore } from '@/stores/session';
import { toast } from '@/lib/toast';
import EnvTable from '@/components/ui/EnvTable.vue';
import PageState from '@/components/ui/PageState.vue';

const session = useSessionStore();
const loading = ref(true);
const saving = ref(false);
const error = ref<unknown>(null);
const saveError = ref('');
const issues = ref<FieldIssue[]>([]);
const env = ref<EnvVar[]>([]);
const form = ref<HTMLFormElement>();
const path = '/api/settings/env';

function loadRows(rows: EnvVar[]) {
  env.value = rows.map(v => ({ ...v, value: v.secret ? '' : v.value }));
}

onMounted(async () => {
  try {
    if (!session.isAdmin) throw new Error('Sem permissão');
    loadRows((await api<{ env: EnvVar[] }>('GET', path)).env);
  } catch (e) {
    error.value = e;
  } finally {
    loading.value = false;
  }
});

function clearIssues(field?: string) {
  issues.value = field ? issues.value.filter(it => it.field !== field) : [];
}

async function save() {
  if (saving.value) return;
  saving.value = true;
  saveError.value = '';
  clearIssues();
  try {
    loadRows((await api<{ env: EnvVar[] }>('PUT', path, { env: env.value })).env);
    toast('Variáveis globais salvas.');
  } catch (e) {
    if (e instanceof ApiError && e.field) {
      issues.value = [issue(e.field, e.message)];
    } else {
      saveError.value = errMsg(e);
    }
  } finally {
    saving.value = false;
  }
  if (issues.value.length) {
    await nextTick();
    form.value?.querySelector<HTMLElement>('[data-field][data-error] :is(input, textarea)')?.focus();
  }
}
</script>

<template>
  <PageState :loading="loading" :error="error">
    <div class="page">
      <form ref="form" class="card panel" @submit.prevent="save">
        <header class="panel-head solo">
          <div><h1>Variáveis globais</h1><div class="lead">Valem para todos os pipelines de todos os projetos.</div></div>
        </header>
        <fieldset class="variables-body" :disabled="saving">
          <EnvTable v-model="env" :issues="issues" @clear-issues="clearIssues" />
        </fieldset>
        <footer class="panel-foot">
          <p v-if="saveError" class="err" role="alert">{{ saveError }}</p>
          <button type="submit" class="btn primary" :disabled="saving">{{ saving ? 'Salvando…' : 'Salvar' }}</button>
        </footer>
      </form>
    </div>
  </PageState>
</template>

<style scoped>
.variables-body { border: 0; padding: 16px 20px; margin: 0; min-width: 0; }
.panel-foot .err { margin: 0 auto 0 0; color: var(--err); font-size: 13px; }
</style>
