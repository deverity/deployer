// Tema claro/escuro e preferencias simples guardadas no navegador.
import { ref } from 'vue';

const THEME_KEY = 'deployer-theme';
export type Theme = 'light' | 'dark';

export const theme = ref<Theme>(document.documentElement.dataset.theme === 'dark' ? 'dark' : 'light');

export function toggleTheme() {
  theme.value = theme.value === 'dark' ? 'light' : 'dark';
  document.documentElement.dataset.theme = theme.value;
  try { localStorage.setItem(THEME_KEY, theme.value); } catch { /* ignora */ }
}

/** Preferencia booleana ('deployer-<k>' = '1'/'0'). */
export function pref(k: string, d: boolean): boolean {
  try {
    const v = localStorage.getItem('deployer-' + k);
    return v == null ? d : v === '1';
  } catch {
    return d;
  }
}
export function setPref(k: string, v: boolean) {
  try { localStorage.setItem('deployer-' + k, v ? '1' : '0'); } catch { /* ignora */ }
}

export async function copyText(text: string): Promise<boolean> {
  try {
    await navigator.clipboard.writeText(text);
    return true;
  } catch {
    const ta = document.createElement('textarea');
    ta.value = text;
    ta.style.position = 'fixed';
    ta.style.opacity = '0';
    document.body.appendChild(ta);
    ta.select();
    let ok = false;
    try { ok = document.execCommand('copy'); } catch { ok = false; }
    ta.remove();
    return ok;
  }
}
