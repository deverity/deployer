<script setup lang="ts">
// Login e primeiro acesso (criar administrador).
import { onMounted, ref } from 'vue';
import { api, errMsg } from '@/api/client';
import type { User } from '@/api/types';
import { useSessionStore } from '@/stores/session';
import AppIcon from '@/components/ui/AppIcon.vue';
import LogoMark from '@/components/ui/LogoMark.vue';

const props = defineProps<{ mode: 'login' | 'setup' }>();
const session = useSessionStore();

const userEl = ref<HTMLInputElement>();
const username = ref('');
const name = ref('');
const password = ref('');
const password2 = ref('');
const err = ref('');
const busy = ref(false);

onMounted(() => userEl.value?.focus());

async function submit() {
  err.value = '';
  const setup = props.mode === 'setup';
  const u = username.value.trim();
  if (!u || !password.value) { err.value = 'Informe usuário e senha.'; return; }
  let body: Record<string, string> = { username: u, password: password.value };
  if (setup) {
    const n = name.value.trim();
    if (!n) { err.value = 'Informe o nome.'; return; }
    if (password.value !== password2.value) { err.value = 'As senhas não conferem.'; return; }
    body = { username: u, name: n, password: password.value };
  }
  busy.value = true;
  try {
    session.boot(await api<User>('POST', setup ? '/api/auth/setup' : '/api/auth/login', body));
  } catch (e) {
    err.value = errMsg(e);
    busy.value = false;
  }
}
</script>

<template>
  <div class="auth">
    <div class="auth-brand">
      <div class="brand"><LogoMark />Deployer</div>
      <div class="auth-copy">
        <h2>Deploys sem drama, direto no seu servidor.</h2>
        <p>Pipelines com ações em blocos, logs ao vivo e avisos no Teams e no Telegram. Sem Docker, sem VM.</p>
        <div class="auth-feats">
          <div><AppIcon name="terminal" />Comandos de shell rodando no próprio host</div>
          <div><AppIcon name="activity" />Execução acompanhada linha a linha</div>
          <div><AppIcon name="shield" />Projetos com acesso por usuário</div>
        </div>
      </div>
    </div>
    <div class="auth-side">
      <form id="login-form" novalidate @submit.prevent="submit">
        <div><h1>{{ mode === 'setup' ? 'Bem-vindo' : 'Entrar' }}</h1></div>
        <p class="lead">{{ mode === 'setup' ? 'Primeiro acesso: crie a conta de administrador.' : 'Acesse com seu usuário e senha.' }}</p>
        <div class="fld"><label for="lg-user">Usuário</label><input id="lg-user" ref="userEl" v-model="username" type="text" autocomplete="username" autocapitalize="none" spellcheck="false" /></div>
        <div v-if="mode === 'setup'" class="fld"><label for="lg-name">Nome</label><input id="lg-name" v-model="name" type="text" autocomplete="name" /></div>
        <div class="fld">
          <label for="lg-pass">Senha</label>
          <input id="lg-pass" v-model="password" type="password" :autocomplete="mode === 'setup' ? 'new-password' : 'current-password'" />
          <div v-if="mode === 'setup'" class="hint">Pelo menos 8 caracteres.</div>
        </div>
        <div v-if="mode === 'setup'" class="fld"><label for="lg-pass2">Confirmar senha</label><input id="lg-pass2" v-model="password2" type="password" autocomplete="new-password" /></div>
        <div id="lg-err" class="err-msg">{{ err }}</div>
        <button class="btn primary" type="submit" :disabled="busy">
          <span v-if="busy" class="spin" />
          <template v-else>{{ mode === 'setup' ? 'Criar administrador' : 'Entrar' }}</template>
        </button>
      </form>
    </div>
  </div>
</template>
