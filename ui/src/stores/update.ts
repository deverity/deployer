// Atualização do próprio deployer: estado compartilhado entre a barra lateral (ponto de "atualização disponível")
// e a aba Máquina > Atualizações, mais o acompanhamento da instalação até o processo novo subir.
// A barra busca uma vez quando um admin entra; verificar, salvar a origem e instalar atualizam o mesmo estado.
// Só consulta em intervalo enquanto acompanha uma instalação ou volta.
import { defineStore } from 'pinia';
import { computed, ref } from 'vue';
import { ApiError, errMsg, updateApi } from '@/api/client';
import type { UpdateInfo, UpdateJob, UpdateSettingsInput } from '@/api/types';
import { toast } from '@/lib/toast';

/** "0.3.0" ou "v0.3.0" -> "v0.3.0" */
export const vtag = (v: string) => (/^v/i.test(v) ? v : `v${v}`);

const bare = (v: string) => v.trim().replace(/^v/i, '');
export const sameVersion = (a: string, b: string) => bare(a) === bare(b);

/** Compara x.y.z numericamente (sufixo de pré-release é ignorado). 0 quando não dá para comparar. */
export function compareVersions(a: string, b: string): number {
  const parse = (v: string) => /^(\d+)\.(\d+)\.(\d+)/.exec(bare(v))?.slice(1).map(Number);
  const x = parse(a);
  const y = parse(b);
  if (!x || !y) return 0;
  for (let i = 0; i < 3; i++) {
    const d = (x[i] ?? 0) - (y[i] ?? 0);
    if (d) return d < 0 ? -1 : 1;
  }
  return 0;
}

const POLL_MS = 1000;
/** Quanto esperar o servidor voltar do reinício antes de avisar. */
export const RESTART_LIMIT_MS = 3 * 60_000;
/** Aviso de sucesso guardado para depois de recarregar a página (a interface nova vem no binário novo). */
const doneKey = 'deployer.updateDone';
/** Respostas que o servidor dá enquanto reinicia (0 = sem conexão; 502/503/504 = proxy na frente). */
const DOWN = new Set([0, 502, 503, 504]);

/** Instalação ou volta sendo acompanhada até o processo novo responder. */
interface Tracking {
  /** process_started_at do processo que vai ser trocado. */
  baseline: string;
  target: string;
  kind: UpdateJob['kind'];
  /** Desde quando o servidor está reiniciando ou sem responder (conta para o limite de 3 min). */
  waitSince: number | null;
  /** Já viu sinal de reinício (fase restarting, job sumiu ou servidor fora do ar). */
  sawRestart: boolean;
}

function isInfo(x: unknown): x is UpdateInfo {
  const o = x as UpdateInfo | null;
  return !!o && typeof o === 'object' && typeof o.process_started_at === 'string' && typeof o.current === 'string'
    && Array.isArray(o.history) && Array.isArray(o.releases) && Array.isArray(o.blockers);
}

