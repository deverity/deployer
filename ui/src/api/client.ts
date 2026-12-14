// Cliente HTTP da API. Sessao por cookie (same-origin); erros viram ApiError com a mensagem do servidor.
import { toast } from '@/lib/toast';
import type { UpdateInfo, UpdateSettingsInput } from './types';

export class ApiError extends Error {
  status: number;
  /** true quando o erro ja foi tratado (ex.: 401 abriu o login) e nao precisa de aviso. */
  shown: boolean;
  /** Campo do formulario que causou o erro (`field` da resposta), ex.: "schedule", "env.2.key". */
  field?: string;
  constructor(message: string, status = 0, shown = false, field?: string) {
    super(message);
    this.status = status;
    this.shown = shown;
    this.field = field;
  }
}

let onUnauthorized: () => void = () => {};
/** A sessao registra aqui o que fazer quando a API responde 401 (voltar ao login). */
export function setUnauthorizedHandler(fn: () => void) {
  onUnauthorized = fn;
}

type Method = 'GET' | 'POST' | 'PUT' | 'DELETE';

const setupCodeKey = 'deployer.setupCode';
let setupCode: string | null = null;
try { setupCode = sessionStorage.getItem(setupCodeKey); } catch { /* armazenamento indisponível */ }

export function getSetupCode() {
  return setupCode;
}

export function setSetupCode(code: string | null) {
  setupCode = code;
  try {
    if (code === null) sessionStorage.removeItem(setupCodeKey);
    else sessionStorage.setItem(setupCodeKey, code);
  } catch { /* o código continua disponível em memória */ }
}

function requestHeaders(path: string, json = false) {
  const headers = new Headers();
  if (json) headers.set('Content-Type', 'application/json');
  const endpoint = path.split(/[?#]/, 1)[0];
  if (setupCode && (endpoint === '/api/auth/setup' || endpoint?.startsWith('/api/setup/'))) {
    headers.set('X-Setup-Code', setupCode);
  }
  return headers;
}

export async function api<T = unknown>(method: Method, path: string, body?: unknown): Promise<T> {
  let res: Response;
  try {
    res = await fetch(path, {
      method,
      credentials: 'same-origin',
      headers: requestHeaders(path, body !== undefined),
      body: body !== undefined ? JSON.stringify(body) : undefined,
    });
  } catch {
    throw new ApiError('Falha de conexão com o servidor');
  }
  if (res.status === 401 && !path.startsWith('/api/auth/')) {
    onUnauthorized();
    throw new ApiError('Não autorizado', 401, true);
  }
  let data: unknown = null;
  if (res.status !== 204) {
    const txt = await res.text();
    if (txt) {
      try { data = JSON.parse(txt); } catch { data = txt; }
    }
  }
  if (!res.ok) {
    const obj = data && typeof data === 'object' ? (data as { error?: unknown; field?: unknown }) : null;
    const msg = obj && 'error' in obj ? String(obj.error) : `Erro ${res.status}`;
    const field = obj && typeof obj.field === 'string' && obj.field ? obj.field : undefined;
    throw new ApiError(msg, res.status, false, field);
  }
  return data as T;
}

/** Texto puro (ex.: diff). */
export async function apiText(path: string): Promise<string> {
  let res: Response;
  try {
    res = await fetch(path, { credentials: 'same-origin', headers: requestHeaders(path) });
  } catch {
    throw new ApiError('Falha de conexão com o servidor');
  }
  if (res.status === 401) { onUnauthorized(); throw new ApiError('Não autorizado', 401, true); }
  const txt = await res.text();
  if (!res.ok) {
    let msg = `Erro ${res.status}`;
    try { msg = JSON.parse(txt).error || msg; } catch { /* texto puro */ }
    throw new ApiError(msg, res.status);
  }
  return txt;
}

/** Mostra o erro num aviso, menos quando ele ja foi tratado (ex.: 401 abriu o login). */
export function toastApiError(e: unknown) {
  if (!(e instanceof ApiError && e.shown)) toast(errMsg(e), 'error');
}

/** Executa e mostra aviso em caso de erro; devolve undefined se falhar. */
export async function tryApi<T = unknown>(method: Method, path: string, body?: unknown): Promise<T | undefined> {
  try {
    return await api<T>(method, path, body);
  } catch (e) {
    toastApiError(e);
    return undefined;
  }
}

/** Mensagem para mostrar de um erro qualquer. */
export const errMsg = (e: unknown) => (e instanceof Error ? e.message : String(e));

/** Atualização do próprio deployer (só admin). install e rollback respondem 202 e o progresso vem em `job`. */
export const updateApi = {
  /** Estado guardado; não consulta o GitHub. */
  get: () => api<UpdateInfo>('GET', '/api/update'),
  /** Consulta o GitHub agora; falha vem em check_error (status 200). */
  check: () => api<UpdateInfo>('POST', '/api/update/check'),
  saveSettings: (body: UpdateSettingsInput) => api<UpdateInfo>('PUT', '/api/update/settings', body),
  install: (version: string) => api<UpdateInfo>('POST', '/api/update/install', { version }),
  rollback: (restoreDb: boolean) => api<UpdateInfo>('POST', '/api/update/rollback', { restore_db: restoreDb }),
};
