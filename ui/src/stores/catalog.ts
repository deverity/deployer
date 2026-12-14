// Dados compartilhados entre telas e a barra lateral: projetos, pipelines e a ultima execucao de cada pipeline.
// As telas carregam o proprio detalhe (pipeline aberto, execucao, usuarios) e so leem/atualizam o que esta aqui.
import { defineStore } from 'pinia';
import { ref } from 'vue';
import { api } from '@/api/client';
import type { Id, Pipeline, Project, Run } from '@/api/types';
import { isFinal } from '@/lib/format';
import { onServerEvent } from '@/lib/realtime';

export const useCatalogStore = defineStore('catalog', () => {
  const projects = ref<Project[]>([]);
  const pipelines = ref<Pipeline[]>([]);
  /** pipeline_id -> execucao mais recente */
  const lastRun = ref<Record<Id, Run>>({});
  /** execucoes recentes de todos os pipelines visiveis (mais novas primeiro) */
  const recent = ref<Run[]>([]);
  const loaded = ref(false);
  /** Pipeline da tela aberta quando ela nao e a do pipeline (a RunView preenche): a barra lateral abre o projeto dele. */
  const currentPipelineId = ref<Id | null>(null);

  const projectOf = (id: Id) => projects.value.find(p => p.id === id);
  const pipeOf = (id: Id) => pipelines.value.find(p => p.id === id);
  const pipesOf = (projectId: Id) => pipelines.value.filter(p => p.project_id === projectId);

  async function loadProjects() { projects.value = (await api<Project[]>('GET', '/api/projects')) || []; }
  async function loadPipelines() { pipelines.value = (await api<Pipeline[]>('GET', '/api/pipelines')) || []; }

  /** Requisicao da base em andamento: o boot (varias telas) reaproveita a mesma, sem repetir os GETs. */
  let baseP: Promise<void> | null = null;

  /** Recarrega projetos e pipelines. Com uma carga em andamento, devolve a mesma promessa. */
  function refreshBase(): Promise<void> {
    if (baseP) return baseP;
    const p: Promise<void> = Promise.all([loadProjects(), loadPipelines()]).then(() => { loaded.value = true; });
    baseP = p;
    const done = () => { if (baseP === p) baseP = null; };
    p.then(done, done);
    return p;
  }

  /** Carrega a base se ainda nao veio; chamadas simultaneas nao disparam os GETs duas vezes. */
  function ensureBase(): Promise<void> {
    if (loaded.value) return Promise.resolve();
    return refreshBase();
  }

  /** Uma requisicao traz o run mais recente de cada pipeline visivel; outra, a lista recente. */
  /** Carga de lastRun/recent em andamento: telas que pedem ao mesmo tempo reaproveitam a mesma. */
  let lastP: Promise<void> | null = null;
  function loadLastRuns(): Promise<void> {
    if (lastP) return lastP;
    const p = fetchLastRuns();
    lastP = p;
    const done = () => { if (lastP === p) lastP = null; };
    p.then(done, done);
    return p;
  }

  async function fetchLastRuns() {
    const [latest, runs] = await Promise.all([
      api<Run[]>('GET', '/api/runs/latest'),
      api<Run[]>('GET', '/api/runs?limit=200'),
    ]);
    const m: Record<Id, Run> = {};
    for (const r of latest || []) if (!m[r.pipeline_id]) m[r.pipeline_id] = r;
    recent.value = runs || [];
    lastRun.value = m;
  }

  function reset() {
    projects.value = [];
    pipelines.value = [];
    lastRun.value = {};
    recent.value = [];
    loaded.value = false;
    baseP = null;
    currentPipelineId.value = null;
  }

  let finalTimer: ReturnType<typeof setTimeout> | undefined;
  const reloadRunsSoon = () => {
    clearTimeout(finalTimer);
    finalTimer = setTimeout(() => { loadLastRuns().catch(() => {}); }, 300);
  };

  // Mantem lastRun/recent em dia com os eventos (vale para todas as telas e a barra lateral).
  onServerEvent(ev => {
    if (!loaded.value) return;
    switch (ev.type) {
      case 'run_created': {
        const r = ev.run;
        const cur = lastRun.value[r.pipeline_id];
        if (!cur || r.id >= cur.id) lastRun.value[r.pipeline_id] = r;
        const i = recent.value.findIndex(x => x.id === r.id);
        if (i >= 0) recent.value[i] = { ...recent.value[i], ...r };
        else recent.value.unshift(r);
        // Execucao agendada: o servidor recalculou next_run_at, entao os pipelines ficaram desatualizados.
        if (r.trigger === 'schedule') loadPipelines().catch(() => {});
        break;
      }
      case 'run_status': {
        const lr = lastRun.value[ev.pipeline_id];
        if (lr && lr.id === ev.run_id) lr.status = ev.status;
        const rr = recent.value.find(x => x.id === ev.run_id);
        if (rr) rr.status = ev.status;
        if (!lr || isFinal(ev.status)) reloadRunsSoon(); // datas finais e duracao
        break;
      }
      case 'pipeline_changed':
        loadPipelines().then(loadLastRuns).catch(() => {});
        break;
      case 'reconnected':
        refreshBase().then(loadLastRuns).catch(() => {});
        break;
    }
  });

  return {
    projects, pipelines, lastRun, recent, loaded, currentPipelineId,
    projectOf, pipeOf, pipesOf,
    loadProjects, loadPipelines, refreshBase, ensureBase, loadLastRuns, reset,
  };
});
