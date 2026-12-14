//! Executor de pipelines: roda as acoes em sequencia, no host, sem container.
//!
//! Contrato:
//! - `Runner::start` cria a execucao no banco (db.create_run), publica `Event::RunCreated` e roda em
//!   background (tokio::spawn). Devolve a Run criada imediatamente.
//! - Um pipeline roda uma execucao por vez: se ja houver uma rodando, a nova fica Queued e comeca
//!   quando a anterior terminar (fila por pipeline, em ordem).
//! - Acoes shell rodam em processo filho no diretorio da acao ou do pipeline. Notificacoes
//!   enviam HTTP pelo cliente compartilhado. Ambas recebem as variaveis do pipeline e DEPLOYER_*.
//! - Uma falha sem continue_on_error pula o restante do grupo. O resultado do grupo principal
//!   seleciona o hook, e o status final so e publicado depois dele.
//! - Grupos, nesta ordem: main; depois on_failure (main falhou) ou on_success (main ok); on_recovery
//!   ("Voltou ao normal") depois de on_success quando o run deu certo e o run terminado anterior do
//!   pipeline (cancelados nao contam) tinha falhado; on_suppressed ("Ao ignorar erro") uma vez, no
//!   fim, quando o run deu certo e alguma acao falhou com continue_on_error; on_cancel ("Ao
//!   cancelar") quando o run termina cancelado (inclusive aprovacao rejeitada), com um sinal de
//!   cancelamento novo: cancelar de novo interrompe so o on_cancel; on_waiting roda antes da
//!   primeira espera por aprovacao. Grupos que nao rodam ficam Skipped. DEPLOYER_STATUS: "running"
//!   no main, depois "success"/"failed"/"cancelled" conforme o grupo.
//! - Erro ignorado: acao que roda e falha com continue_on_error fica Failed com `suppressed`, ganha
//!   a linha "Erro ignorado: ..." no log e entra em DEPLOYER_SUPPRESSED_STEPS (nomes, na ordem).
//!   Cancelamento, aprovacao rejeitada e passo pulado nunca contam.
//! - O cancelamento interrompe a acao atual, pula os passos pendentes e termina a run como Cancelled.
//!   Run cancelado ainda na fila (nunca comecou) nao roda on_cancel.
//! - Por acao: `disabled` -> Skipped ("Acao desligada");
//!   `conditions` (todas ou qualquer uma, conforme `condition_mode`) ->
//!   Skipped com o motivo no log (conditions.rs); `retries` repete a falha (exit != 0 ou timeout;
//!   nunca o cancelamento) esperando `retry_interval_secs` (cancelavel), log "Tentativa 2 de 3".
//! - Aprovacao (ActionKind::Approval): passo e run ficam Waiting ate `Runner::approve` (POST
//!   /api/runs/{id}/approve), o cancelamento ou o `timeout_secs` (rejeita sozinho). Aprovado: passo
//!   Success e o run volta a Running. Rejeitado: passo Failed e o run termina Cancelled (roda
//!   on_cancel). Grava approved_by/approved_at no run.
//! - Encerrar execucao (ActionKind::EarlyExit): no grupo principal termina o run com sucesso, pula o
//!   resto do grupo e grava DEPLOYER_EXIT_STEP (o run nao vira base das Mudancas); em outro grupo
//!   encerra so aquele grupo.
//! - Tempo limite da execucao (Pipeline.timeout_secs, ver deadline.rs): conta o principal (com
//!   on_waiting) e os grupos de sucesso, pausa na espera por aprovacao e para antes de on_failure e
//!   on_cancel. Ao estourar interrompe a acao como o cancelamento, mas o passo e o run ficam Failed
//!   (run.timed_out, DEPLOYER_TIMED_OUT); estouro no principal roda on_failure sem limite.
//! - Variaveis entre acoes ($DEPLOYER_ENV_FILE) e valores do run (aba Valores): ver values.rs.
//! - Toda mudanca de status publica Event::RunStatus / Event::StepStatus e grava no banco.
//! - Mensagens do proprio deployer (ex.: "$ comando", "Timeout de 600s") vao no log com stream "sys".
//! - Changeset: a base e o HEAD do ultimo run com sucesso (DEPLOYER_PRE_COMMIT). Antes de cada passo,
//!   se o HEAD da pasta do pipeline mudou (ex.: depois do git fetch/reset), o changeset e recalculado,
//!   gravado no run, publicado como Event::RunChanges e exposto nas variaveis DEPLOYER_* dos passos
//!   seguintes. Pasta que nao e repositorio git: sem changeset, sem erro.
//!
//! Arquivos: `mod.rs` (fila, grupos, tentativas, aprovacao, status), `conditions.rs` (condicoes das
//! acoes), `deadline.rs` (tempo limite da execucao), `values.rs` ($DEPLOYER_ENV_FILE e aba Valores),
//! `persist.rs` (variaveis persistentes), `shell.rs` (processos), `notify.rs` (Teams/Telegram),
//! `connectors/` (SSH, SFTP, FTP, e-mail, webhook, Discord/Slack e o teste das integracoes).

mod conditions;
mod connectors;
mod deadline;
mod notify;
mod persist;
pub(crate) mod shell;
#[cfg(test)]
mod tests;
mod values;

use crate::infra::db::Db;
use crate::infra::events::{Event, Events};
use crate::infra::{Id, now};
use crate::integrations::Integration;
use crate::pipelines::store::PauseChange;
use crate::pipelines::{Action, ActionKind, Pipeline, StepGroup};
use crate::runs::changeset;
use crate::runs::{LogLine, Run, RunVar, Status};
use anyhow::Result;
use futures::task::noop_waker_ref;
use notify::Notification;
use std::collections::{HashMap, HashSet};
use std::future::{Future, pending};
use std::ops::Range;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::task::Context;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, BufReader};
use tokio::sync::{Mutex as AsyncMutex, Notify, oneshot};

#[derive(Clone)]
pub struct Runner {
    db: Db,
    events: Events,
    state: Arc<Mutex<State>>,
    public_url: String,
    http: reqwest::Client,
}

#[derive(Default)]
struct State {
    queues: HashMap<Id, Arc<AsyncMutex<()>>>,
    runs: HashMap<Id, ActiveRun>,
    /// O deployer esta trocando de versao (update/): execucoes novas sao recusadas.
    updating: bool,
}

struct ActiveRun {
    pipeline_id: Id,
    branch: String,
    step_count: usize,
    started: bool,
    cancelled: bool,
    final_status: Option<Status>,
    /// Sinal de cancelamento da fase atual (trocado por um novo ao entrar no on_cancel).
    cancel_signal: Arc<Notify>,
    pid: Option<u32>,
    /// Runs que nao vieram de push (manual, retry): o commit exibido acompanha o HEAD da pasta.
    follow_head: bool,
    /// Acao de aprovacao esperando decisao (`Runner::approve`).
    approval: Option<oneshot::Sender<Decision>>,
    /// Origem do run ("manual", "push", "schedule", "retry"): a fila esperta so pula push/schedule.
    trigger: String,
    /// O tempo limite da execucao estourou (ver deadline.rs); zerado por `stop_clock`/`begin_finalization`.
    /// O estouro tambem liga `cancelled`, para a acao parar pelo mesmo caminho do cancelamento.
    timed_out: bool,
    /// Relogio do tempo limite. None = sem limite ou ja parado (Em caso de falha e Ao cancelar nao contam).
    clock: Option<deadline::RunClock>,
}

/// Informacoes de quem/que disparou a execucao.
#[derive(Debug, Clone, Default)]
pub struct TriggerInfo {
    /// "manual", "push", "schedule" ou "retry".
    pub trigger: String,
    pub triggered_by: Option<String>,
    pub commit: Option<String>,
    pub commit_message: Option<String>,
    /// Branch real; None = branch do pipeline.
    pub branch: Option<String>,
    /// Comentario do modal Executar (ja validado pela API) -> DEPLOYER_RUN_COMMENT.
    pub comment: Option<String>,
    /// Variaveis so deste run (ja validadas pela API: existem no pipeline e nao sao secretas).
    pub vars: Vec<RunVar>,
}

/// true se o pipeline tem run que ainda nao comecou (esperando a vez na fila).
fn queued(state: &State, pipeline_id: Id) -> bool {
    state
        .runs
        .values()
        .any(|a| a.pipeline_id == pipeline_id && !a.started && !a.cancelled)
}

/// A fila esperta pode pular runs com esta origem (nunca manual nem retry).
fn skippable(trigger: &str) -> bool {
    matches!(trigger, "push" | "schedule")
}

