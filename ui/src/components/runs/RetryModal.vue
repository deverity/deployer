<script setup lang="ts">
// Executar de novo quando o pipeline exige comentario e a execucao original nao tem: pede o comentario.
// Branch e variaveis continuam os da execucao original (o servidor revalida).
import { ref } from 'vue';
import { useRouter } from 'vue-router';
import { api } from '@/api/client';
import type { RetryInput, Run } from '@/api/types';
import { issue } from '@/lib/fieldIssues';
import ModalDialog from '@/components/ui/ModalDialog.vue';

const props = defineProps<{ run: Run; pipelineName: string }>();
const emit = defineEmits<{ close: [] }>();
const router = useRouter();
const comment = ref('');

async function retry() {
  const message = comment.value.trim();
  if (!message) return issue('comment', 'Informe um comentário.');
  if (/\p{Cc}/u.test(comment.value.replace(/\r\n/g, '\n').replace(/[\n\t]/g, ''))) return issue('comment', 'O comentário contém um caractere inválido.');
  if ([...message].length > 500) return issue('comment', 'Use até 500 caracteres.');
  const body: RetryInput = { comment: message };
  const created = await api<Run>('POST', `/api/runs/${props.run.id}/retry`, body);
  await router.push(`/runs/${created.id}`);
}
</script>

<template>
  <ModalDialog :title="`Executar ${pipelineName} novamente`" subtitle="Este pipeline exige comentário" submit="Executar" :save="retry" @close="emit('close')">
    <div class="fld" data-field="comment">
      <label for="retry-comment">Comentário <span class="req-mark" aria-hidden="true" style="color: var(--err)">*</span></label>
      <textarea
        id="retry-comment" v-model="comment" rows="3" maxlength="500" required placeholder="Ex.: repetir depois de corrigir o servidor"
        aria-describedby="retry-comment-count"
      />
      <div id="retry-comment-count" class="hint" style="text-align: right">{{ comment.length }}/500</div>
      <div class="hint">Branch e variáveis são os da execução #{{ run.number }}.</div>
    </div>
  </ModalDialog>
</template>
