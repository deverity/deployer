<script setup lang="ts">
import { computed, onMounted, reactive, ref } from 'vue';
import { useRouter } from 'vue-router';
import { api, ApiError } from '@/api/client';
import type { Pipeline, Run, RunInput } from '@/api/types';
import { issue, type FieldIssue } from '@/lib/fieldIssues';
import { canManage, canRun } from '@/lib/access';
import { hasBranchPattern } from '@/lib/branch';
import ModalDialog from '@/components/ui/ModalDialog.vue';

const props = defineProps<{ pipeline: Pipeline }>();
const emit = defineEmits<{ close: [] }>();
const router = useRouter();
const requiresBranch = computed(() => hasBranchPattern(props.pipeline.branch));
const branch = ref('');
const recentBranches = ref<string[]>([]);
const comment = ref('');
// Quem gerencia troca qualquer variavel de texto nao secreta; membro so as marcadas "Pode ser alterada ao executar".
const manager = canManage(props.pipeline);
const overrides = reactive(props.pipeline.env
  .filter(v => !v.secret && (v.kind ?? 'text') === 'text' && !v.key.toUpperCase().startsWith('DEPLOYER_'))
  .filter(v => manager || v.editable)
  .map(({ key, value }) => ({ key, value, original: value, enabled: false })));

onMounted(async () => {
  if (!requiresBranch.value) return;
  try {
    const runs = await api<Run[]>('GET', `/api/runs?pipeline=${props.pipeline.id}&limit=50`);
    recentBranches.value = [...new Set(runs.flatMap(run => run.branch ? [run.branch] : []))];
    if (!branch.value) branch.value = recentBranches.value[0] ?? '';
  } catch {
    // As sugestões são opcionais. O branch pode ser digitado.
  }
});

/** Desmarcar volta ao valor do pipeline; digitar no campo ja marca a troca. */
function toggleOverride(v: (typeof overrides)[number], on: boolean) {
  v.enabled = on;
  if (!on) v.value = v.original;
}

async function run() {
  if (!canRun(props.pipeline)) return 'Você só pode visualizar este pipeline.';
  if (props.pipeline.disabled) return 'O pipeline está desligado.';
  const message = comment.value.trim();
  const errors: FieldIssue[] = [];
  const runBranch = branch.value.trim();
  if (requiresBranch.value && !runBranch) errors.push(issue('branch', 'Informe o branch.'));
  if (props.pipeline.require_comment && !message) errors.push(issue('comment', 'Informe um comentário.'));
  else if (/\p{Cc}/u.test(comment.value.replace(/\r\n/g, '\n').replace(/[\n\t]/g, ''))) errors.push(issue('comment', 'O comentário contém um caractere inválido.'));
  else if ([...message].length > 500) errors.push(issue('comment', 'Use até 500 caracteres.'));

  const enabled = overrides.flatMap((v, index) => v.enabled ? [{ v, index }] : []);
  const encoder = new TextEncoder();
  enabled.forEach(({ v, index }, position) => {
    if (position >= 20) errors.push(issue(`vars.${index}.value`, 'Use até 20 variáveis por execução.'));
    else if (encoder.encode(v.value).length > 4096) errors.push(issue(`vars.${index}.value`, 'Use até 4096 bytes.'));
    else if (/\p{Cc}/u.test(v.value.replace(/\t/g, ''))) errors.push(issue(`vars.${index}.value`, 'O valor contém um caractere inválido.'));
  });
  if (errors.length) return errors;
  const input: RunInput = {
    comment: message,
    vars: enabled.map(({ v: { key, value } }) => ({ key, value })),
  };
  if (requiresBranch.value) input.branch = runBranch;
  let result: Run;
  try {
    result = await api<Run>('POST', `/api/pipelines/${props.pipeline.id}/run`, input);
  } catch (e) {
    const match = e instanceof ApiError && e.field?.match(/^vars\.(\d+)\.(key|value)$/);
    if (e instanceof ApiError && match) {
      const row = enabled[Number(match[1])];
      if (row) return issue(`vars.${row.index}.${match[2]}`, e.message);
    }
    throw e;
  }
  await router.push(`/runs/${result.id}`);
}
</script>

<template>
  <ModalDialog :title="`Executar ${pipeline.name}`" subtitle="Execução com comentário e valores só desta vez" submit="Executar" :save="run" @close="emit('close')">
    <div v-if="requiresBranch" class="fld" data-field="branch">
      <label for="run-branch">Branch <span class="req-mark" aria-hidden="true" style="color: var(--err)">*</span></label>
      <input id="run-branch" v-model="branch" type="text" list="run-branches" autocomplete="off" style="font-family: var(--mono)" placeholder="release/1.2" />
      <datalist id="run-branches"><option v-for="b in recentBranches" :key="b" :value="b" /></datalist>
      <div class="hint">O pipeline aceita <code>{{ pipeline.branch }}</code>.</div>
    </div>
    <div class="fld" data-field="comment">
      <label for="run-comment">Comentário <span v-if="pipeline.require_comment" class="req-mark" aria-hidden="true" style="color: var(--err)">*</span><span v-else class="opt">(opcional)</span></label>
      <textarea
        id="run-comment" v-model="comment" rows="3" maxlength="500" placeholder="Ex.: correção do relatório de coletas"
        :required="pipeline.require_comment" aria-describedby="run-comment-count"
      />
      <div id="run-comment-count" class="hint" style="text-align: right">{{ comment.length }}/500</div>
    </div>
    <div v-if="overrides.length" class="fld" data-field="vars">
      <span class="lbl">Variáveis nesta execução</span>
      <div class="ovr">
        <div v-for="(variable, index) in overrides" :key="variable.key" class="ovr-row" :class="{ on: variable.enabled }">
          <label class="ovr-k" :data-field="`vars.${index}.key`">
            <input :checked="variable.enabled" type="checkbox" :aria-label="`Trocar o valor de ${variable.key}`" @change="toggleOverride(variable, ($event.target as HTMLInputElement).checked)" />
            <code>{{ variable.key }}</code>
          </label>
          <div :data-field="`vars.${index}.value`">
            <input v-model="variable.value" type="text" :aria-label="`Valor de ${variable.key}`" @input="variable.enabled = true" />
          </div>
        </div>
      </div>
      <div class="hint">Mude o valor para usar outro só nesta execução; desmarque para voltar ao do pipeline. Segredos não aparecem aqui.<template v-if="!manager"> Só aparecem as variáveis que o administrador marcou como alteráveis ao executar.</template></div>
    </div>
  </ModalDialog>
</template>

<style scoped>
.opt { font-weight: 400; color: var(--faint); margin-left: 4px; }
.ovr { border: 1px solid var(--border); border-radius: var(--r); overflow: hidden; }
.ovr-row { display: grid; grid-template-columns: minmax(0, 200px) minmax(0, 1fr); gap: 10px; align-items: center; padding: 8px 10px; border-top: 1px solid var(--border-2); }
.ovr-row:first-child { border-top: 0; }
.ovr-row.on { background: var(--accent-soft); }
.ovr-k { display: flex; align-items: center; gap: 9px; cursor: pointer; min-width: 0; }
.ovr-k input { width: 16px; height: 16px; accent-color: var(--accent); margin: 0; flex: none; }
.ovr-k code { font-size: 12.5px; overflow: hidden; text-overflow: ellipsis; }
.ovr-row:not(.on) input[type=text] { color: var(--muted); }
</style>
