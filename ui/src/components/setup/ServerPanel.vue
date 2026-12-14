<script setup lang="ts">
import { nextTick, onMounted, ref } from 'vue';
import { api, ApiError, errMsg } from '@/api/client';
import type { SetupConfig, SetupConfigFile } from '@/api/types';
import { issue, type FieldIssue } from '@/lib/fieldIssues';
import { copyText } from '@/lib/prefs';
import { randomSecret } from '@/lib/secret';
import { toast } from '@/lib/toast';

defineProps<{ wizard?: boolean }>();
const emit = defineEmits<{ saved: []; skip: [] }>();
const saving = defineModel<boolean>('saving', { default: false });

const fields = [
  { key: 'addr', label: 'Endereço', env: 'DEPLOYER_ADDR', type: 'text' },
  { key: 'public_url', label: 'URL pública', env: 'DEPLOYER_PUBLIC_URL', type: 'text' },
  { key: 'token', label: 'Token da API (opcional)', env: 'DEPLOYER_TOKEN', type: 'password' },
] as const;

const config = ref<SetupConfig>();
const draft = ref<SetupConfigFile>();
const loading = ref(false);
const loadError = ref('');
const saveError = ref('');
const fieldIssue = ref<FieldIssue>();
const form = ref<HTMLFormElement>();
const masked = '********';

// Variavel de ambiente vence o arquivo: o campo mostra o valor em uso e fica travado.
function fromEnv(key: keyof SetupConfigFile) {
  return config.value?.effective[key].source === 'env';
}

function fill(result: SetupConfig) {
  config.value = result;
  draft.value = {
    ...result.file,
    extra_path: [...result.file.extra_path],
    trusted_proxies: [...result.file.trusted_proxies],
  };
}

async function load() {
  loading.value = true;
  loadError.value = '';
  try {
    fill(await api<SetupConfig>('GET', '/api/setup/config'));
  } catch (e) {
    loadError.value = errMsg(e);
  } finally {
    loading.value = false;
  }
}

onMounted(load);

function clearIssue(field?: string) {
  if (!field || fieldIssue.value?.field === field) fieldIssue.value = undefined;
}

function generateToken() {
  if (!draft.value) return;
  draft.value.token = randomSecret();
  clearIssue('token');
}

async function copyToken() {
  if (!draft.value) return;
  if (await copyText(draft.value.token)) toast('Token copiado.');
  else toast('Não foi possível copiar o valor.', 'error');
}

async function save() {
  if (saving.value || !draft.value) return;
  saving.value = true;
  saveError.value = '';
  clearIssue();
  try {
    fill(await api<SetupConfig>('PUT', '/api/setup/config', draft.value));
    toast('Configuração do servidor salva.');
    emit('saved');
  } catch (e) {
    if (e instanceof ApiError && e.field) fieldIssue.value = issue(e.field, e.message);
    else saveError.value = errMsg(e);
  } finally {
    saving.value = false;
  }
  if (fieldIssue.value) {
    await nextTick();
    const input = form.value?.querySelector<HTMLElement>('[data-field][data-error] :is(input, button)');
    if (input) input.focus();
    else saveError.value = fieldIssue.value.message;
  }
}
</script>

