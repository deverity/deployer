<script setup lang="ts">
// Campos da acao Aprovacao: so a pergunta mostrada a quem vai aprovar.
import type { Action } from '@/api/types';
import { type Validation } from '@/lib/fieldIssues';
defineProps<{ action: Action }>();
defineExpose({ validate: (): Validation => null });
</script>

<template>
  <div class="fld" data-field="script"><label>Pergunta</label>
    <textarea v-model="action.script" spellcheck="false" rows="3" placeholder="Aprovar o deploy em produção?" />
    <div class="hint">O run fica <b>Aguardando aprovação</b> até alguém aprovar ou rejeitar. Se definir o <b>Tempo limite</b> da ação, o run é rejeitado automaticamente ao expirar.</div></div>
</template>
