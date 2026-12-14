<script setup lang="ts">
import { nextTick, onMounted, ref, watch } from 'vue';
import { api, ApiError, errMsg, getSetupCode, setSetupCode } from '@/api/client';
import type { User } from '@/api/types';
import { useSessionStore } from '@/stores/session';
import LogoMark from '@/components/ui/LogoMark.vue';
import ToolsPanel from '@/components/setup/ToolsPanel.vue';
import ServerPanel from '@/components/setup/ServerPanel.vue';
import ServicePanel from '@/components/setup/ServicePanel.vue';

const session = useSessionStore();
const steps = ['Código de instalação', 'Ferramentas', 'Servidor', 'Administrador', 'Concluir'];
const step = ref(0);
const verified = ref(false);
const code = ref(getSetupCode() ?? '');
const codeError = ref('');
const adminError = ref('');
const busy = ref(false);
const saving = ref(false);
const changingPath = ref(false);
const user = ref<User>();
const side = ref<HTMLElement>();

const fields = [
  { key: 'username', label: 'Usuário', type: 'text', autocomplete: 'username' },
  { key: 'name', label: 'Nome', type: 'text', autocomplete: 'name' },
  { key: 'password', label: 'Senha', type: 'password', autocomplete: 'new-password' },
  { key: 'confirm', label: 'Confirmar senha', type: 'password', autocomplete: 'new-password' },
] as const;
const admin = ref({ username: '', name: '', password: '', confirm: '' });

function focusStep() {
  side.value?.querySelector<HTMLElement>('[data-step-focus]')?.focus();
}

onMounted(focusStep);

watch(step, async () => {
  await nextTick();
  side.value?.scrollTo(0, 0);
  focusStep();
});

async function validateCode() {
  if (busy.value) return;
  const normalized = code.value.toUpperCase().replace(/[\s-]/g, '');
  if (!normalized) {
    codeError.value = 'Informe o código de instalação.';
    return;
  }
  codeError.value = '';
  busy.value = true;
  setSetupCode(normalized);
  try {
    await api('GET', '/api/setup/config');
    verified.value = true;
    step.value = 1;
  } catch (e) {
    setSetupCode(null);
    verified.value = false;
    codeError.value = e instanceof ApiError && e.status === 403 ? 'Código de instalação inválido.' : errMsg(e);
  } finally {
    busy.value = false;
  }
}

async function createAdmin() {
  if (busy.value) return;
  const username = admin.value.username.trim();
  const name = admin.value.name.trim();
  const { password, confirm } = admin.value;
  adminError.value = '';
  if (!username || !name || !password) {
    adminError.value = 'Informe usuário, nome e senha.';
    return;
  }
  if (password !== confirm) {
    adminError.value = 'As senhas não conferem.';
    return;
  }
  busy.value = true;
  try {
    user.value = await api<User>('POST', '/api/auth/setup', { username, name, password });
    admin.value.password = '';
    admin.value.confirm = '';
    step.value = 4;
  } catch (e) {
    if (e instanceof ApiError && e.status === 403 && e.field === 'setup_code') {
      setSetupCode(null);
      verified.value = false;
      codeError.value = 'Código de instalação inválido. Consulte o arquivo ou o log do deployer.';
      step.value = 0;
    } else {
      adminError.value = errMsg(e);
    }
  } finally {
    busy.value = false;
  }
}

function finish() {
  if (!user.value) return;
  setSetupCode(null);
  session.boot(user.value);
}
</script>

