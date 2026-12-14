<script setup lang="ts">
import { ApiError } from '@/api/client';
import EmptyState from './EmptyState.vue';
// Estado de carregamento/erro de uma tela. Sem loading e sem erro, mostra o slot.
defineProps<{ loading: boolean; error?: unknown }>();
const is404 = (e: unknown) => e instanceof ApiError && e.status === 404;
const msg = (e: unknown) => (e instanceof Error ? e.message : String(e));
const shown = (e: unknown) => e instanceof ApiError && e.shown;
</script>

<template>
  <div v-if="error && !shown(error)" class="page">
    <div class="card panel">
      <EmptyState icon="alert" :title="is404(error) ? 'Não encontrado' : 'Algo deu errado'" :text="msg(error)">
        <a class="btn" href="#/">Voltar ao início</a>
      </EmptyState>
    </div>
  </div>
  <div v-else-if="loading || error" class="page"><div class="loading"><span class="spin" /></div></div>
  <slot v-else />
</template>
