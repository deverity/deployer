// Avisos no canto da tela. Mostrados pelo ToastHost (montado no App).
import { reactive } from 'vue';

export type ToastKind = 'ok' | 'error';
export interface Toast { id: number; msg: string; kind: ToastKind; leaving: boolean }

export const toasts = reactive<Toast[]>([]);
let seq = 0;

export function toast(msg: string, kind: ToastKind = 'ok') {
  const t: Toast = { id: ++seq, msg, kind, leaving: false };
  toasts.push(t);
  setTimeout(() => {
    const x = toasts.find(y => y.id === t.id);
    if (x) x.leaving = true;
    setTimeout(() => {
      const i = toasts.findIndex(y => y.id === t.id);
      if (i >= 0) toasts.splice(i, 1);
    }, 220);
  }, 4500);
}