<template>
  <div class="auth setup-wizard">
    <div class="auth-brand">
      <div class="brand"><LogoMark />Deployer</div>
      <div class="auth-copy">
        <h2>Configure o Deployer</h2>
        <ol class="setup-steps">
          <li v-for="(label, index) in steps" :key="label" :aria-current="step === index ? 'step' : undefined">{{ label }}</li>
        </ol>
      </div>
    </div>

    <main ref="side" class="auth-side">
      <div class="setup-flow">
        <p class="setup-mobile-step hint">Etapa {{ step + 1 }} de {{ steps.length }} · {{ steps[step] }}</p>
        <form v-if="step === 0" class="card panel setup-form" novalidate @submit.prevent="validateCode">
          <header class="panel-head solo"><h1>Código de instalação</h1></header>
          <div class="setup-body">
            <p id="setup-code-help" class="hint">Está no arquivo <code>setup-code.txt</code> da pasta de dados e no log do deployer.</p>
            <div class="fld">
              <label for="setup-code">Código</label>
              <input id="setup-code" v-model="code" data-step-focus type="text" autocomplete="off" autocapitalize="characters"
                spellcheck="false" aria-describedby="setup-code-help" :disabled="busy" @input="codeError = ''" />
            </div>
            <p v-if="codeError" class="err-msg" role="alert">{{ codeError }}</p>
          </div>
          <footer class="panel-foot setup-actions">
            <button type="submit" class="btn primary" :disabled="busy"><span v-if="busy" class="spin" />Continuar</button>
          </footer>
        </form>

        <ToolsPanel v-if="verified" v-show="step === 1" v-model:changing-path="changingPath" wizard @continue="step = 2">
          <template #back><button type="button" class="btn" :disabled="changingPath" @click="step = 0">Voltar</button></template>
        </ToolsPanel>

        <ServerPanel v-if="step === 2" v-model:saving="saving" wizard @saved="step = 3" @skip="step = 3">
          <template #back><button type="button" class="btn" :disabled="saving" @click="step = 1">Voltar</button></template>
        </ServerPanel>

        <form v-if="step === 3" class="card panel setup-form" novalidate @submit.prevent="createAdmin">
          <header class="panel-head solo"><h1>Administrador</h1></header>
          <fieldset class="setup-body" :disabled="busy">
            <div v-for="field in fields" :key="field.key" class="fld">
              <label :for="`setup-admin-${field.key}`">{{ field.label }}</label>
              <input :id="`setup-admin-${field.key}`" v-model="admin[field.key]" :type="field.type" :autocomplete="field.autocomplete"
                :data-step-focus="field.key === 'username' ? '' : undefined" autocapitalize="none" spellcheck="false" @input="adminError = ''" />
              <p v-if="field.key === 'password'" class="hint">Pelo menos 8 caracteres.</p>
            </div>
            <p v-if="adminError" class="err-msg" role="alert">{{ adminError }}</p>
          </fieldset>
          <footer class="panel-foot setup-actions">
            <button type="button" class="btn" :disabled="busy" @click="step = 2">Voltar</button>
            <button type="submit" class="btn primary" :disabled="busy"><span v-if="busy" class="spin" />Criar administrador</button>
          </footer>
        </form>

        <template v-if="step === 4">
          <h1 class="setup-complete" tabindex="-1" data-step-focus>Concluir</h1>
          <ServicePanel>
            <button type="button" class="btn primary" @click="finish">Ir para o Deployer</button>
          </ServicePanel>
        </template>
      </div>
    </main>
  </div>
</template>

<style scoped>
.setup-wizard .auth-brand { padding: clamp(24px, 4vw, 52px); }
.setup-wizard .auth-copy { margin: auto 0; }
.setup-wizard .auth-side { min-width: 0; min-height: 0; overflow: auto; padding: clamp(16px, 3vw, 36px); }
.setup-flow { display: grid; gap: 12px; width: min(100%, 680px); min-width: 0; }
.setup-wizard .setup-form { display: block; max-width: none; }
.setup-wizard input[type=checkbox] { height: 16px; }
.setup-steps { display: grid; gap: 6px; margin: 24px 0 0; padding-left: 0; list-style-position: inside; }
.setup-steps li { padding: 8px 12px; color: rgba(255, 255, 255, .76); border-radius: var(--r); }
.setup-steps [aria-current] { color: #fff; background: rgba(255, 255, 255, .16); font-weight: 650; }
.setup-mobile-step { display: none; }
.setup-complete { margin: 0; font-size: 24px; }
@media (max-width: 820px) {
  .setup-wizard .auth-side { place-items: start center; }
  .setup-mobile-step { display: block; margin: 0; }
}
</style>

