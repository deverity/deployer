// Tempo real: uma conexao SSE (/api/events) e quem quiser ouvir se inscreve.
// Nas telas use o composable useServerEvents (cancela sozinho ao sair da tela).
import { onBeforeUnmount } from 'vue';
import type { ServerEvent } from '@/api/types';

/** Eventos do servidor + 'reconnected' (a conexao caiu e voltou: recarregue o que estiver na tela). */
export type ClientEvent = ServerEvent | { type: 'reconnected' };
type Handler = (ev: ClientEvent) => void;

const handlers = new Set<Handler>();
let es: EventSource | null = null;
let opened = false;

function emit(ev: ClientEvent) {
  for (const h of [...handlers]) {
    try { h(ev); } catch (e) { console.error(e); }
  }
}

export function startEvents() {
  stopEvents();
  es = new EventSource('/api/events'); // o cookie de sessao vai junto
  es.onmessage = m => {
    // 'resync': a conexao ficou para tras e perdeu eventos -> vale como reconexao e nao segue adiante.
    let ev: ServerEvent | { type: 'resync' };
    try { ev = JSON.parse(m.data); } catch { return; }
    if (ev.type === 'resync') { emit({ type: 'reconnected' }); return; }
    emit(ev);
  };
  es.onopen = () => {
    if (opened) emit({ type: 'reconnected' });
    opened = true;
  };
}

export function stopEvents() {
  es?.close();
  es = null;
  opened = false;
}

/** Inscreve fora de componente; devolve a funcao que cancela. */
export function onServerEvent(h: Handler): () => void {
  handlers.add(h);
  return () => handlers.delete(h);
}

/** Inscreve enquanto o componente estiver montado. */
export function useServerEvents(h: Handler) {
  const off = onServerEvent(h);
  onBeforeUnmount(off);
}
