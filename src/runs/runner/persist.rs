//! Gravacao das variaveis persistentes no fim da execucao.

use super::{Exec, Runner, StepLog, step_secrets};
use crate::infra::events::Event;
use crate::infra::http::write_guard;
use crate::infra::{Id, now};
use crate::pipelines::env::PersistOutcome;
use crate::runs::Status;

#[derive(Clone, Copy)]
pub(super) enum PersistScope {
    Pipeline(Id),
    Project(Id),
}

impl PersistScope {
    fn label(self) -> &'static str {
        match self {
            Self::Pipeline(_) => "pipeline",
            Self::Project(_) => "projeto",
        }
    }
}

/// Variavel persistente efetiva do run.
pub(super) struct PersistentVar {
    /// Grafia da definicao.
    pub(super) key: String,
    pub(super) scope: PersistScope,
    /// Secreta no comeco do run (depois de reconciliar a copia com o banco).
    pub(super) secret: bool,
    /// Valor salvo no comeco do run.
    pub(super) start_value: String,
    /// Ultima atribuicao feita por uma acao via $DEPLOYER_ENV_FILE.
    pub(super) new_value: Option<String>,
    /// Passo da ultima acao que definiu a variavel (onde vai o log da gravacao).
    pub(super) set_by_step: Option<usize>,
}

impl PersistentVar {
    /// Guarda o valor escrito por uma acao e avisa no log (uma vez por passo).
    pub(super) fn record(&mut self, value: &str, log: &StepLog<'_>) {
        if self.set_by_step != Some(log.step) {
            let key = &self.key;
            let scope = self.scope.label();
            write_log(
                log,
                &format!(
                    "{key} e persistente: o novo valor sera gravado no {scope} se a execucao terminar com sucesso"
                ),
            );
        }
        self.new_value = Some(value.to_owned());
        self.set_by_step = Some(log.step);
    }
}

fn write_log(log: &StepLog<'_>, text: &str) {
    if let Err(error) = log.write("sys", text) {
        tracing::warn!(run_id = log.run_id, step = log.step, %error, "Falha no log de variavel persistente");
    }
}

impl Runner {
    /// Fim do run: grava (so com Success) as persistentes alteradas e escreve o resultado no log.
    /// Nao devolve erro: falha de lock, de banco ou de escrita do log vira `tracing::warn!` e o status do run
    /// nao muda. Chamada antes do lock `self.state`; o lock de escrita da API vive so aqui dentro (nao e `Send`).
    pub(super) fn persist_vars(&self, exec: &Exec<'_>, status: Status) {
        let secrets = step_secrets(&exec.secrets, None, None);
        let secrets: Vec<_> = secrets.iter().map(String::as_str).collect();
        let mut pipeline_changed = false;
        {
            let mut guard = None;
            for var in &exec.persistent {
                let (Some(value), Some(step)) = (&var.new_value, var.set_by_step) else {
                    continue;
                };
                let log = self.step_log(exec.run_id, step, &secrets);
                let key = &var.key;
                let scope = var.scope.label();
                if status != Status::Success {
                    write_log(
                        &log,
                        &format!(
                            "Execucao sem sucesso: variavel persistente {key} nao foi gravada"
                        ),
                    );
                    continue;
                }
                if value == &var.start_value {
                    write_log(
                        &log,
                        &format!("Variavel persistente {key} sem mudanca: nada gravado"),
                    );
                    continue;
                }
                let outcome = match guard.get_or_insert_with(write_guard) {
                    Ok(_) => match var.scope {
                        PersistScope::Pipeline(id) => {
                            self.db.persist_pipeline_var(id, key, value, &now())
                        }
                        PersistScope::Project(id) => {
                            self.db.persist_project_var(id, key, value, &now())
                        }
                    },
                    Err(error) => Err(anyhow::anyhow!("{error}")),
                };
                match outcome {
                    Ok(PersistOutcome::Saved { previous, secret }) => {
                        let hidden = var.secret || secret;
                        if previous != var.start_value {
                            let detail = if hidden {
                                String::new()
                            } else {
                                format!(" (era {}, agora {previous})", var.start_value)
                            };
                            write_log(
                                &log,
                                &format!(
                                    "Aviso: {key} mudou durante a execucao{detail}; o valor desta execucao substitui o atual"
                                ),
                            );
                        }
                        let detail = if hidden {
                            " (valor secreto)".into()
                        } else {
                            format!(": {previous} -> {value}")
                        };
                        write_log(
                            &log,
                            &format!("Variavel persistente {key} gravada no {scope}{detail}"),
                        );
                        pipeline_changed |= matches!(var.scope, PersistScope::Pipeline(_));
                    }
                    Ok(PersistOutcome::Missing) => write_log(
                        &log,
                        &format!("{key} nao e mais persistente no {scope}: valor nao gravado"),
                    ),
                    Err(error) => {
                        tracing::warn!(run_id = exec.run_id, key, %error, "Falha ao gravar variavel persistente");
                        write_log(
                            &log,
                            &format!("Falha ao gravar a variavel persistente {key}: {error}"),
                        );
                    }
                }
            }
        }
        if pipeline_changed {
            self.events.publish(Event::PipelineChanged {
                pipeline_id: exec.pipeline.id,
            });
        }
    }
}