enum GroupResult<'a> {
    Success,
    Failed(&'a str),
    /// Cancelado pelo usuario ou aprovacao rejeitada.
    Cancelled,
    /// Interrompido pelo tempo limite da execucao (nome do passo interrompido).
    TimedOut(&'a str),
}

/// Por que o run parou de rodar acoes.
enum Interruption {
    Cancelled,
    TimedOut,
}

/// Decisao de uma aprovacao manual.
struct Decision {
    approve: bool,
    by: String,
    comment: Option<String>,
}

/// Como terminou a espera de uma aprovacao.
enum Approval {
    Approved,
    /// Rejeitada por alguem ou pelo tempo limite: o run termina cancelado.
    Rejected,
    Cancelled,
}

/// Uma execucao em andamento (dentro de `execute`).
struct Exec<'p> {
    pipeline: &'p Pipeline,
    run_id: Id,
    steps: Vec<(StepGroup, &'p Action)>,
    /// Variáveis efetivas, incluindo DEPLOYER_* e as definidas pelas ações.
    env: HashMap<String, String>,
    configured: Vec<crate::runs::RunValue>,
    /// Variaveis definidas pelas acoes via $DEPLOYER_ENV_FILE, na ordem.
    action_vars: Vec<(String, String)>,
    /// Nomes das acoes com erro ignorado, na ordem (DEPLOYER_SUPPRESSED_STEPS).
    suppressed: Vec<String>,
    persistent: Vec<persist::PersistentVar>,
    secrets: HashSet<String>,
    integration_secrets: HashSet<String>,
    env_dir: values::EnvDir,
    /// O grupo tem passos com indices fixos; executa apenas na primeira aprovação do run.
    waiting_hook_ran: bool,
    /// Passo que fez o grupo principal falhar (o mesmo de DEPLOYER_FAILED_STEP); alimenta o anexo
    /// de log do Telegram.
    failed_step: Option<usize>,
    /// Em caso de falha ja comecou: um erro interno depois disso nao roda o grupo de novo.
    on_failure_started: bool,
}

impl Runner {
    pub fn new(db: Db, events: Events) -> Self {
        Self {
            db,
            events,
            state: Arc::default(),
            public_url: "http://localhost:8099".into(),
            http: reqwest::Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .expect("Falha ao criar cliente HTTP"),
        }
    }

    pub fn with_public_url(mut self, public_url: Option<String>) -> Self {
        if let Some(public_url) = public_url {
            self.public_url = public_url.trim_end_matches('/').to_owned();
        }
        self
    }

    pub async fn start(&self, pipeline: Pipeline, info: TriggerInfo) -> Result<Run> {
        let run = self.admit(pipeline, info, false)?;
        run.ok_or_else(|| anyhow::anyhow!("disparo automatico indisponivel"))
    }

    /// Dispara um push se o pipeline ainda aceita disparo automatico.
    pub(crate) async fn start_on_push(
        &self,
        pipeline: Pipeline,
        info: TriggerInfo,
    ) -> Result<Option<Run>> {
        self.admit(pipeline, info, false)
    }

    /// Como `start`, mas nao cria nada (None) se o pipeline ja tem run esperando a vez na fila.
    /// A conferencia e a entrada na fila acontecem sob o mesmo lock (usado pelo agendador).
    pub async fn start_unless_queued(
        &self,
        pipeline: Pipeline,
        info: TriggerInfo,
    ) -> Result<Option<Run>> {
        self.admit(pipeline, info, true)
    }

    fn admit(
        &self,
        pipeline: Pipeline,
        info: TriggerInfo,
        unless_queued: bool,
    ) -> Result<Option<Run>> {
        let mut state = self.state.lock().unwrap();
        if state.updating {
            anyhow::bail!("O deployer está trocando de versão; tente de novo em instantes");
        }
        if unless_queued && queued(&state, pipeline.id) {
            tracing::info!(pipeline_id = pipeline.id, "ja tem run na fila");
            return Ok(None);
        }
        // O termino tambem usa state, entao uma pausa nao pode entrar entre a consulta e a criacao.
        if skippable(&info.trigger) && !self.db.allows_automatic_run(pipeline.id)? {
            return Ok(None);
        }
        let branch = info
            .branch
            .clone()
            .unwrap_or_else(|| pipeline.branch.trim().to_owned());
        let run = self.db.create_run_on_branch(
            &pipeline,
            &branch,
            &info.trigger,
            info.triggered_by.as_deref(),
            info.commit.as_deref(),
            info.commit_message.as_deref(),
        )?;
        let mut run = run;
        let mut prepare = || -> Result<()> {
            if info.comment.is_some() || !info.vars.is_empty() {
                self.db
                    .set_run_request(run.id, info.comment.as_deref(), &info.vars)?;
                run.comment = info.comment.clone();
                run.run_vars = info.vars.clone();
            }
            // Fila esperta: decidido sob o mesmo lock de `state` que `cancel` usa; so runs que ainda
            // nao comecaram (started = false) e que vieram de push/agendamento do mesmo branch.
            if pipeline.skip_queued && skippable(&info.trigger) {
                let older: Vec<Id> = state
                    .runs
                    .iter()
                    .filter(|(_, a)| {
                        a.pipeline_id == pipeline.id
                            && a.branch == branch
                            && !a.started
                            && !a.cancelled
                            && skippable(&a.trigger)
                    })
                    .map(|(id, _)| *id)
                    .collect();
                for id in older {
                    self.drop_queued(
                        &mut state,
                        id,
                        Status::Skipped,
                        &format!("Pulado: o run #{} mais novo entrou na fila", run.number),
                    )?;
                }
            }
            Ok(())
        };
        if let Err(error) = prepare() {
            let message = format!("Falha ao registrar a execução: {error}");
            let log_result = self.step_log(run.id, 0, &[]).write("sys", &message);
            let steps_result = self.skip_steps(run.id, 0..run.steps.len());
            let status_result = self.run_status(run.id, pipeline.id, Status::Failed);
            tracing::error!(run_id = run.id, "{message}");
            for cleanup_error in [log_result, steps_result, status_result]
                .into_iter()
                .filter_map(Result::err)
            {
                tracing::error!(run_id = run.id, %cleanup_error, "Falha ao finalizar a execução");
            }
            return Err(error);
        }
        self.events.publish(Event::RunCreated { run: run.clone() });
        let cancel_signal = Arc::new(Notify::new());
        state.runs.insert(
            run.id,
            ActiveRun {
                pipeline_id: pipeline.id,
                branch,
                step_count: pipeline.all_steps().len(),
                started: false,
                cancelled: false,
                final_status: None,
                cancel_signal: cancel_signal.clone(),
                pid: None,
                follow_head: info.trigger != "push",
                approval: None,
                trigger: info.trigger.clone(),
                timed_out: false,
                clock: None,
            },
        );
        let queue = state.queues.entry(pipeline.id).or_default().clone();
        let mut acquire = Box::pin(tokio::task::unconstrained(queue.clone().lock_owned()));
        // Entra na fila antes do spawn, na mesma ordem de create_run.
        let ready = acquire
            .as_mut()
            .poll(&mut Context::from_waker(noop_waker_ref()));
        let runner = self.clone();
        let execution = run.clone();
        tokio::spawn(async move {
            let turn = match ready {
                std::task::Poll::Ready(guard) => Some(guard),
                std::task::Poll::Pending => tokio::select! {
                    _ = cancel_signal.notified() => None,
                    guard = acquire.as_mut() => Some(guard),
                },
            };
            drop(acquire);
            // `_turn` (a vez na fila) vive ate o fim do if, durante toda a execucao.
            if let Some(_turn) = turn
                && let Err(error) = runner.execute(&execution, &pipeline, &cancel_signal).await
            {
                runner.handle_error(execution.id, pipeline.id, error);
            }
            let mut state = runner.state.lock().unwrap();
            // A fila so pode ser removida quando nenhuma outra task a estiver usando.
            if Arc::strong_count(&queue) == 2 {
                state.queues.remove(&pipeline.id);
            }
            drop(queue);
        });
        Ok(Some(run))
    }

    /// Execucoes em andamento ou esperando a vez (inclui as paradas em aprovacao).
    pub(crate) fn active_runs(&self) -> usize {
        self.state.lock().unwrap().runs.len()
    }

    /// Recusa execucoes novas para trocar de versao. Err(quantas) se ainda ha execucoes ativas.
    pub(crate) fn pause_for_update(&self) -> Result<(), usize> {
        let mut state = self.state.lock().unwrap();
        if !state.runs.is_empty() {
            return Err(state.runs.len());
        }
        state.updating = true;
        Ok(())
    }

    /// A troca de versao falhou: volta a aceitar execucoes.
    pub(crate) fn resume_after_update(&self) {
        self.state.lock().unwrap().updating = false;
    }

    /// true se havia algo para cancelar.
    pub async fn cancel(&self, run_id: Id) -> Result<bool> {
        let mut state = self.state.lock().unwrap();
        let Some(active) = state.runs.get_mut(&run_id) else {
            return Ok(false);
        };
        if active
            .final_status
            .is_some_and(|status| status != Status::Cancelled)
        {
            return Ok(false);
        }
        active.cancelled = true;
        active.cancel_signal.notify_one();
        if !active.started {
            self.drop_queued(&mut state, run_id, Status::Cancelled, "Cancelado")?;
        }
        Ok(true)
    }

    /// Tira da fila um run que ainda nao comecou (chamar com o lock de `state`): acorda a task que
    /// espera a vez (ela sai sem executar), escreve o motivo no passo 0, marca os passos como skipped
    /// e grava o status final.
    fn drop_queued(
        &self,
        state: &mut State,
        run_id: Id,
        status: Status,
        message: &str,
    ) -> Result<()> {
        let Some(active) = state.runs.get_mut(&run_id) else {
            return Ok(());
        };
        active.cancelled = true;
        active.cancel_signal.notify_one();
        let (pipeline_id, step_count) = (active.pipeline_id, active.step_count);
        let log_result = if step_count > 0 {
            self.step_log(run_id, 0, &[]).write("sys", message)
        } else {
            Ok(())
        };
        let steps_result = self.skip_steps(run_id, 0..step_count);
        let status_result = self.run_status(run_id, pipeline_id, status);
        state.runs.remove(&run_id);
        log_result.and(steps_result).and(status_result)
    }

    /// true se o pipeline tem run esperando a vez na fila (o agendador nao dispara outro).
    #[cfg(test)]
    pub fn has_queued(&self, pipeline_id: Id) -> bool {
        queued(&self.state.lock().unwrap(), pipeline_id)
    }

    /// Aprova ou rejeita a acao de aprovacao que o run esta esperando. false = o run nao esta
    /// esperando aprovacao (terminou, nao chegou la ou esta sendo cancelado).
    pub async fn approve(
        &self,
        run_id: Id,
        approve: bool,
        by: &str,
        comment: Option<String>,
    ) -> Result<bool> {
        let mut state = self.state.lock().unwrap();
        let Some(active) = state.runs.get_mut(&run_id) else {
            return Ok(false);
        };
        if active.cancelled {
            return Ok(false);
        }
        let Some(sender) = active.approval.take() else {
            return Ok(false);
        };
        let decision = Decision {
            approve,
            by: by.to_owned(),
            comment,
        };
        if sender.send(decision).is_err() {
            return Ok(false);
        }
        // Ainda com o lock: o runner so segue (e publica o status) depois desta gravacao.
        self.db.set_run_approval(run_id, by, &now())?;
        Ok(true)
    }

    async fn execute(&self, run: &Run, pipeline: &Pipeline, signal: &Notify) -> Result<()> {
        let run_id = run.id;
        {
            let mut state = self.state.lock().unwrap();
            let Some(active) = state.runs.get_mut(&run_id) else {
                return Ok(());
            };
            self.run_status(run_id, pipeline.id, Status::Running)?;
            active.started = true;
            // O relogio do tempo limite comeca aqui: o tempo na fila nao conta.
            if let Some(secs) = pipeline.timeout_secs.filter(|secs| *secs > 0) {
                deadline::start_clock(self, active, run_id, secs);
            }
        }

        let global = self.db.global_env()?;
        let project = self
            .db
            .get_project(pipeline.project_id)?
            .map_or_else(Vec::new, |p| p.env);
        let pipeline_env = match self.db.get_pipeline(pipeline.id, false)? {
            Some(current) => values::refresh_persistent(&pipeline.env, &current.env),
            None => pipeline.env.clone(),
        };
        let env_dir = values::EnvDir::new(run_id)?;
        let mut configured =
            values::configured_values(&global, &project, &pipeline_env, &run.run_vars);
        let steps = pipeline.all_steps();
        if let Err((key, error)) =
            values::write_var_files(&env_dir, &global, &project, &pipeline_env, &mut configured)
        {
            let mensagem = format!("Falha ao preparar a variavel {key} (arquivo): {error}");
            if !steps.is_empty() {
                self.step_log(run_id, 0, &[]).write("sys", &mensagem)?;
            }
            self.skip_steps(run_id, 0..steps.len())?;
            tracing::error!(run_id, "{mensagem}");
            let mut state = self.state.lock().unwrap();
            self.finish(&mut state, run_id, pipeline.id, Status::Failed)?;
            return Ok(());
        }
        let env = self.make_action_env(pipeline, run, &configured);
        let mut exec = Exec {
            pipeline,
            run_id,
            steps,
            env,
            configured,
            action_vars: Vec::new(),
            suppressed: Vec::new(),
            persistent: values::effective_env(&global, &project, &pipeline_env)
                .into_iter()
                .filter(|(_, var)| var.persistent && var.kind.is_text())
                .filter_map(|(scope, var)| {
                    let scope = match scope {
                        "pipeline" => persist::PersistScope::Pipeline(pipeline.id),
                        "project" => persist::PersistScope::Project(pipeline.project_id),
                        _ => return None,
                    };
                    Some(persist::PersistentVar {
                        key: var.key.clone(),
                        scope,
                        secret: var.secret,
                        start_value: var.value.clone(),
                        new_value: None,
                        set_by_step: None,
                    })
                })
                .collect(),
            secrets: pipeline_env
                .iter()
                .chain(&project)
                .chain(&global)
                .filter(|var| var.secret && !var.value.is_empty())
                .map(|var| var.value.clone())
                .collect(),
            integration_secrets: HashSet::new(),
            env_dir,
            waiting_hook_ran: false,
            failed_step: None,
            on_failure_started: false,
        };
        let status = match self.run_groups(&mut exec, run, signal).await {
            Ok(status) => status,
            Err(error) => {
                // Erro interno (banco, disco cheio...) no meio do run: avisa por Em caso de falha e
                // devolve o erro; `handle_error` fecha os passos que sobraram e grava o status.
                self.recover(&mut exec, &error).await;
                self.save_values(&exec);
                return Err(error);
            }
        };
        self.persist_vars(&exec, status);
        exec.env
            .insert("DEPLOYER_STATUS".into(), status.as_str().into());
        let mut state = self.state.lock().unwrap();
        self.save_values(&exec);
        drop(exec);
        self.finish(&mut state, run_id, pipeline.id, status)
    }

    /// Os grupos do run, na ordem; devolve o status final.
    async fn run_groups(&self, exec: &mut Exec<'_>, run: &Run, signal: &Notify) -> Result<Status> {
        let pipeline = exec.pipeline;
        let run_id = exec.run_id;
        // Um passo pode gravar um valor antes da acao que usa a integracao.
        for (_, action) in &exec.steps {
            if !action.disabled
                && let Ok(Some(integration)) = self.action_integration(pipeline, action)?
            {
                exec.integration_secrets
                    .extend(integration.secrets.into_values());
            }
        }
        let main = pipeline.group_range(StepGroup::Main);
        let on_failure = pipeline.group_range(StepGroup::OnFailure);
        let on_success = pipeline.group_range(StepGroup::OnSuccess);
        let on_recovery = pipeline.group_range(StepGroup::OnRecovery);
        let on_cancel = pipeline.group_range(StepGroup::OnCancel);
        let on_waiting = pipeline.group_range(StepGroup::OnWaiting);
        let on_suppressed = pipeline.group_range(StepGroup::OnSuppressed);
        // Pipeline com coringa: a base e o ultimo sucesso do mesmo branch.
        let base_branch = if pipeline.has_branch_pattern() {
            run.branch.as_deref()
        } else {
            None
        };
        let pre_commit = self
            .db
            .last_success_head(pipeline.id, run_id, base_branch)?;
        self.db.set_run_pre_commit(run_id, pre_commit.as_deref())?;
        exec.env
            .insert("DEPLOYER_PRE_COMMIT".into(), pre_commit.unwrap_or_default());
        self.save_values(exec);
        let main_end = main.end;
        let main_result = self.run_group(exec, main, signal).await?;
        // Garante o changeset final mesmo sem hooks.
        self.refresh_changes(pipeline, run_id, &mut exec.env, main_end.checked_sub(1))
            .await?;
        let status = match main_result {
            GroupResult::Cancelled => Status::Cancelled,
            failure @ (GroupResult::Failed(_) | GroupResult::TimedOut(_)) => {
                // Em caso de falha nunca e limitado: o relogio para aqui (tenha o principal falhado
                // por uma acao ou pelo proprio estouro) e o grupo usa o sinal devolvido.
                let signal = self.stop_clock(run_id);
                exec.env.insert("DEPLOYER_STATUS".into(), "failed".into());
                // TimedOut: DEPLOYER_FAILED_STEP ja foi gravada em time_out_step.
                if let GroupResult::Failed(name) = failure {
                    exec.env.insert("DEPLOYER_FAILED_STEP".into(), name.into());
                }
                self.skip_steps(run_id, on_success.start..on_recovery.end)?;
                exec.on_failure_started = true;
                match self.run_group(exec, on_failure, &signal).await? {
                    GroupResult::Cancelled => Status::Cancelled,
                    _ => Status::Failed,
                }
            }
            GroupResult::Success => {
                exec.env.insert("DEPLOYER_STATUS".into(), "success".into());
                self.skip_steps(run_id, on_failure)?;
                match self.run_group(exec, on_success, signal).await? {
                    GroupResult::Success => {
                        let previous = self.db.previous_finished_status(pipeline.id, run_id)?;
                        if previous == Some(Status::Failed) {
                            match self.run_group(exec, on_recovery, signal).await? {
                                GroupResult::Success => Status::Success,
                                GroupResult::Failed(_) | GroupResult::TimedOut(_) => Status::Failed,
                                GroupResult::Cancelled => Status::Cancelled,
                            }
                        } else {
                            self.skip_steps(run_id, on_recovery)?;
                            Status::Success
                        }
                    }
                    // Estouro num grupo de sucesso: o run falha sem rodar Em caso de falha.
                    GroupResult::Failed(_) | GroupResult::TimedOut(_) => Status::Failed,
                    GroupResult::Cancelled => Status::Cancelled,
                }
            }
        };

        // Ao ignorar erro: so com o run ok e algum erro ignorado antes; roda uma unica vez.
        let status = if status == Status::Success && !exec.suppressed.is_empty() {
            exec.env.insert("DEPLOYER_STATUS".into(), "success".into());
            match self.run_group(exec, on_suppressed, signal).await? {
                GroupResult::Success => Status::Success,
                GroupResult::Failed(_) | GroupResult::TimedOut(_) => Status::Failed,
                GroupResult::Cancelled => Status::Cancelled,
            }
        } else {
            self.skip_steps(run_id, on_suppressed)?;
            status
        };

        let (status, cancel_signal) = self.begin_finalization(run_id, status);
        self.skip_queued(run_id, 0..on_cancel.start)?;
        match cancel_signal {
            Some(cancel_signal) => {
                exec.env
                    .insert("DEPLOYER_STATUS".into(), "cancelled".into());
                self.run_group(exec, on_cancel, &cancel_signal).await?;
            }
            None => self.skip_steps(run_id, on_cancel)?,
        }
        self.skip_queued(run_id, on_waiting)?;
        Ok(status)
    }

    /// Depois de um erro interno: o passo que rodava falha com o motivo no log e, se o run nao foi
    /// cancelado e Em caso de falha ainda nao comecou, o grupo roda (melhor esforco: um erro nele so
    /// vai para o log do servidor, sem tentar de novo).
    async fn recover(&self, exec: &mut Exec<'_>, error: &anyhow::Error) {
        let run_id = exec.run_id;
        tracing::error!(run_id, %error, "Erro interno na execucao");
        let message = format!("Erro interno do deployer: {error}");
        let steps = match self.db.get_run(run_id) {
            Ok(Some(run)) => run.steps,
            _ => Vec::new(),
        };
        let secrets = step_secrets(&exec.secrets, None, None);
        let secrets: Vec<_> = secrets.iter().map(String::as_str).collect();
        for step in steps
            .iter()
            .filter(|step| matches!(step.status, Status::Running | Status::Waiting))
        {
            let result = self
                .step_log(run_id, step.index, &secrets)
                .write("sys", &message)
                .and_then(|()| self.step_status(run_id, step.index, Status::Failed, None));
            if let Err(error) = result {
                tracing::error!(run_id, step = step.index, %error, "Falha ao fechar o passo");
            }
            if exec
                .steps
                .get(step.index)
                .is_some_and(|(group, _)| *group == StepGroup::Main)
                && exec.failed_step.is_none()
            {
                exec.failed_step = Some(step.index);
                exec.env
                    .insert("DEPLOYER_FAILED_STEP".into(), step.name.clone());
            }
        }
        let cancelled = {
            let state = self.state.lock().unwrap();
            state.runs.get(&run_id).is_none_or(|active| {
                !active.timed_out
                    && (active.cancelled || active.final_status == Some(Status::Cancelled))
            })
        };
        if cancelled || exec.on_failure_started {
            return;
        }
        exec.on_failure_started = true;
        let main = exec.pipeline.group_range(StepGroup::Main);
        if let Err(error) = self.skip_queued(run_id, main) {
            tracing::error!(run_id, %error, "Falha ao pular os passos restantes");
        }
        let on_failure = exec.pipeline.group_range(StepGroup::OnFailure);
        if on_failure.is_empty() {
            return;
        }
        // Em caso de falha nunca e limitado (como na falha comum).
        let signal = self.stop_clock(run_id);
        exec.env.insert("DEPLOYER_STATUS".into(), "failed".into());
        if let Err(error) = self.run_group(exec, on_failure, &signal).await {
            tracing::error!(run_id, %error, "Em caso de falha nao terminou depois do erro interno");
        }
    }

    /// Decide o resultado sob o mesmo lock de cancel. Durante on_cancel, um segundo pedido
    /// pode interromper o grupo sem mudar o resultado ja decidido. O relogio do tempo limite para
    /// aqui (Ao cancelar nao e limitado).
    fn begin_finalization(&self, run_id: Id, status: Status) -> (Status, Option<Arc<Notify>>) {
        let mut state = self.state.lock().unwrap();
        let active = state
            .runs
            .get_mut(&run_id)
            .expect("run ativo durante a execucao");
        deadline::drop_clock(active);
        let timed_out = std::mem::take(&mut active.timed_out);
        if timed_out && status != Status::Cancelled {
            // Estouro num grupo de sucesso (ja marcado no passo) ou depois da ultima acao limitada:
            // o resultado calculado vale e o `cancelled` ligado pelo estouro nao vira cancelamento.
            active.cancelled = false;
            active.final_status = Some(status);
            return (status, None);
        }
        if active.cancelled || status == Status::Cancelled {
            active.final_status = Some(Status::Cancelled);
            active.cancelled = false;
            active.cancel_signal = Arc::new(Notify::new());
            (Status::Cancelled, Some(active.cancel_signal.clone()))
        } else {
            active.final_status = Some(status);
            (status, None)
        }
    }

    #[cfg(test)]
    fn action_env(&self, pipeline: &Pipeline, run: &Run) -> HashMap<String, String> {
        let configured = values::configured_values(&[], &[], &pipeline.env, &run.run_vars);
        self.make_action_env(pipeline, run, &configured)
    }

    fn make_action_env(
        &self,
        pipeline: &Pipeline,
        run: &Run,
        configured: &[crate::runs::RunValue],
    ) -> HashMap<String, String> {
        let mut env: HashMap<_, _> = configured
            .iter()
            .map(|var| (var.key.clone(), var.value.clone()))
            .collect();
        env.extend([
            ("DEPLOYER_PIPELINE".into(), pipeline.name.clone()),
            ("DEPLOYER_PIPELINE_ID".into(), run.pipeline_id.to_string()),
            ("DEPLOYER_RUN_ID".into(), run.id.to_string()),
            ("DEPLOYER_RUN_NUMBER".into(), run.number.to_string()),
            (
                "DEPLOYER_RUN_COMMENT".into(),
                run.comment.clone().unwrap_or_default(),
            ),
            (
                "DEPLOYER_SITE_URL".into(),
                pipeline.site_url.clone().unwrap_or_default(),
            ),
            (
                "DEPLOYER_BRANCH".into(),
                run.branch
                    .clone()
                    .unwrap_or_else(|| pipeline.branch.clone()),
            ),
            ("DEPLOYER_TRIGGER".into(), run.trigger.clone()),
            (
                "DEPLOYER_TRIGGERED_BY".into(),
                run.triggered_by.clone().unwrap_or_default(),
            ),
            (
                "DEPLOYER_COMMIT".into(),
                run.commit.clone().unwrap_or_default(),
            ),
            (
                "DEPLOYER_COMMIT_MESSAGE".into(),
                run.commit_message.clone().unwrap_or_default(),
            ),
            ("DEPLOYER_STATUS".into(), "running".into()),
            ("DEPLOYER_FAILED_STEP".into(), String::new()),
            ("DEPLOYER_SUPPRESSED_STEPS".into(), String::new()),
            ("DEPLOYER_EXIT_STEP".into(), String::new()),
            ("DEPLOYER_TIMED_OUT".into(), String::new()),
            ("DEPLOYER_PRE_COMMIT".into(), String::new()),
            (
                "DEPLOYER_RUN_URL".into(),
                format!("{}/#/runs/{}", self.public_url, run.id),
            ),
        ]);
        Self::clear_changes_env(&mut env);
        env
    }

    fn clear_changes_env(env: &mut HashMap<String, String>) {
        env.insert("DEPLOYER_CHANGES_SUMMARY".into(), String::new());
        env.extend(
            changeset::env_vars(&Default::default())
                .into_iter()
                .map(|(key, _)| (key, String::new())),
        );
    }

    /// Recalcula o changeset se o HEAD da pasta do pipeline mudou desde a ultima vez.
    async fn refresh_changes(
        &self,
        pipeline: &Pipeline,
        run_id: Id,
        env: &mut HashMap<String, String>,
        step: Option<usize>,
    ) -> Result<()> {
        if pipeline.workdir.trim().is_empty() {
            return Ok(());
        }
        let dir = Path::new(&pipeline.workdir);
        let Some(head) = changeset::head(dir).await else {
            return Ok(());
        };
        if env.get("DEPLOYER_HEAD_COMMIT") == Some(&head) {
            return Ok(());
        }
        let base = env.get("DEPLOYER_PRE_COMMIT").cloned().unwrap_or_default();
        let changes = match changeset::compute(dir, Some(&base), &head).await {
            Ok(changes) => changes,
            Err(error) => {
                let message = format!("Falha ao calcular as mudanças da execução: {error}");
                tracing::warn!(run_id, "{message}");
                self.db.lock()?.execute(
                    "UPDATE runs SET changes = NULL, head_commit = NULL WHERE id = ?1",
                    [run_id],
                )?;
                Self::clear_changes_env(env);
                self.events.publish(Event::RunChanges { run_id });
                if let Some(step) = step {
                    self.step_log(run_id, step, &[]).write("sys", &message)?;
                }
                return Ok(());
            }
        };
        let subject = changeset::subject(dir, &head).await;
        let follow_head = self
            .state
            .lock()
            .unwrap()
            .runs
            .get(&run_id)
            .is_some_and(|active| active.follow_head);
        self.db
            .set_run_changes(run_id, &changes, follow_head.then_some(subject.as_deref()))?;
        if follow_head {
            env.insert("DEPLOYER_COMMIT".into(), head.chars().take(7).collect());
            env.insert(
                "DEPLOYER_COMMIT_MESSAGE".into(),
                subject.unwrap_or_default(),
            );
        }
        env.extend(changeset::env_vars(&changes));
        env.insert(
            "DEPLOYER_CHANGES_SUMMARY".into(),
            changeset::summary(&changes).join(
                "
",
            ),
        );
        self.events.publish(Event::RunChanges { run_id });
        Ok(())
    }

    async fn run_group<'p>(
        &self,
        exec: &mut Exec<'p>,
        range: Range<usize>,
        signal: &Notify,
    ) -> Result<GroupResult<'p>> {
        let pipeline = exec.pipeline;
        let run_id = exec.run_id;
        let group_end = range.end;
        for step in range {
            let (_, action) = exec.steps[step];
            // Conferido antes (nao calcula Mudancas de um run ja interrompido) e depois do calculo
            // (os comandos git nao sao interrompidos no meio; o estouro aparece aqui).
            if let Some(result) = self.interrupted(exec, step, group_end)? {
                return Ok(result);
            }
            self.refresh_changes(pipeline, run_id, &mut exec.env, Some(step))
                .await?;
            if let Some(result) = self.interrupted(exec, step, group_end)? {
                return Ok(result);
            }
            if action.disabled {
                self.step_log(run_id, step, &[])
                    .write("sys", "Ação desligada")?;
                self.step_status(run_id, step, Status::Skipped, None)?;
                continue;
            }
            if action.only_first_failure
                && self.db.previous_finished_status(pipeline.id, run_id)? == Some(Status::Failed)
            {
                self.step_log(run_id, step, &[]).write(
                    "sys",
                    "Pulado: o run anterior tambem falhou (avisar so na primeira falha)",
                )?;
                self.step_status(run_id, step, Status::Skipped, None)?;
                continue;
            }
            if !action.conditions.is_empty() {
                let changes = if conditions::needs_changes(&action.conditions) {
                    self.db.get_run_changes(run_id)?
                } else {
                    None
                };
                let run_steps = if conditions::needs_steps(&action.conditions) {
                    self.db.get_run(run_id)?.map(|run| run.steps)
                } else {
                    None
                };
                let facts = conditions::Facts {
                    env: &exec.env,
                    changes: changes.as_ref(),
                    now: chrono::Local::now().naive_local(),
                    step,
                    actions: &exec.steps,
                    run_steps: run_steps.as_deref(),
                };
                if let Some(reason) =
                    conditions::unmet(&action.conditions, action.condition_mode, &facts)
                {
                    let secrets = step_secrets(&exec.secrets, None, None);
                    let secrets: Vec<_> = secrets.iter().map(String::as_str).collect();
                    self.step_log(run_id, step, &secrets)
                        .write("sys", &reason)?;
                    self.step_status(run_id, step, Status::Skipped, None)?;
                    continue;
                }
            }
            self.step_status(run_id, step, Status::Running, None)?;
            if action.kind == ActionKind::EarlyExit {
                return self.early_exit(exec, step, group_end);
            }

            let expanded_question =
                (action.kind == ActionKind::Approval).then(|| approval_question(action, &exec.env));
            if let Some(question) = expanded_question.as_deref()
                && !exec.waiting_hook_ran
            {
                match self
                    .run_waiting_hook(exec, action, question, signal)
                    .await?
                {
                    GroupResult::Cancelled => {
                        self.step_status(run_id, step, Status::Cancelled, None)?;
                        self.skip_steps(run_id, step + 1..group_end)?;
                        return Ok(GroupResult::Cancelled);
                    }
                    // A acao de Aguardando aprovacao interrompida ja ficou Failed (e e o
                    // DEPLOYER_FAILED_STEP); a aprovacao falha como "antes desta acao comecar".
                    GroupResult::TimedOut(_) => {
                        return self.time_out_step(exec, step, group_end, false);
                    }
                    GroupResult::Success | GroupResult::Failed(_) => {}
                }
            }

            let integration = self.action_integration(pipeline, action)?;
            let integration_ref = integration.as_ref().ok().and_then(Option::as_ref);
            if let Some(integration) = integration_ref {
                exec.integration_secrets
                    .extend(integration.secrets.values().cloned());
            }
            let env_file = exec.env_dir.step_file(step)?;
            exec.env
                .insert(values::ENV_FILE.into(), env_file.display().to_string());
            let env = &exec.env;
            let mut notification = matches!(action.kind, ActionKind::Teams | ActionKind::Telegram)
                .then(|| Notification::new(action, env, integration_ref));
            let mut secrets = step_secrets(&exec.secrets, notification.as_ref(), integration_ref);
            if let Some(notification) = notification
                .as_mut()
                .filter(|_| action.kind == ActionKind::Telegram)
            {
                notification.failed_step = exec.failed_step;
                // Segredos do run inteiro para mascarar o anexo, inclusive os das integracoes de
                // outros passos.
                let mut attach = secrets.clone();
                for value in &exec.integration_secrets {
                    add_secret(&mut attach, value);
                }
                // O escape muda o texto do segredo e a mascara procura texto literal: com formato,
                // o log do passo e o anexo mascaram tambem a versao escapada.
                add_escaped_secrets(&mut secrets, notification.parse_mode);
                add_escaped_secrets(&mut attach, notification.parse_mode);
                sort_secrets(&mut attach);
                notification.attach_secrets = attach;
            }
            let secrets: Vec<_> = secrets.iter().map(String::as_str).collect();
            let log = self.step_log(run_id, step, &secrets);
            let attempts = if action.kind == ActionKind::Approval {
                1
            } else {
                action.retries.saturating_add(1)
            };
            let mut rejected = false;
            let mut result = Ok(None);
            for attempt in 1..=attempts {
                if attempt > 1 {
                    if action.retry_interval_secs > 0 {
                        let interval = Duration::from_secs(action.retry_interval_secs);
                        tokio::select! {
                            biased;
                            _ = signal.notified() => {}
                            _ = tokio::time::sleep(interval) => {}
                        }
                    }
                    if self.is_cancelled(run_id) {
                        break;
                    }
                    // Cada tentativa comeca com o arquivo de variaveis vazio.
                    exec.env_dir.reset_step_file(step)?;
                }
                if attempts > 1 {
                    log.write("sys", &format!("Tentativa {attempt} de {attempts}"))?;
                }
                result = match (&integration, &notification) {
                    (Err(message), _) => {
                        log.write("err", message)?;
                        Ok(Some(1))
                    }
                    (Ok(_), Some(notification)) => {
                        self.notify(action, notification, env, &log, signal).await
                    }
                    (Ok(_), None) => match action.kind {
                        ActionKind::Shell => {
                            self.run_shell(pipeline, action, env, &log, signal).await
                        }
                        ActionKind::Approval => {
                            match self
                                .wait_approval(
                                    pipeline.id,
                                    run_id,
                                    step,
                                    action,
                                    expanded_question.as_deref().unwrap_or_default(),
                                    &log,
                                    signal,
                                )
                                .await?
                            {
                                Approval::Approved => Ok(Some(0)),
                                Approval::Cancelled => Ok(None),
                                Approval::Rejected => {
                                    rejected = true;
                                    Ok(Some(1))
                                }
                            }
                        }
                        _ => {
                            let ctx = connectors::ActionCtx {
                                runner: self,
                                run_id,
                                pipeline,
                                action,
                                env,
                                log: &log,
                                signal,
                                integration: integration_ref,
                            };
                            self.run_connector(&ctx).await
                        }
                    },
                };
                // Sucesso, erro interno ou cancelamento nao repetem.
                if matches!(result, Ok(Some(0)) | Err(_)) || self.is_cancelled(run_id) {
                    break;
                }
            }
            {
                let state = self.state.lock().unwrap();
                // O estouro tambem liga `cancelled`: confere o tempo limite antes.
                if state.runs[&run_id].timed_out {
                    drop(state);
                    return self.time_out_step(exec, step, group_end, true);
                }
                if state.runs[&run_id].cancelled {
                    log.write("sys", "Cancelado")?;
                    self.step_status(run_id, step, Status::Cancelled, None)?;
                    self.skip_steps(run_id, step + 1..group_end)?;
                    return Ok(GroupResult::Cancelled);
                }
            }
            let exit_code = result?;
            if rejected {
                self.step_status(run_id, step, Status::Failed, exit_code)?;
                self.skip_steps(run_id, step + 1..group_end)?;
                return Ok(GroupResult::Cancelled);
            }
            self.apply_env_file(exec, &env_file, &log)?;
            let status = if exit_code == Some(0) {
                Status::Success
            } else {
                Status::Failed
            };
            // Erro ignorado: a marca vai para o banco antes de publicar o status, para a tela que
            // recarrega o run no evento step_status ja ver o passo como "erro ignorado".
            let suppressed = status == Status::Failed && action.continue_on_error;
            if suppressed {
                log.write(
                    "sys",
                    "Erro ignorado: a ação está configurada para seguir em caso de falha",
                )?;
                self.db.set_step_suppressed(run_id, step)?;
            }
            self.step_status(run_id, step, status, exit_code)?;
            if suppressed {
                exec.suppressed.push(action.name.clone());
                exec.env.insert(
                    "DEPLOYER_SUPPRESSED_STEPS".into(),
                    exec.suppressed.join(", "),
                );
            }
            if status == Status::Failed && !action.continue_on_error {
                if exec.steps[step].0 == StepGroup::Main {
                    exec.failed_step = Some(step);
                }
                self.skip_steps(run_id, step + 1..group_end)?;
                return Ok(GroupResult::Failed(&action.name));
            }
        }
        Ok(GroupResult::Success)
    }

    /// Roda as notificacoes antes de esperar. Falhas ficam no passo e viram avisos, sem impedir
    /// a espera; o grupo roda uma unica vez porque os indices/logs dos passos sao fixos por run.
    async fn run_waiting_hook<'p>(
        &self,
        exec: &mut Exec<'p>,
        approval_action: &Action,
        question: &str,
        signal: &Notify,
    ) -> Result<GroupResult<'p>> {
        exec.waiting_hook_ran = true;
        let previous_question = exec
            .env
            .insert("DEPLOYER_APPROVAL_QUESTION".into(), question.to_owned());
        let previous_step = exec.env.insert(
            "DEPLOYER_APPROVAL_STEP".into(),
            approval_action.name.clone(),
        );
        let range = exec.pipeline.group_range(StepGroup::OnWaiting);
        let result = if range.is_empty() {
            Ok(GroupResult::Success)
        } else {
            Box::pin(self.run_group(exec, range.clone(), signal)).await
        };
        restore_env(
            &mut exec.env,
            "DEPLOYER_APPROVAL_QUESTION",
            previous_question,
        );
        restore_env(&mut exec.env, "DEPLOYER_APPROVAL_STEP", previous_step);
        let result = result?;
        if !matches!(&result, GroupResult::Cancelled | GroupResult::TimedOut(_))
            && let Some(run) = self.db.get_run(exec.run_id)?
        {
            for step in run
                .steps
                .into_iter()
                .filter(|step| range.contains(&step.index) && step.status == Status::Failed)
            {
                self.step_log(exec.run_id, step.index, &[]).write(
                    "sys",
                    "Aviso: ação de Aguardando aprovação falhou; a espera pela decisão continuará.",
                )?;
            }
        }
        Ok(match result {
            GroupResult::Cancelled => GroupResult::Cancelled,
            GroupResult::TimedOut(name) => GroupResult::TimedOut(name),
            GroupResult::Success | GroupResult::Failed(_) => GroupResult::Success,
        })
    }

    /// Para o run numa acao de aprovacao ate alguem decidir, o run ser cancelado ou o tempo acabar.
    #[allow(clippy::too_many_arguments)]
    async fn wait_approval(
        &self,
        pipeline_id: Id,
        run_id: Id,
        step: usize,
        action: &Action,
        question: &str,
        log: &StepLog<'_>,
        signal: &Notify,
    ) -> Result<Approval> {
        let (sender, receiver) = oneshot::channel();
        {
            let mut state = self.state.lock().unwrap();
            let active = state
                .runs
                .get_mut(&run_id)
                .expect("run ativo durante a execucao");
            if active.cancelled {
                return Ok(Approval::Cancelled);
            }
            active.approval = Some(sender);
            log.write("sys", &format!("Aguardando aprovação: {question}"))?;
            self.step_status(run_id, step, Status::Waiting, None)?;
            // A espera pela decisao nao conta no tempo limite da execucao.
            deadline::pause_clock(active, true);
            self.run_status(run_id, pipeline_id, Status::Waiting)?;
        }
        let timeout = async {
            match action.timeout_secs {
                Some(seconds) => {
                    tokio::time::sleep(Duration::from_secs(seconds)).await;
                    seconds
                }
                None => pending().await,
            }
        };
        let outcome = tokio::select! {
            biased;
            _ = signal.notified() => None,
            decision = receiver => decision.ok().map(Ok),
            seconds = timeout => Some(Err(seconds)),
        };
        if let Some(active) = self.state.lock().unwrap().runs.get_mut(&run_id) {
            active.approval = None;
            // Retoma com o tempo que sobrava.
            deadline::pause_clock(active, false);
        }
        self.step_status(run_id, step, Status::Running, None)?;
        self.run_status(run_id, pipeline_id, Status::Running)?;
        Ok(match outcome {
            None => Approval::Cancelled,
            Some(Ok(decision)) => {
                let verb = if decision.approve {
                    "Aprovado"
                } else {
                    "Rejeitado"
                };
                let mut text = format!("{verb} por {}", decision.by);
                if let Some(comment) = decision.comment.as_deref().map(str::trim)
                    && !comment.is_empty()
                {
                    text.push_str(&format!(": {comment}"));
                }
                log.write("sys", &text)?;
                if decision.approve {
                    Approval::Approved
                } else {
                    Approval::Rejected
                }
            }
            Some(Err(seconds)) => {
                log.write(
                    "sys",
                    &format!("Tempo limite de {seconds}s esgotado: rejeitado automaticamente"),
                )?;
                Approval::Rejected
            }
        })
    }

    /// Le o $DEPLOYER_ENV_FILE do passo e passa as variaveis para os passos seguintes.
    fn apply_env_file(&self, exec: &mut Exec<'_>, path: &Path, log: &StepLog<'_>) -> Result<()> {
        // Nomes perigosos (PATH, LD_PRELOAD, GIT_*...) so passam se o admin cadastrou a variavel.
        let configured = &exec.configured;
        let allowed = |key: &str| {
            configured
                .iter()
                .any(|var| var.key.eq_ignore_ascii_case(key))
        };
        let parsed = match values::read_env_file(path, &allowed) {
            Ok(parsed) => parsed,
            Err(error) => {
                log.write("sys", &format!("Falha ao ler DEPLOYER_ENV_FILE: {error}"))?;
                return Ok(());
            }
        };
        for key in &parsed.reserved {
            log.write(
                "sys",
                &format!("DEPLOYER_ENV_FILE: {key} ignorada (nomes DEPLOYER_* sao reservados)"),
            )?;
        }
        for key in &parsed.blocked {
            log.write(
                "sys",
                &format!(
                    "DEPLOYER_ENV_FILE: {key} ignorada (nome bloqueado por seguranca; cadastre a variavel no pipeline, no projeto ou nas globais para permitir)"
                ),
            )?;
        }
        if parsed.invalid > 0 {
            log.write(
                "sys",
                &format!(
                    "DEPLOYER_ENV_FILE: {} linha(s) ignorada(s) (use NOME=valor)",
                    parsed.invalid
                ),
            )?;
        }
        if parsed.file_truncated {
            log.write("sys", "DEPLOYER_ENV_FILE: conteudo alem de 1 MiB ignorado")?;
        }
        if parsed.vars_over_limit > 0 {
            log.write(
                "sys",
                &format!(
                    "DEPLOYER_ENV_FILE: {} atribuicao(oes) alem do limite de 200 ignorada(s)",
                    parsed.vars_over_limit
                ),
            )?;
        }
        if parsed.values_over_limit > 0 {
            log.write(
                "sys",
                &format!(
                    "DEPLOYER_ENV_FILE: {} valor(es) acima de 64 KiB ignorado(s)",
                    parsed.values_over_limit
                ),
            )?;
        }
        if parsed.vars.is_empty() {
            return Ok(());
        }
        let mut effective_vars = Vec::new();
        for (key, value) in parsed.vars {
            if !value.is_empty()
                && exec
                    .configured
                    .iter()
                    .any(|var| var.secret && var.key.eq_ignore_ascii_case(&key))
            {
                exec.secrets.insert(value.clone());
            }
            values::set_var(&mut effective_vars, &key, &value);
        }
        let names: Vec<_> = effective_vars.iter().map(|(key, _)| key.as_str()).collect();
        log.write(
            "sys",
            &format!("Variaveis para as proximas acoes: {}", names.join(", ")),
        )?;
        for (key, value) in effective_vars {
            exec.env
                .retain(|existing, _| !existing.eq_ignore_ascii_case(&key));
            values::set_var(&mut exec.action_vars, &key, &value);
            if let Some(var) = exec
                .persistent
                .iter_mut()
                .find(|var| var.key.eq_ignore_ascii_case(&key))
            {
                var.record(&value, log);
            }
            exec.env.insert(key, value);
        }
        self.save_values(exec);
        Ok(())
    }

    /// Grava os valores do run (aba Valores). Falha so vai para o log do servidor.
    fn save_values(&self, exec: &Exec<'_>) {
        let mut secrets = step_secrets(&exec.secrets, None, None);
        for value in &exec.integration_secrets {
            add_secret(&mut secrets, value);
        }
        sort_secrets(&mut secrets);
        let values = values::run_values(&exec.configured, &exec.env, &exec.action_vars, &secrets);
        if let Err(error) = self.db.set_run_values(exec.run_id, &values) {
            tracing::warn!(run_id = exec.run_id, %error, "Falha ao gravar os valores do run");
        }
    }

    fn is_cancelled(&self, run_id: Id) -> bool {
        self.state
            .lock()
            .unwrap()
            .runs
            .get(&run_id)
            .is_some_and(|active| active.cancelled)
    }

    /// Por que o run parou de rodar acoes: o tempo limite tem prioridade (o estouro tambem liga
    /// `cancelled`).
    fn interruption(&self, run_id: Id) -> Option<Interruption> {
        let state = self.state.lock().unwrap();
        let active = state.runs.get(&run_id)?;
        if active.timed_out {
            Some(Interruption::TimedOut)
        } else if active.cancelled {
            Some(Interruption::Cancelled)
        } else {
            None
        }
    }

    /// Run interrompido antes de o passo comecar: pelo tempo limite, o passo falha com o motivo;
    /// pelo cancelamento, o passo e o resto do grupo ficam Skipped. None = pode seguir.
    fn interrupted<'p>(
        &self,
        exec: &mut Exec<'p>,
        step: usize,
        group_end: usize,
    ) -> Result<Option<GroupResult<'p>>> {
        match self.interruption(exec.run_id) {
            Some(Interruption::TimedOut) => {
                self.time_out_step(exec, step, group_end, false).map(Some)
            }
            Some(Interruption::Cancelled) => {
                self.skip_steps(exec.run_id, step..group_end)?;
                Ok(Some(GroupResult::Cancelled))
            }
            None => Ok(None),
        }
    }

    /// Passo interrompido (ou que ia comecar) pelo tempo limite da execucao: falha com o motivo, pula
    /// o resto do grupo, marca o run e as variaveis. Nunca vira erro ignorado, mesmo com
    /// continue_on_error.
    fn time_out_step<'p>(
        &self,
        exec: &mut Exec<'p>,
        step: usize,
        group_end: usize,
        started: bool,
    ) -> Result<GroupResult<'p>> {
        let run_id = exec.run_id;
        let action: &'p Action = exec.steps[step].1;
        let name = action.name.as_str();
        let secs = exec.pipeline.timeout_secs.unwrap_or_default();
        let message = if started {
            format!("Tempo limite da execução ({secs}s) esgotado: a ação foi interrompida")
        } else {
            format!("Tempo limite da execução ({secs}s) esgotado antes desta ação começar")
        };
        // A marca vai para o banco antes de publicar o status, para a tela que recarrega o run no
        // evento step_status ja mostrar o aviso.
        self.db.set_run_timed_out(run_id)?;
        self.step_log(run_id, step, &[]).write("sys", &message)?;
        self.step_status(run_id, step, Status::Failed, None)?;
        self.skip_steps(run_id, step + 1..group_end)?;
        // So o primeiro passo interrompido vira DEPLOYER_FAILED_STEP: no estouro dentro de Aguardando
        // aprovacao, a aprovacao passa por aqui depois e nao pode sobrescrever a acao interrompida.
        if exec.env.get("DEPLOYER_TIMED_OUT").map(String::as_str) != Some("true") {
            exec.env.insert("DEPLOYER_FAILED_STEP".into(), name.into());
        }
        exec.env.insert("DEPLOYER_TIMED_OUT".into(), "true".into());
        // Anexo "passo que falhou" do Telegram: o estouro conta como a falha do grupo principal
        // (o primeiro passo interrompido, como DEPLOYER_FAILED_STEP).
        if exec.failed_step.is_none()
            && matches!(exec.steps[step].0, StepGroup::Main | StepGroup::OnWaiting)
        {
            exec.failed_step = Some(step);
        }
        self.save_values(exec);
        Ok(GroupResult::TimedOut(name))
    }

    /// Integracao da acao, conferida. `Err(mensagem)` vai para o log e falha o passo.
    fn action_integration(
        &self,
        pipeline: &Pipeline,
        action: &Action,
    ) -> Result<Result<Option<Integration>, &'static str>> {
        let Some(id) = action.integration_id else {
            return Ok(Ok(None));
        };
        Ok(match self.db.get_integration(id)? {
            None => Err("A integracao escolhida nao existe mais."),
            Some(i)
                if Some(i.kind) == action.kind.integration_kind()
                    && i.project_id.is_none_or(|p| p == pipeline.project_id) =>
            {
                Ok(Some(i))
            }
            Some(_) => Err("A integracao escolhida nao serve para esta acao (tipo ou projeto)."),
        })
    }

    /// Erro interno: nenhum passo fica rodando ou na fila (rodando/esperando viram falha, na fila vira
    /// pulado) e o run termina com falha (ou cancelado, se ja estava sendo cancelado). Em caso de falha
    /// ja teve a chance de rodar em `recover`.
    fn handle_error(&self, run_id: Id, pipeline_id: Id, error: anyhow::Error) {
        tracing::error!(run_id, %error, "Falha ao executar pipeline");
        let steps = match self.db.get_run(run_id) {
            Ok(Some(run)) => run.steps,
            Ok(None) => Vec::new(),
            Err(error) => {
                tracing::error!(run_id, %error, "Falha ao ler os passos da execucao");
                Vec::new()
            }
        };
        for step in steps {
            let status = match step.status {
                Status::Running | Status::Waiting => Status::Failed,
                Status::Queued => Status::Skipped,
                _ => continue,
            };
            if let Err(error) = self.step_status(run_id, step.index, status, None) {
                tracing::error!(run_id, step = step.index, %error, "Falha ao fechar o passo");
            }
        }
        let mut state = self.state.lock().unwrap();
        if let Some(mut active) = state.runs.remove(&run_id) {
            deadline::drop_clock(&mut active);
            // O estouro do tempo limite tambem liga `cancelled`: confere antes.
            let status = if active.timed_out {
                Status::Failed
            } else if active.cancelled || active.final_status == Some(Status::Cancelled) {
                Status::Cancelled
            } else {
                Status::Failed
            };
            if let Err(error) = self.run_status(run_id, pipeline_id, status) {
                tracing::error!(run_id, %error, "Falha ao salvar status da execucao");
            }
        }
    }

    fn finish(&self, state: &mut State, run_id: Id, pipeline_id: Id, status: Status) -> Result<()> {
        self.run_status(run_id, pipeline_id, status)?;
        // Acorda o vigia do tempo limite (se houver) para ele terminar ja, mesmo nos caminhos que
        // encerram sem passar por `begin_finalization` (ex.: falha ao preparar variavel arquivo).
        if let Some(mut active) = state.runs.remove(&run_id) {
            deadline::drop_clock(&mut active);
        }
        Ok(())
    }

    /// Acao "Encerrar execucao": passo com sucesso, resto do grupo skipped com o motivo. No grupo
    /// principal grava DEPLOYER_EXIT_STEP; o grupo termina como sucesso.
    fn early_exit<'p>(
        &self,
        exec: &mut Exec<'p>,
        step: usize,
        group_end: usize,
    ) -> Result<GroupResult<'p>> {
        let (group, action) = exec.steps[step];
        let run_id = exec.run_id;
        let secrets = step_secrets(&exec.secrets, None, None);
        let secrets: Vec<_> = secrets.iter().map(String::as_str).collect();
        let log = self.step_log(run_id, step, &secrets);
        let message = notify::expand(&action.script, &exec.env);
        if !message.trim().is_empty() {
            for line in log.mask(message.trim()).lines() {
                log.write_masked("out", line)?;
            }
        }
        let (summary, reason) = if group == StepGroup::Main {
            (
                "Execução encerrada com sucesso: as próximas ações de Ao executar foram puladas"
                    .to_owned(),
                format!(
                    "Pulada: a execução foi encerrada pela ação \"{}\"",
                    action.name
                ),
            )
        } else {
            (
                format!(
                    "Grupo {} encerrado: as próximas ações deste grupo foram puladas",
                    group.label()
                ),
                format!(
                    "Pulada: o grupo foi encerrado pela ação \"{}\"",
                    action.name
                ),
            )
        };
        log.write("sys", &summary)?;
        self.step_status(run_id, step, Status::Success, Some(0))?;
        if group == StepGroup::Main {
            exec.env
                .insert("DEPLOYER_EXIT_STEP".into(), action.name.clone());
            self.db.set_run_early_exit(run_id)?;
        }
        for next in step + 1..group_end {
            self.step_log(run_id, next, &secrets)
                .write("sys", &reason)?;
        }
        self.skip_steps(run_id, step + 1..group_end)?;
        Ok(GroupResult::Success)
    }

    fn skip_steps(&self, run_id: Id, steps: Range<usize>) -> Result<()> {
        for step in steps {
            self.step_status(run_id, step, Status::Skipped, None)?;
        }
        Ok(())
    }

    /// Marca como Skipped os passos da faixa que ainda estao na fila (grupos que nao rodaram).
    fn skip_queued(&self, run_id: Id, steps: Range<usize>) -> Result<()> {
        let Some(run) = self.db.get_run(run_id)? else {
            return Ok(());
        };
        for step in run.steps {
            if steps.contains(&step.index) && step.status == Status::Queued {
                self.step_status(run_id, step.index, Status::Skipped, None)?;
            }
        }
        Ok(())
    }

    fn run_status(&self, run_id: Id, pipeline_id: Id, status: Status) -> Result<()> {
        let pause_change = if matches!(status, Status::Success | Status::Failed) {
            self.db.finish_run(run_id, pipeline_id, status)?
        } else {
            self.db.set_run_status(run_id, status)?;
            Ok(PauseChange::Unchanged)
        };
        self.events.publish(Event::RunStatus {
            run_id,
            pipeline_id,
            status,
        });
        self.publish_pause_change(pipeline_id, run_id, pause_change);
        Ok(())
    }

    fn publish_pause_change(&self, pipeline_id: Id, run_id: Id, change: Result<PauseChange>) {
        match change {
            Ok(PauseChange::Paused { failures }) => {
                tracing::warn!(
                    pipeline_id,
                    run_id,
                    failures,
                    "disparo automatico pausado apos falhas seguidas"
                );
            }
            Ok(PauseChange::Resumed) => {
                tracing::info!(
                    pipeline_id,
                    run_id,
                    "disparo automatico retomado: execucao com sucesso"
                );
            }
            Ok(PauseChange::Unchanged) => return,
            Err(error) => {
                tracing::warn!(pipeline_id, run_id, %error, "falha ao atualizar a contagem de falhas");
                return;
            }
        }
        self.events.publish(Event::PipelineChanged { pipeline_id });
    }

    fn step_status(
        &self,
        run_id: Id,
        step: usize,
        status: Status,
        exit_code: Option<i32>,
    ) -> Result<()> {
        self.db.set_step_status(run_id, step, status, exit_code)?;
        self.events.publish(Event::StepStatus {
            run_id,
            step,
            status,
            exit_code,
        });
        Ok(())
    }

    fn step_log<'a>(&'a self, run_id: Id, step: usize, secrets: &'a [&'a str]) -> StepLog<'a> {
        StepLog {
            runner: self,
            run_id,
            step,
            secrets,
            max_lines: STEP_LOG_MAX_LINES,
            max_bytes: STEP_LOG_MAX_BYTES,
            state: Mutex::default(),
        }
    }
}

