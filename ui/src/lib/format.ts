// Textos e formatos usados nas telas (datas, duracoes, status).
import type { PipelineSkip, PushReason, Role, Run, Status, TriggerMode } from '@/api/types';

export const STATUS_PT: Record<Status, string> = {
  queued: 'Na fila', running: 'Executando', waiting: 'Aguardando aprovação', success: 'Sucesso', failed: 'Falhou', cancelled: 'Cancelado', skipped: 'Ignorado',
};
export const TRIGGER_PT: Record<TriggerMode, string> = { manual: 'Manual', on_push: 'Ao fazer push' };
export const RUN_TRIGGER_PT: Record<string, string> = { manual: 'Manual', push: 'Push', schedule: 'Agendado', retry: 'Nova tentativa' };
export const ROLE_PT: Record<Role, string> = { admin: 'Administrador', member: 'Membro' };
/** Por que um push nao disparou nada (aba Atividade do projeto). */
export const PUSH_REASON_PT: Record<PushReason, string> = {
  other_repo: 'repositório diferente do configurado no projeto',
  tag: 'push de tag não dispara pipelines',
  branch_deleted: 'o push apagou o branch',
  other_ref: 'a referência não é um branch',
  no_pipeline: 'nenhum pipeline com gatilho "Ao fazer push" para este branch',
  all_off: 'os pipelines deste branch estão desligados ou pausados',
  invalid_branch: 'o nome do branch tem caracteres não permitidos (só letras, números, ".", "_", "/" e "-")',
};
export const PIPELINE_SKIP_PT: Record<PipelineSkip, string> = { disabled: 'desligado', paused: 'pausado após falhas' };

export const isFinal = (s: Status) => s === 'success' || s === 'failed' || s === 'cancelled' || s === 'skipped';

/** Run que terminou bem, mas com erro ignorado em alguma ação ("Sucesso com aviso"). */
export const hasSuppressed = (r: Pick<Run, 'status' | 'steps'> | null | undefined) =>
  !!r && r.status === 'success' && (r.steps || []).some(s => s.suppressed);

const pad = (n: number) => String(n).padStart(2, '0');

/** 08/12/2026 17:37 */
export function fmtDate(s: string | null | undefined): string {
  if (!s) return '—';
  const d = new Date(s);
  if (isNaN(d.getTime())) return '—';
  return `${pad(d.getDate())}/${pad(d.getMonth() + 1)}/${d.getFullYear()} ${pad(d.getHours())}:${pad(d.getMinutes())}`;
}

/** 17:37:05 */
export function fmtTime(s: string | null | undefined): string {
  if (!s) return '';
  const d = new Date(s);
  return isNaN(d.getTime()) ? '' : `${pad(d.getHours())}:${pad(d.getMinutes())}:${pad(d.getSeconds())}`;
}

/** 4s, 2m 05s, 1h 3m */
export function fmtDur(ms: number | null | undefined): string {
  if (ms == null || isNaN(ms) || ms < 0) return '—';
  const t = Math.floor(ms / 1000);
  const h = Math.floor(t / 3600), m = Math.floor((t % 3600) / 60), s = t % 60;
  if (h > 0) return `${h}h ${m}m`;
  if (m > 0) return `${m}m ${pad(s)}s`;
  return `${s}s`;
}

/** agora, há 5 min, há 2 h, ontem, há 3 dias. `now` permite atualizar ao vivo (useNow). */
export function relTime(s: string | null | undefined, now = Date.now()): string {
  if (!s) return '';
  const diff = Math.floor((now - new Date(s).getTime()) / 1000);
  if (isNaN(diff)) return '';
  if (diff < 45) return 'agora';
  if (diff < 3600) return `há ${Math.max(1, Math.round(diff / 60))} min`;
  if (diff < 86400) return `há ${Math.round(diff / 3600)} h`;
  const d = Math.round(diff / 86400);
  return d === 1 ? 'ontem' : `há ${d} dias`;
}

/** Duracao em ms; enquanto roda conta ate `now`. null quando nao comecou. */
export function durOf(startedAt: string | null, finishedAt: string | null, status: Status, now = Date.now()): number | null {
  if (!startedAt) return null;
  const st = new Date(startedAt).getTime();
  if (finishedAt) return new Date(finishedAt).getTime() - st;
  if (status === 'running') return now - st;
  return null;
}

export const shortSha = (s: string | null | undefined) => (s ? s.slice(0, 7) : '');
