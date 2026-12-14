// Confirmacao no lugar do confirm() do navegador. Mostrada pelo ConfirmHost (montado no App).
import { shallowRef } from 'vue';

export interface ConfirmOptions {
  title: string;
  message: string;
  /** Texto do botao de confirmar (padrao "Confirmar"). */
  confirm?: string;
  /** Vermelho (acao destrutiva). Padrao true. */
  danger?: boolean;
}
export interface PendingConfirm extends Required<ConfirmOptions> { resolve: (ok: boolean) => void }

export const pendingConfirm = shallowRef<PendingConfirm | null>(null);

export function confirmDialog(o: ConfirmOptions): Promise<boolean> {
  pendingConfirm.value?.resolve(false);
  return new Promise(resolve => {
    pendingConfirm.value = {
      title: o.title,
      message: o.message,
      confirm: o.confirm ?? 'Confirmar',
      danger: o.danger ?? true,
      resolve: ok => { pendingConfirm.value = null; resolve(ok); },
    };
  });
}