fn approval_question(action: &Action, env: &HashMap<String, String>) -> String {
    let question = notify::expand(&action.script, env);
    match question.trim() {
        "" => "Aprovar para continuar?".into(),
        question => question.to_owned(),
    }
}

fn restore_env(env: &mut HashMap<String, String>, key: &str, value: Option<String>) {
    if let Some(value) = value {
        env.insert(key.into(), value);
    } else {
        env.remove(key);
    }
}

/// Valores a mascarar no log de um passo: variaveis secretas do pipeline (inclusive redefinidas por
/// acoes), URL/token da notificacao e segredos da integracao. Mais longos primeiro.
fn step_secrets(
    known_secrets: &HashSet<String>,
    notification: Option<&Notification>,
    integration: Option<&Integration>,
) -> Vec<String> {
    let mut secrets = Vec::new();
    for value in known_secrets {
        add_secret(&mut secrets, value);
    }
    if let Some(notification) = notification {
        for value in [&notification.url, &notification.token] {
            secrets.extend([value.clone(), value.trim().to_owned()]);
        }
    }
    if let Some(integration) = integration {
        for value in integration.secrets.values() {
            add_secret(&mut secrets, value);
        }
    }
    sort_secrets(&mut secrets);
    secrets
}

/// Tamanho minimo do segredo para mascarar tambem as formas codificadas (com menos, o texto codificado
/// aparece por acaso no log e esconderia saida comum).
const ENCODED_SECRET_MIN: usize = 8;

