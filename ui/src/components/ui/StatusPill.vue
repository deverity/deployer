<script setup lang="ts">
import type { Status } from '@/api/types';
import { STATUS_PT } from '@/lib/format';
// status null = pipeline sem execucoes
defineProps<{ status: Status | null | undefined; cls?: string; warn?: boolean }>();
</script>

<template>
  <span v-if="!status" class="pill none" :class="cls">Sem execuções</span>
  <span v-else-if="warn && status === 'success'" class="pill success warn" :class="cls" title="Terminou com sucesso, mas uma ou mais ações falharam com erro ignorado.">Sucesso com aviso</span>
  <span v-else class="pill" :class="[status, cls]"><span v-if="status === 'running'" class="spin" />{{ STATUS_PT[status] || status }}</span>
</template>
