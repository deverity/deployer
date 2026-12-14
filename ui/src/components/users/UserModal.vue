<script setup lang="ts">
import { ref } from 'vue';
import { api } from '@/api/client';
import { issue, type FieldIssue } from '@/lib/fieldIssues';
import type { Role, User, UserInput } from '@/api/types';
import { toast } from '@/lib/toast';
import { useSessionStore } from '@/stores/session';
import ModalDialog from '@/components/ui/ModalDialog.vue';
import SegControl from '@/components/ui/SegControl.vue';

const props = defineProps<{ user: User | null }>();
const emit = defineEmits<{ close: []; saved: [] }>();
const session = useSessionStore();

const name = ref(props.user?.name ?? '');
const username = ref(props.user?.username ?? '');
const role = ref<string>(props.user?.role === 'admin' ? 'admin' : 'member');
const password = ref('');
const active = ref(!props.user || props.user.active);

async function save() {
  const n = name.value.trim();
  const u = username.value.trim();
  const errors: FieldIssue[] = [];
  if (!n) errors.push(issue('name', 'Informe o nome.'));
  if (!u) errors.push(issue('username', 'Informe o usuário.'));
  else if (!/^[a-z0-9._-]{2,40}$/i.test(u)) errors.push(issue('username', 'Use de 2 a 40 letras, números, pontos, hífens ou sublinhados.'));
  if (!props.user && !password.value) errors.push(issue('password', 'Informe a senha.'));
  else if (password.value && [...password.value].length < 8) errors.push(issue('password', 'Use pelo menos 8 caracteres.'));
  if (errors.length) return errors;
  const input: UserInput = { username: u, name: n, role: role.value as Role, active: active.value, password: password.value || null };
  const saved = props.user
    ? await api<User>('PUT', `/api/users/${props.user.id}`, input)
    : await api<User>('POST', '/api/users', input);
  if (props.user && session.me && saved && saved.id === session.me.id) session.me = saved;
  toast(props.user ? 'Usuário salvo.' : 'Usuário criado.');
  emit('saved');
}
</script>

<template>
  <ModalDialog :title="user ? 'Editar usuário' : 'Novo usuário'" :save="save" @close="emit('close')">
    <div class="two">
      <div class="fld" data-field="name"><label class="req">Nome <span class="req-mark" aria-hidden="true" style="color: var(--err)">*</span></label><input v-model="name" type="text" name="name" autocomplete="off" placeholder="Maria Souza" /></div>
      <div class="fld" data-field="username"><label class="req">Usuário <span class="req-mark" aria-hidden="true" style="color: var(--err)">*</span></label><input v-model="username" type="text" name="username" autocomplete="off" autocapitalize="none" placeholder="maria" style="font-family: var(--mono)" /><div class="hint">É o login. Letras minúsculas, números, ponto, hífen e sublinhado.</div></div>
    </div>
    <div class="fld" data-field="role"><span class="lbl">Papel</span>
      <SegControl v-model="role" :options="[['member', 'Membro'], ['admin', 'Administrador']]" />
      <div class="hint">Membro vê e executa os pipelines dos projetos de que participa. Administrador gerencia tudo.</div></div>
    <div class="fld" data-field="password"><label :class="{ req: !user }">Senha <span v-if="!user" class="req-mark" aria-hidden="true" style="color: var(--err)">*</span></label><input v-model="password" type="password" name="password" autocomplete="new-password" :placeholder="user ? 'Deixe vazio para manter' : 'Mínimo de 8 caracteres'" /></div>
    <div class="fld" data-field="active">
      <label class="switch-row"><input v-model="active" type="checkbox" class="check" name="active" style="width: 16px; height: 16px; accent-color: var(--accent)" />
        <span class="txt"><b>Ativo</b><span>Usuário inativo não consegue entrar e perde as sessões abertas.</span></span>
      </label>
    </div>
  </ModalDialog>
</template>
