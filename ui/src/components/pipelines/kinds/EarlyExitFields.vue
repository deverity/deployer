<script setup lang="ts">
// Campos da acao Encerrar execucao: so a mensagem opcional do log.
import type { Action } from '@/api/types';
import { type Validation } from '@/lib/fieldIssues';
defineProps<{ action: Action }>();
defineExpose({ validate: (): Validation => null });
</script>

<template>
  <div class="fld" data-field="script"><label>Mensagem no log (opcional)</label>
    <textarea v-model="action.script" spellcheck="false" rows="3" placeholder="Nada mudou desde o último deploy." />
    <div class="hint">Em <b>Ao executar</b>, termina a execução com <b>sucesso</b> e pula as ações seguintes; depois rodam os grupos de sucesso. Nos outros grupos, só pula as ações seguintes do mesmo grupo. Use com <b>Condições</b>, por exemplo <code>DEPLOYER_STATS_COMMITS</code> igual a <code>0</code>. Aceita <code>${VAR}</code>.</div></div>
</template>