fn add_secret(secrets: &mut Vec<String>, value: &str) {
    secrets.extend([value.to_owned(), value.trim().to_owned()]);
    // Chave privada: mascara tambem cada linha.
    secrets.extend(
        value
            .lines()
            .map(str::trim)
            .filter(|line| line.len() >= 16)
            .map(str::to_owned),
    );
    // O script pode imprimir o segredo dentro de uma URL, de um JSON ou em base64 (ex.: Basic auth de
    // um token): mascara tambem essas formas do valor inteiro.
    for value in [value, value.trim()] {
        if value.len() >= ENCODED_SECRET_MIN {
            secrets.extend(
                encoded_forms(value)
                    .into_iter()
                    .filter(|encoded| encoded != value),
            );
        }
    }
}

/// Formas codificadas do valor: percent-encoding (as variantes comuns: RFC 3986 com hex maiusculo e
/// minusculo, espaco como "+", encodeURIComponent e quote do Python, que mantem "/"), escape JSON
/// (com "\/" e com nao-ASCII em \uXXXX, como o json_encode do PHP e o json.dumps do Python) e base64
/// (padrao e URL, sem o "=" final: mascarar o prefixo cobre a forma com preenchimento).
fn encoded_forms(value: &str) -> Vec<String> {
    use std::fmt::Write;

    let percent = |keep: &[u8], lower: bool, plus: bool| {
        let mut out = String::with_capacity(value.len() * 3);
        for &byte in value.as_bytes() {
            if byte.is_ascii_alphanumeric() || keep.contains(&byte) {
                out.push(char::from(byte));
            } else if plus && byte == b' ' {
                out.push('+');
            } else if lower {
                let _ = write!(out, "%{byte:02x}");
            } else {
                let _ = write!(out, "%{byte:02X}");
            }
        }
        out
    };
    let json = serde_json::to_string(value).unwrap_or_default();
    let json = json
        .strip_prefix('"')
        .and_then(|json| json.strip_suffix('"'))
        .unwrap_or_default()
        .to_owned();
    let mut ascii_json = String::with_capacity(json.len());
    for c in json.chars() {
        if c.is_ascii() {
            ascii_json.push(c);
        } else {
            let mut units = [0u16; 2];
            for unit in c.encode_utf16(&mut units) {
                let _ = write!(ascii_json, "\\u{unit:04x}");
            }
        }
    }
    const STANDARD: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    const URL_SAFE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    vec![
        percent(b"-_.~", false, false),
        percent(b"-_.~", true, false),
        percent(b"-_.~", false, true),
        percent(b"-_.~!*'()", false, false),
        percent(b"-_.~/", false, false),
        json.replace('/', "\\/"),
        ascii_json.replace('/', "\\/"),
        json,
        ascii_json,
        base64(value.as_bytes(), STANDARD),
        base64(value.as_bytes(), URL_SAFE),
    ]
}

