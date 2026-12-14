import type { Pipeline, PipelineInput } from '@/api/types';

/** Corpo do PUT/POST de um pipeline a partir do que esta na tela, com todos os campos atuais.
 *  Use sempre este helper: assim mover/editar uma acao nao perde nenhum campo do pipeline. */
export function toPipelineInput(p: Pipeline, patch: Partial<PipelineInput> = {}): PipelineInput {
  return {
    project_id: p.project_id,
    name: p.name,
    branch: p.branch,
    trigger: p.trigger,
    workdir: p.workdir,
    env: p.env,
    actions: p.actions || [],
    on_failure: p.on_failure || [],
    on_success: p.on_success || [],
    on_recovery: p.on_recovery || [],
    on_cancel: p.on_cancel || [],
    on_waiting: p.on_waiting || [],
    on_suppressed: p.on_suppressed || [],
    site_url: p.site_url ?? '',
    disabled: !!p.disabled,
    require_comment: !!p.require_comment,
    skip_queued: !!p.skip_queued,
    schedule: p.schedule ?? '',
    timeout_secs: p.timeout_secs ?? 0,
    pause_after_failures: p.pause_after_failures ?? 0,
    ...patch,
  };
}
