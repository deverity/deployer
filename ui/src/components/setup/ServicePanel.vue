<script setup lang="ts">
import { computed, onMounted, ref } from 'vue';
import { api, errMsg } from '@/api/client';
import type { ServiceInfo, SetupConfig } from '@/api/types';
import { highlight } from '@/lib/highlight';
import { copyText } from '@/lib/prefs';
import { toast } from '@/lib/toast';
import AppIcon from '@/components/ui/AppIcon.vue';

const service = ref<ServiceInfo>();
const restartNeeded = ref(false);
const serviceError = ref('');
const configError = ref('');
const loading = ref(false);
const isPs1 = computed(() => !!service.value?.filename.toLowerCase().endsWith('.ps1'));
const contentHtml = computed(() => highlight(service.value?.content ?? '', isPs1.value ? 'powershell' : 'ini'));

async function load() {
  loading.value = true;
  serviceError.value = '';
  configError.value = '';
  const [info, config] = await Promise.allSettled([
    api<ServiceInfo>('GET', '/api/setup/service'),
    api<SetupConfig>('GET', '/api/setup/config'),
  ]);
  if (info.status === 'fulfilled') service.value = info.value;
  else serviceError.value = errMsg(info.reason);
  if (config.status === 'fulfilled') restartNeeded.value = config.value.restart_needed;
  else configError.value = errMsg(config.reason);
  loading.value = false;
}

onMounted(load);

async function copyService() {
  if (!service.value) return;
  if (await copyText(service.value.content)) toast('Conteúdo do serviço copiado.');
  else toast('Não foi possível copiar o conteúdo.', 'error');
}

function download() {
  if (!service.value) return;
  const content = isPs1.value ? `\uFEFF${service.value.content}` : service.value.content;
  const url = URL.createObjectURL(new Blob([content], { type: 'text/plain;charset=utf-8' }));
  const link = document.createElement('a');
  link.href = url;
  link.download = service.value.filename;
  link.click();
  setTimeout(() => URL.revokeObjectURL(url), 1000);
}
</script>

<template>
  <section class="card panel">
    <header class="panel-head solo"><h1>Serviço</h1></header>
    <div class="setup-body">
      <div v-if="loading" class="loading" role="status" aria-label="Carregando serviço"><span class="spin" /></div>
      <p v-if="restartNeeded" class="setup-warning" role="status">Reinicie o deployer para aplicar endereço, segredos e PATH.</p>
      <div v-if="serviceError || configError" class="setup-stack">
        <p v-if="serviceError" class="err-msg" role="alert">Serviço: {{ serviceError }}</p>
        <p v-if="configError" class="err-msg" role="alert">Configuração: {{ configError }}</p>
        <div><button type="button" class="btn" :disabled="loading" @click="load">Tentar de novo</button></div>
      </div>
      <template v-if="service">
        <div class="setup-actions">
          <strong>{{ service.filename }}</strong>
          <button type="button" class="btn" @click="copyService"><AppIcon name="copy" />Copiar</button>
          <button type="button" class="btn" @click="download"><AppIcon name="download" />Baixar</button>
        </div>
        <pre class="setup-code code-view" tabindex="0" aria-label="Conteúdo do serviço" v-html="contentHtml" />
        <p class="setup-instructions">{{ service.instructions }}</p>
        <ul v-if="service.warnings.length" class="setup-warning">
          <li v-for="warning in service.warnings" :key="warning">{{ warning }}</li>
        </ul>
      </template>
    </div>
    <footer v-if="$slots.default" class="panel-foot setup-actions"><slot /></footer>
  </section>
</template>