<template>
  <form ref="form" class="card panel setup-form" novalidate @submit.prevent="save">
    <header class="panel-head solo">
      <div>
        <h1>Servidor</h1>
        <div v-if="config" class="lead"><code>{{ config.config_path }}</code></div>
      </div>
    </header>
    <fieldset class="setup-body" :disabled="saving">
      <div v-if="loading" class="loading" role="status" aria-label="Carregando configuração"><span class="spin" /></div>
      <div v-if="loadError" class="setup-stack">
        <p class="err-msg" role="alert">{{ loadError }}</p>
        <button type="button" class="btn" @click="load">Tentar de novo</button>
      </div>
      <template v-if="draft && config">
        <div v-for="field in fields" :key="field.key" class="fld" :data-field="field.key"
          :data-error="fieldIssue?.field === field.key ? fieldIssue.message : undefined"
          @input="clearIssue(field.key)">
          <label :for="`setup-${field.key}`">{{ field.label }}</label>
          <div class="setup-input-actions">
            <input v-if="fromEnv(field.key)" :id="`setup-${field.key}`" :value="config.effective[field.key].value"
              :type="field.type" disabled :aria-describedby="`setup-${field.key}-env`" />
            <input v-else :id="`setup-${field.key}`" v-model="draft[field.key]" :type="field.type" autocomplete="off" spellcheck="false" />
            <template v-if="field.key === 'token' && !fromEnv(field.key)">
              <button type="button" class="btn" @click="generateToken">Gerar</button>
              <button type="button" class="btn"
                :disabled="!draft.token || draft.token === masked" @click="copyToken">Copiar</button>
            </template>
          </div>
          <div v-if="fromEnv(field.key)" :id="`setup-${field.key}-env`" class="hint">
            Valor em uso, definido pela variável <code>{{ field.env }}</code>. Para editar aqui, remova a variável e reinicie o deployer.
          </div>
        </div>
        <div class="fld setup-stack" role="group" aria-label="Pastas extras do PATH">
          <span class="lbl">Pastas extras do PATH</span>
          <div v-for="(_, index) in draft.extra_path" :key="index" :data-field="`extra_path.${index}`"
            :data-error="fieldIssue?.field === `extra_path.${index}` ? fieldIssue.message : undefined">
            <div class="setup-input-actions">
              <input v-model="draft.extra_path[index]" type="text" spellcheck="false" :aria-label="`Pasta ${index + 1}`"
                @input="clearIssue(`extra_path.${index}`)" />
              <button type="button" class="btn" :aria-label="`Remover pasta ${index + 1}`"
                @click="draft.extra_path.splice(index, 1); clearIssue()">Remover</button>
            </div>
          </div>
          <div><button type="button" class="btn" @click="draft.extra_path.push('')">Adicionar pasta</button></div>
        </div>
        <div class="fld setup-stack" role="group" aria-label="Proxies confiáveis" aria-describedby="setup-trusted_proxies-hint">
          <span class="lbl">Proxies confiáveis</span>
          <template v-if="fromEnv('trusted_proxies')">
            <input id="setup-trusted_proxies" :value="config.effective.trusted_proxies.value.join(', ')" type="text"
              disabled aria-label="Proxies confiáveis" aria-describedby="setup-trusted_proxies-env" />
            <div id="setup-trusted_proxies-env" class="hint">
              Valor em uso, definido pela variável <code>DEPLOYER_TRUSTED_PROXIES</code>. Para editar aqui, remova a variável e reinicie o deployer.
            </div>
          </template>
          <template v-else>
            <div v-for="(_, index) in draft.trusted_proxies" :key="index" :data-field="`trusted_proxies.${index}`"
              :data-error="fieldIssue?.field === `trusted_proxies.${index}` ? fieldIssue.message : undefined">
              <div class="setup-input-actions">
                <input v-model="draft.trusted_proxies[index]" type="text" spellcheck="false" autocomplete="off"
                  placeholder="127.0.0.1 ou 10.0.0.0/8" :aria-label="`Proxy ${index + 1}`"
                  @input="clearIssue(`trusted_proxies.${index}`)" />
                <button type="button" class="btn" :aria-label="`Remover proxy ${index + 1}`"
                  @click="draft.trusted_proxies.splice(index, 1); clearIssue()">Remover</button>
              </div>
            </div>
            <div><button type="button" class="btn" @click="draft.trusted_proxies.push('')">Adicionar proxy</button></div>
          </template>
          <div id="setup-trusted_proxies-hint" class="hint">
            IPs ou faixas CIDR do proxy reverso (nginx, IIS, Caddy) na frente do deployer. Só de quem está nesta lista o
            cabeçalho <code>X-Forwarded-For</code> vale para identificar o IP de quem tenta entrar. Deixe vazio se o
            deployer recebe as conexões direto.
          </div>
        </div>
        <p v-if="config.restart_needed" class="setup-warning" role="status">Reinicie o deployer para aplicar endereço, URL pública, token, PATH e proxies confiáveis.</p>
      </template>
      <p v-if="saveError" class="err-msg" role="alert">{{ saveError }}</p>
    </fieldset>
    <footer class="panel-foot setup-actions">
      <slot name="back" />
      <button v-if="wizard" type="button" class="btn" :disabled="saving" @click="$emit('skip')">Pular</button>
      <button type="submit" class="btn primary" :disabled="saving || !draft">
        {{ saving ? 'Salvando…' : wizard ? 'Salvar e continuar' : 'Salvar' }}
      </button>
    </footer>
  </form>
</template>

