// Sessao: quem esta logado e qual tela mostrar (carregando, login, primeiro acesso, app).
import { defineStore } from 'pinia';
import { computed, ref } from 'vue';
import { api, errMsg, setSetupCode, setUnauthorizedHandler } from '@/api/client';
import type { AuthStatus, User } from '@/api/types';
import { startEvents, stopEvents } from '@/lib/realtime';
import { useCatalogStore } from './catalog';
import { useUpdateStore } from './update';

export type SessionMode = 'loading' | 'login' | 'setup' | 'app' | 'down';

export const useSessionStore = defineStore('session', () => {
  const mode = ref<SessionMode>('loading');
  const me = ref<User | null>(null);
  /** mensagem quando o servidor nao responde (mode = 'down') */
  const downMessage = ref('');
  const isAdmin = computed(() => me.value?.role === 'admin');

  async function init() {
    setUnauthorizedHandler(showLogin);
    try {
      const st = await api<AuthStatus>('GET', '/api/auth/status');
      if (!st.needs_setup) setSetupCode(null);
      if (st.needs_setup) showAuth('setup');
      else if (!st.user) showAuth('login');
      else boot(st.user);
    } catch (e) {
      downMessage.value = errMsg(e);
      mode.value = 'down';
    }
  }

  function stop() {
    stopEvents();
    useCatalogStore().reset();
    useUpdateStore().reset();
    me.value = null;
  }

  function showAuth(m: 'login' | 'setup') {
    stop();
    mode.value = m;
  }

  function showLogin() {
    showAuth('login');
  }

  /** Entrou (login, primeiro acesso ou sessao ja aberta). */
  function boot(user: User) {
    stop();
    me.value = user;
    mode.value = 'app';
    startEvents();
  }

  async function logout() {
    try { await api('POST', '/api/auth/logout'); } catch { /* sai de qualquer forma */ }
    showLogin();
  }

  return { mode, me, downMessage, isAdmin, init, boot, showLogin, logout };
});
