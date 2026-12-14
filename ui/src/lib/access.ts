import type { Pipeline } from '@/api/types';
import { useSessionStore } from '@/stores/session';

/** Pipelines de servidores antigos não trazem `access`: membros podem executar. */
export function canRun(pipeline: Pipeline | null | undefined): boolean {
  if (!pipeline) return false;
  if (useSessionStore().isAdmin) return true;
  return pipeline.access !== 'view';
}

/** Pipelines de servidores antigos não trazem `access`: só admins podem gerenciar. */
export function canManage(pipeline: Pipeline | null | undefined): boolean {
  if (!pipeline) return false;
  return useSessionStore().isAdmin || pipeline.access === 'manage';
}