/// Base64 sem o preenchimento "=".
fn base64(bytes: &[u8], alphabet: &[u8; 64]) -> String {
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let byte = |index: usize| u32::from(chunk.get(index).copied().unwrap_or(0));
        let group = (byte(0) << 16) | (byte(1) << 8) | byte(2);
        // 1 byte vira 2 caracteres, 2 viram 3 e 3 viram 4.
        for index in 0..=chunk.len() {
            out.push(char::from(
                alphabet[(group >> (18 - 6 * index)) as usize & 63],
            ));
        }
    }
    out
}

/// Acrescenta a versao escapada de cada segredo (texto puro nao muda nada) e reordena.
fn add_escaped_secrets(secrets: &mut Vec<String>, mode: notify::ParseMode) {
    if mode == notify::ParseMode::Plain {
        return;
    }
    let escaped: Vec<String> = secrets.iter().map(|secret| mode.escape(secret)).collect();
    secrets.extend(escaped);
    sort_secrets(secrets);
}

fn sort_secrets(secrets: &mut Vec<String>) {
    secrets.retain(|secret| !secret.is_empty());
    secrets.sort_unstable_by(|a, b| b.len().cmp(&a.len()).then_with(|| a.cmp(b)));
    secrets.dedup();
}

/// Teto do log de um passo (somando as tentativas): passado um dos limites, a saida (out/err) e
/// descartada com um aviso "sys", sem travar o processo; as mensagens do proprio deployer continuam.
/// Protege o banco de um passo que imprime sem parar.
const STEP_LOG_MAX_LINES: i64 = 100_000;
const STEP_LOG_MAX_BYTES: usize = 50 * 1024 * 1024;
/// A saida dos processos e gravada em lote: uma transacao a cada LOG_BATCH_LINES linhas ou quando a
/// primeira linha da fila completa LOG_BATCH_DELAY (o log ao vivo atrasa no maximo isso).
const LOG_BATCH_LINES: usize = 100;
const LOG_BATCH_DELAY: Duration = Duration::from_millis(250);