export const useUpdateStore = defineStore('update', () => {
  const info = ref<UpdateInfo | null>(null);
  const available = computed(() => !!info.value?.update_available);
  /** Acompanhando uma instalação/volta (consulta a cada segundo). */
  const watching = ref(false);
  /** O servidor não respondeu na última consulta do acompanhamento (normal durante o reinício). */
  const unreachable = ref(false);
  /** Erro inesperado na última consulta (o acompanhamento continua tentando). */
  const pollError = ref('');
  /** Passou do limite sem o processo novo responder; o acompanhamento parou. */
  const timedOut = ref(false);
  /** O processo novo subiu numa versão diferente da pedida (volta automática). */
  const failure = ref<{ title: string; detail: string } | null>(null);
  /** A versão nova está no ar e a página vai recarregar. */
  const reloading = ref(false);
  /** Destino do acompanhamento atual (para os textos do painel). */
  const target = ref<{ version: string; kind: UpdateJob['kind'] } | null>(null);

  let tracking: Tracking | null = null;
  let timer: ReturnType<typeof setTimeout> | undefined;
  let loadP: Promise<UpdateInfo> | null = null;
  let gen = 0;

  function set(i: UpdateInfo) {
    info.value = i;
  }

  /** GET /api/update. Chamadas simultâneas reaproveitam a mesma requisição. */
  function load(): Promise<UpdateInfo> {
    if (loadP) return loadP;
    const g = gen;
    const p = updateApi.get().then(i => {
      if (g === gen) {
        set(i);
        announceDone(i);
      }
      return i;
    });
    loadP = p;
    const done = () => { if (loadP === p) loadP = null; };
    p.then(done, done);
    return p;
  }

  async function check() {
    const i = await updateApi.check();
    set(i);
    return i;
  }

  async function saveSettings(body: UpdateSettingsInput) {
    const i = await updateApi.saveSettings(body);
    set(i);
    return i;
  }

  async function install(version: string) {
    const before = info.value?.process_started_at ?? '';
    const res = await updateApi.install(version);
    set(res);
    // a resposta 202 vem do processo que vai ser trocado: o process_started_at dela é a referência mais segura
    track(res.process_started_at || before, res.job?.version ?? version, 'install');
  }

  async function rollback(restoreDb: boolean) {
    const before = info.value;
    const res = await updateApi.rollback(restoreDb);
    set(res);
    track(res.process_started_at || before?.process_started_at || '',
      res.job?.version ?? before?.previous?.version ?? '', 'rollback');
  }

  /** Acompanha um job que já estava em andamento (ex.: a página abriu no meio da instalação). */
  function follow() {
    const i = info.value;
    if (tracking || !i?.job || i.job.phase === 'failed') return;
    track(i.process_started_at, i.job.version, i.job.kind);
  }

  /** Depois de passar do limite: espera mais 3 minutos. */
  function keepWaiting() {
    const t = tracking;
    if (!t || !timedOut.value) return;
    timedOut.value = false;
    t.waitSince = Date.now();
    watching.value = true;
    schedule(t);
  }

  function dismissFailure() {
    failure.value = null;
  }

  function track(baseline: string, version: string, kind: UpdateJob['kind']) {
    clearTimeout(timer);
    const t: Tracking = { baseline, target: version, kind, waitSince: null, sawRestart: false };
    tracking = t;
    target.value = { version, kind };
    watching.value = true;
    unreachable.value = false;
    pollError.value = '';
    timedOut.value = false;
    failure.value = null;
    schedule(t);
  }

  function schedule(t: Tracking) {
    clearTimeout(timer);
    timer = setTimeout(() => void tick(t), POLL_MS);
  }

  function stopTracking() {
    clearTimeout(timer);
    tracking = null;
    watching.value = false;
    unreachable.value = false;
    pollError.value = '';
  }

  async function tick(t: Tracking) {
    if (tracking !== t || timedOut.value) return;
    let next: unknown;
    let error: unknown;
    try {
      next = await updateApi.get();
    } catch (e) {
      error = e;
    }
    if (tracking !== t || timedOut.value) return;

    if (error === undefined && isInfo(next)) {
      unreachable.value = false;
      pollError.value = '';
      if (next.process_started_at !== t.baseline) {
        finish(next, t);
        return;
      }
      set(next);
      const job = next.job;
      if (job?.phase === 'failed') {
        // falhou antes de reiniciar: o painel mostra job.error e deixa tentar de novo
        stopTracking();
        return;
      }
      if (!job || job.phase === 'restarting') {
        // reiniciando (ou o job já saiu e o processo está para cair): espera o processo novo
        t.sawRestart = true;
        t.waitSince ??= Date.now();
      } else {
        t.waitSince = null;
      }
    } else {
      const status = error instanceof ApiError ? error.status : error === undefined ? -1 : 0;
      if (status === 401) {
        stopTracking();
        // Voltar com o banco restaurado pode apagar a sessão: carrega a interface do processo novo, que pede login.
        if (t.sawRestart) reloadPage('O deployer reiniciou. Entre de novo para continuar.');
        return;
      }
      if (t.sawRestart && (status === 404 || status === -1)) {
        // o processo novo responde, mas não tem esta rota (versão sem atualização pela interface): carrega a interface dele
        stopTracking();
        reloadPage('O deployer reiniciou. Recarregando a interface…');
        return;
      }
      if (status === 403) {
        stopTracking();
        pollError.value = errMsg(error);
        return;
      }
      const down = DOWN.has(status);
      if (down) t.sawRestart = true;
      t.waitSince ??= Date.now();
      unreachable.value = down;
      pollError.value = down ? '' : status === -1 ? 'Resposta inesperada do servidor.' : errMsg(error);
    }

    if (t.waitSince != null && Date.now() - t.waitSince > RESTART_LIMIT_MS) {
      timedOut.value = true;
      watching.value = false;
      return;
    }
    schedule(t);
  }

  /** O processo mudou: deu certo (recarrega a página) ou voltou sozinho para a versão anterior. */
  function finish(i: UpdateInfo, t: Tracking) {
    stopTracking();
    set(i);
    if (sameVersion(i.current, t.target)) {
      const msg = t.kind === 'rollback'
        ? `Deployer de volta na ${vtag(i.current)}.`
        : `Deployer atualizado para a ${vtag(i.current)}.`;
      reloadPage(msg, i.current);
      return;
    }
    const last = i.history[0];
    const auto = last?.kind === 'auto_rollback';
    const title = auto
      ? `A ${vtag(t.target)} não subiu e o deployer voltou sozinho para a ${vtag(i.current)}.`
      : `O deployer reiniciou na ${vtag(i.current)}, não na ${vtag(t.target)}.`;
    failure.value = { title, detail: (auto ? last?.message : null) ?? '' };
    toast(title, 'error');
  }

  function reloadPage(msg: string, version?: string) {
    reloading.value = true;
    if (version) {
      try { sessionStorage.setItem(doneKey, JSON.stringify({ version, msg })); } catch { /* sem o aviso depois de recarregar */ }
    }
    toast(msg);
    setTimeout(() => window.location.reload(), 1200);
  }

  /** Repete, depois de recarregar, o aviso de sucesso que a página anterior deu. */
  function announceDone(i: UpdateInfo) {
    let raw: string | null = null;
    try {
      raw = sessionStorage.getItem(doneKey);
      if (raw !== null) sessionStorage.removeItem(doneKey);
    } catch { return; }
    if (!raw) return;
    try {
      const done = JSON.parse(raw) as { version?: unknown; msg?: unknown };
      if (typeof done.version === 'string' && typeof done.msg === 'string' && sameVersion(done.version, i.current)) toast(done.msg);
    } catch { /* aviso inválido: ignora */ }
  }

  /** Saiu da sessão: esquece tudo e para o acompanhamento. */
  function reset() {
    gen++;
    stopTracking();
    loadP = null;
    info.value = null;
    timedOut.value = false;
    failure.value = null;
    reloading.value = false;
    target.value = null;
  }

  return {
    info, available, watching, unreachable, pollError, timedOut, failure, reloading, target,
    load, check, saveSettings, install, rollback, follow, keepWaiting, dismissFailure, reset,
  };
});
