<script setup lang="ts">
// Destinos de envio do pipeline (SFTP, FTP e Copiar arquivos): o que cada um recebeu no ultimo envio e
// o "Enviar tudo na proxima" (esquece o registro; o proximo envio manda todos os arquivos).
import { ref } from 'vue';
import { api, toastApiError } from '@/api/client';
import type { DeployTarget } from '@/api/types';
import ModalDialog from '@/components/ui/ModalDialog.vue';
import AppIcon from '@/components/ui/AppIcon.vue';
import RelTime from '@/components/ui/RelTime.vue';
import { confirmDialog } from '@/lib/confirm';
import { toast } from '@/lib/toast';
import ActionNode from './ActionNode.vue';

const props = defineProps<{ pipelineId: number; targets: DeployTarget[]; admin: boolean }>();
const emit = defineEmits<{ close: []; changed: [] }>();
const list = ref<DeployTarget[]>(props.targets.slice());
const busy = ref<number | null>(null);
/** rotulo do chip por tipo de destino */
const KIND_LABEL: Record<DeployTarget['kind'], string> = { sftp: 'SFTP', ftp: 'FTP', copy: 'Copiar arquivos' };

async function forget(t: DeployTarget) {
  const ok = await confirmDialog({
    title: 'Enviar tudo na próxima?',
    message: `O deployer esquece o que já foi enviado para ${t.target}. O próximo envio de "${t.action_name}" manda todos os arquivos de novo. Use quando alguém mexeu direto no destino.`,
    confirm: 'Enviar tudo na próxima',
    danger: false,
  });
  if (!ok) return;
  busy.value = t.id;
  try {
    await api('DELETE', `/api/pipelines/${props.pipelineId}/targets/${t.id}`);
    list.value = list.value.filter(x => x.id !== t.id);
    toast('O próximo envio manda todos os arquivos.');
    emit('changed');
  } catch (error) {
    toastApiError(error);
  } finally {
    busy.value = null;
  }
}
</script>

<template>
  <ModalDialog
    title="Destinos" subtitle="O que cada destino já recebeu. Só o que mudou desde o último envio sobe de novo."
    wide hide-submit :save="() => undefined" @close="emit('close')"
  >
    <div v-if="!list.length" class="empty-box">
      <span>Nenhum envio registrado ainda. O primeiro envio de cada destino manda todos os arquivos; os seguintes, só o que mudou.</span>
    </div>
    <ul v-else class="tlist">
      <li v-for="t in list" :key="t.id" class="trow">
        <ActionNode :kind="t.kind" />
        <div class="tmain">
          <div class="thd"><b>{{ t.action_name }}</b><span class="chip">{{ KIND_LABEL[t.kind] || t.kind }}</span></div>
          <div class="tpath" :title="t.target">{{ t.target }}</div>
          <div class="tmeta">
            <span><AppIcon name="clock" cls="sm" />Enviado <RelTime :at="t.updated_at" /></span>
            <a v-if="t.run_id" :href="`#/runs/${t.run_id}`">execução #{{ t.run_number }}</a>
            <span v-if="t.commit_sha" class="chip mono"><AppIcon name="commit" />{{ t.commit_sha.slice(0, 7) }}</span>
            <span>{{ t.files }} {{ t.files === 1 ? 'arquivo' : 'arquivos' }}</span>
          </div>
        </div>
        <button v-if="admin" type="button" class="btn sm" :disabled="busy === t.id" title="Esquece o que foi enviado: o próximo envio manda todos os arquivos" @click="forget(t)">
          <AppIcon name="retry" cls="sm" />Enviar tudo na próxima
        </button>
      </li>
    </ul>
    <template #left><span class="kbd-hint">O destino não precisa de git: a comparação é feita aqui, arquivo por arquivo.</span></template>
  </ModalDialog>
</template>

<style scoped>
.tlist { list-style: none; margin: 0; padding: 0; border: 1px solid var(--border); border-radius: var(--r); }
.trow { display: flex; align-items: center; gap: 14px; padding: 14px 16px; }
.trow + .trow { border-top: 1px solid var(--border); }
.tmain { flex: 1; min-width: 0; display: flex; flex-direction: column; gap: 4px; }
.thd { display: flex; align-items: center; gap: 8px; font-size: 14px; }
.tpath { font-family: var(--mono); font-size: 12.5px; color: var(--muted); overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.tmeta { display: flex; align-items: center; flex-wrap: wrap; gap: 6px 14px; font-size: 12.5px; color: var(--muted); }
.tmeta > span { display: inline-flex; align-items: center; gap: 5px; }
.tmeta a { color: var(--accent-text); }
</style>