struct StepLog<'a> {
    runner: &'a Runner,
    run_id: Id,
    step: usize,
    secrets: &'a [&'a str],
    max_lines: i64,
    max_bytes: usize,
    state: Mutex<LogState>,
}

#[derive(Default)]
struct LogState {
    /// Proximo seq; None = ainda nao consultado no banco.
    next_seq: Option<i64>,
    /// Linhas ja numeradas esperando gravacao (so a leitura dos processos deixa linhas aqui).
    pending: Vec<LogLine>,
    /// Quando entrou a primeira linha de `pending`.
    pending_since: Option<std::time::Instant>,
    /// Bytes de out/err aceitos por este log.
    bytes: usize,
    /// O teto foi atingido: out/err passam a ser descartados.
    cut: bool,
}

impl StepLog<'_> {
    fn mask(&self, text: &str) -> String {
        self.secrets
            .iter()
            .fold(text.to_owned(), |text, secret| text.replace(secret, "***"))
    }

    fn write(&self, stream: &str, text: &str) -> Result<()> {
        self.write_masked(stream, &self.mask(text))
    }

    /// Grava ja (junto com o que estiver na fila).
    fn write_masked(&self, stream: &str, text: &str) -> Result<()> {
        let mut state = self.state.lock().unwrap();
        self.push(&mut state, stream, text)?;
        self.flush_locked(&mut state)
    }

    /// Poe na fila; grava o lote quando ele enche ou passa do prazo.
    fn buffer(&self, stream: &str, text: &str) -> Result<()> {
        let mut state = self.state.lock().unwrap();
        self.push(&mut state, stream, text)?;
        if state.pending.len() >= LOG_BATCH_LINES
            || state
                .pending_since
                .is_some_and(|since| since.elapsed() >= LOG_BATCH_DELAY)
        {
            self.flush_locked(&mut state)?;
        }
        Ok(())
    }

    /// Numera a linha e poe na fila. Saida acima do teto do passo vira uma unica linha de aviso.
    fn push(&self, state: &mut LogState, stream: &str, text: &str) -> Result<()> {
        let seq = match state.next_seq {
            Some(seq) => seq,
            None => self.runner.db.lock()?.query_row(
                "SELECT COALESCE(MAX(seq) + 1, 0) FROM logs WHERE run_id = ?1 AND step = ?2",
                rusqlite::params![self.run_id, self.step as i64],
                |row| row.get(0),
            )?,
        };
        state.next_seq = Some(seq);
        if stream != "sys" {
            if state.cut {
                return Ok(());
            }
            if seq >= self.max_lines || state.bytes.saturating_add(text.len()) > self.max_bytes {
                state.cut = true;
                let size = if self.max_bytes >= 1 << 20 {
                    format!("{} MB", self.max_bytes >> 20)
                } else {
                    format!("{} KB", self.max_bytes >> 10)
                };
                let notice = format!(
                    "Log cortado: o passo passou do limite de {} linhas ou {size}; o restante da saída foi descartado",
                    self.max_lines
                );
                return self.push(state, "sys", &notice);
            }
            state.bytes += text.len();
        }
        if state.pending.is_empty() {
            state.pending_since = Some(std::time::Instant::now());
        }
        state.pending.push(LogLine {
            run_id: self.run_id,
            step: self.step,
            seq,
            stream: stream.to_owned(),
            text: text.to_owned(),
            ts: now(),
        });
        state.next_seq = Some(seq + 1);
        Ok(())
    }

    fn flush(&self) -> Result<()> {
        self.flush_locked(&mut self.state.lock().unwrap())
    }

    /// Grava a fila numa transacao e so depois publica (quem recebe o evento ja acha a linha no banco).
    fn flush_locked(&self, state: &mut LogState) -> Result<()> {
        state.pending_since = None;
        if state.pending.is_empty() {
            return Ok(());
        }
        let lines = std::mem::take(&mut state.pending);
        self.runner.db.append_logs(&lines)?;
        for line in lines {
            self.runner.events.publish(Event::Log { line });
        }
        Ok(())
    }

    fn is_cut(&self) -> bool {
        self.state.lock().unwrap().cut
    }

    /// Prazo da gravacao do lote na fila, se houver.
    fn flush_deadline(&self) -> Option<tokio::time::Instant> {
        self.state
            .lock()
            .unwrap()
            .pending_since
            .map(|since| tokio::time::Instant::from_std(since + LOG_BATCH_DELAY))
    }

    async fn read(&self, pipe: impl AsyncRead + Unpin, stream: &str) -> Result<()> {
        const LINE_LIMIT: usize = 64 * 1024;
        let mut reader = BufReader::new(pipe);
        let mut bytes = Vec::new();
        let max_secret = self
            .secrets
            .iter()
            .map(|secret| secret.len())
            .max()
            .unwrap_or(0);
        let read_limit = LINE_LIMIT + max_secret + 1;
        loop {
            let count = {
                // Uma leitura interrompida pelo prazo do lote deixa o que leu em `bytes` (read_until
                // e seguro para cancelar): a proxima continua a mesma linha.
                let mut limited =
                    (&mut reader).take(read_limit.saturating_sub(bytes.len()).max(1) as u64);
                let read = limited.read_until(b'\n', &mut bytes);
                match self.flush_deadline() {
                    // Saida parada com linhas na fila: grava no prazo, sem esperar a proxima linha.
                    Some(deadline) => match tokio::time::timeout_at(deadline, read).await {
                        Ok(count) => count?,
                        Err(_) => {
                            self.flush()?;
                            continue;
                        }
                    },
                    None => read.await?,
                }
            };
            if count == 0 && bytes.is_empty() {
                break;
            }
            let text = String::from_utf8_lossy(&bytes);
            if self.is_cut() {
                // Acima do teto: so drena, sem mascarar nem gravar.
            } else if bytes.len() < read_limit || bytes.ends_with(b"\n") {
                self.buffer(stream, &self.mask(text.trim_end_matches(['\r', '\n'])))?;
            } else {
                // Mascara tambem os segredos que cruzam o limite da linha.
                let mut masked = self.mask(&text);
                let mut end = masked.len().min(LINE_LIMIT);
                while !masked.is_char_boundary(end) {
                    end -= 1;
                }
                masked.truncate(end);
                if let Some(esc) = masked.rfind('\x1b') {
                    let tail = &masked.as_bytes()[esc + 1..];
                    let complete = match tail {
                        [b'[', params @ ..] => {
                            params.iter().any(|byte| (0x40..=0x7e).contains(byte))
                        }
                        [b']', payload @ ..] => payload.contains(&b'\x07'),
                        _ => tail.iter().any(|byte| (0x40..=0x7e).contains(byte)),
                    };
                    if !complete {
                        masked.truncate(esc);
                    }
                }
                masked.push_str("\x1b[0m … [linha truncada]");
                // O resto da linha pode demorar: o que ja foi lido nao espera por ele.
                self.buffer(stream, &masked)?;
                self.flush()?;
                loop {
                    let chunk = reader.fill_buf().await?;
                    if let Some(newline) = chunk.iter().position(|byte| *byte == b'\n') {
                        reader.consume(newline + 1);
                        break;
                    }
                    let len = chunk.len();
                    if len == 0 {
                        break;
                    }
                    reader.consume(len);
                    tokio::task::consume_budget().await;
                }
            }
            bytes.clear();
            if count == 0 {
                break;
            }
            tokio::task::consume_budget().await;
        }
        self.flush()
    }
}

impl Drop for StepLog<'_> {
    /// Rede de seguranca: linhas na fila de uma leitura interrompida nao se perdem.
    fn drop(&mut self) {
        let pending = self.state.get_mut().map_or(0, |state| state.pending.len());
        if pending > 0
            && let Err(error) = self.flush()
        {
            tracing::warn!(run_id = self.run_id, step = self.step, %error, "Falha ao gravar o log");
        }
    }
}
