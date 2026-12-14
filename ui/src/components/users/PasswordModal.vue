<script setup lang="ts">
import { onMounted, ref } from 'vue';
import { api, ApiError } from '@/api/client';
import { issue, type FieldIssue } from '@/lib/fieldIssues';
import { toast } from '@/lib/toast';
import ModalDialog from '@/components/ui/ModalDialog.vue';

const emit = defineEmits<{ close: [] }>();
const current = ref('');
const next = ref('');
const confirm = ref('');
const curEl = ref<HTMLInputElement>();

// ModalDialog foca so campos de texto; aqui o primeiro e de senha
onMounted(() => curEl.value?.focus());

async function save() {
  const errors: FieldIssue[] = [];
  if (!current.value) errors.push(issue('current', 'Informe a senha atual.'));
  if (!next.value) errors.push(issue('new', 'Informe a nova senha.'));
  else if ([...next.value].length < 8) errors.push(issue('new', 'Use pelo menos 8 caracteres.'));
  if (!confirm.value) errors.push(issue('confirm', 'Confirme a nova senha.'));
  else if (next.value !== confirm.value) errors.push(issue('confirm', 'As senhas não conferem.'));
  if (errors.length) return errors;
  try {
    await api('POST', '/api/auth/password', { current: current.value, new: next.value });
  } catch (e) {
    if (e instanceof ApiError && !e.field && e.status === 401 && /^senha atual inv[aá]lida[.!]?$/i.test(e.message)) {
      return issue('current', 'Senha atual inválida.');
    }
    throw e;
  }
  toast('Senha alterada. As outras sessões foram encerradas.');
}
</script>

<template>
  <ModalDialog title="Trocar senha" submit="Trocar senha" narrow :save="save" @close="emit('close')">
    <div class="fld" data-field="current"><label class="req">Senha atual <span class="req-mark" aria-hidden="true" style="color: var(--err)">*</span></label><input ref="curEl" v-model="current" type="password" name="current" autocomplete="current-password" /></div>
    <div class="fld" data-field="new"><label class="req">Nova senha <span class="req-mark" aria-hidden="true" style="color: var(--err)">*</span></label><input v-model="next" type="password" name="new" autocomplete="new-password" placeholder="Mínimo de 8 caracteres" /></div>
    <div class="fld" data-field="confirm"><label class="req">Confirmar nova senha <span class="req-mark" aria-hidden="true" style="color: var(--err)">*</span></label><input v-model="confirm" type="password" name="confirm" autocomplete="new-password" /></div>
  </ModalDialog>
</template>
