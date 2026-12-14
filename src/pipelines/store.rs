//! Pipelines no banco. `env` e os grupos de acoes (`actions`, `on_failure`, `on_success`, `on_recovery`,
//! `on_cancel`, `on_waiting`, `on_suppressed`) ficam como JSON em colunas TEXT;
//! `list_pipelines`/`get_pipeline` devolvem env secreto com `value` vazio quando `mask_secrets = true`.

use crate::infra::db::Db;
use crate::infra::{Id, now};
use crate::pipelines::env::{
    EnvScope, PersistOutcome, keep_persisted, persist_in, retained_env, retained_value,
};
use crate::pipelines::{EnvVar, Pipeline, PipelineInput, TriggerMode};
use crate::runs::Status;
use anyhow::{Context, Result};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use std::collections::HashMap;

/// O que o badge publico mostra do pipeline.
pub struct BadgeInfo {
    pub pipeline_id: Id,
    pub name: String,
    pub disabled: bool,
    pub paused: bool,
}

/// Pipelines sem chave de badge (bancos antigos) ganham uma; roda na abertura do banco.
pub(crate) fn fill_badge_keys(conn: &Connection) -> Result<()> {
    let mut stmt = conn.prepare("SELECT id FROM pipelines WHERE badge_key IS NULL")?;
    let ids = stmt
        .query_map([], |row| row.get::<_, Id>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    drop(stmt);
    for id in ids {
        conn.execute(
            "UPDATE pipelines SET badge_key = ?1 WHERE id = ?2",
            params![crate::infra::random_key()?, id],
        )?;
    }
    conn.execute_batch(
        "CREATE UNIQUE INDEX IF NOT EXISTS idx_pipelines_badge_key ON pipelines(badge_key);",
    )?;
    Ok(())
}

const PIPELINE_COLS: &str = "id, project_id, name, branch, trigger, workdir, env, actions, \
                             on_failure, on_success, created_at, updated_at, on_recovery, on_cancel, site_url, disabled, \
                             require_comment, skip_queued, schedule, on_waiting, member_access, on_suppressed, \
                             timeout_secs, \
                             pause_after_failures, paused_at, paused_run_id, paused_failures, consecutive_failures, \
                             (SELECT number FROM runs WHERE runs.id = pipelines.paused_run_id) AS paused_run_number";

/// O que mudou na pausa depois de um run terminar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PauseChange {
    Unchanged,
    Paused { failures: u32 },
    Resumed,
}

impl Db {
    /// Grava uma variavel persistente sem mudar `updated_at`.
    pub(crate) fn persist_pipeline_var(
        &self,
        pipeline_id: Id,
        key: &str,
        value: &str,
        at: &str,
    ) -> Result<PersistOutcome> {
        let conn = self.lock()?;
        let stored: Option<String> = conn
            .query_row(
                "SELECT env FROM pipelines WHERE id = ?1",
                [pipeline_id],
                |row| row.get(0),
            )
            .optional()?;
        let Some(stored) = stored else {
            return Ok(PersistOutcome::Missing);
        };
        let mut env: Vec<EnvVar> = serde_json::from_str(&stored)?;
        let outcome = persist_in(&mut env, key, value, at);
        if matches!(outcome, PersistOutcome::Saved { .. }) {
            conn.execute(
                "UPDATE pipelines SET env = ?1 WHERE id = ?2",
                params![serde_json::to_string(&env)?, pipeline_id],
            )?;
        }
        Ok(outcome)
    }

    // ---------- pipelines ----------
    pub fn list_pipelines(&self, mask_secrets: bool) -> Result<Vec<Pipeline>> {
        let conn = self.lock()?;
        let sql = format!("SELECT {PIPELINE_COLS} FROM pipelines ORDER BY name");
        let mut pipelines = query_pipelines(&conn, &sql, [])?;
        if mask_secrets {
            for p in &mut pipelines {
                mask_env(&mut p.env);
            }
        }
        Ok(pipelines)
    }

    pub fn get_pipeline(&self, id: Id, mask_secrets: bool) -> Result<Option<Pipeline>> {
        let conn = self.lock()?;
        let sql = format!("SELECT {PIPELINE_COLS} FROM pipelines WHERE id = ?1");
        let Some(mut p) = query_pipeline_opt(&conn, &sql, [id])? else {
            return Ok(None);
        };
        if mask_secrets {
            mask_env(&mut p.env);
        }
        Ok(Some(p))
    }

    pub fn create_pipeline(&self, input: &PipelineInput) -> Result<Pipeline> {
        let env = serde_json::to_string(&input.env).context("serializando env")?;
        let actions = serde_json::to_string(&input.actions).context("serializando actions")?;
        let on_failure =
            serde_json::to_string(&input.on_failure).context("serializando on_failure")?;
        let on_success =
            serde_json::to_string(&input.on_success).context("serializando on_success")?;
        let on_recovery =
            serde_json::to_string(&input.on_recovery).context("serializando on_recovery")?;
        let on_cancel =
            serde_json::to_string(&input.on_cancel).context("serializando on_cancel")?;
        let on_waiting =
            serde_json::to_string(&input.on_waiting).context("serializando on_waiting")?;
        let on_suppressed =
            serde_json::to_string(&input.on_suppressed).context("serializando on_suppressed")?;
        let extra = Extra::default().merge(input);
        let badge_key = crate::infra::random_key()?;
        let ts = now();
        let conn = self.lock()?;
        conn.execute(
            "INSERT INTO pipelines
                (project_id, name, branch, trigger, workdir, env, actions, on_failure, on_success,
                 created_at, updated_at, on_recovery, on_cancel, site_url, disabled, require_comment,
                  skip_queued, schedule, on_waiting, on_suppressed, timeout_secs, pause_after_failures,
                  badge_key)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19,
                     ?20, ?21, ?22)",
            params![
                input.project_id,
                input.name,
                input.branch,
                trigger_to_str(input.trigger),
                input.workdir,
                env,
                actions,
                on_failure,
                on_success,
                ts,
                on_recovery,
                on_cancel,
                extra.site_url,
                extra.disabled,
                extra.require_comment,
                extra.skip_queued,
                extra.schedule,
                on_waiting,
                on_suppressed,
                extra.timeout_secs.map(|secs| secs as i64),
                extra.pause_after_failures,
                badge_key,
            ],
        )?;
        Ok(Pipeline {
            id: conn.last_insert_rowid(),
            project_id: input.project_id,
            name: input.name.clone(),
            branch: input.branch.clone(),
            trigger: input.trigger,
            workdir: input.workdir.clone(),
            env: input.env.clone(),
            actions: input.actions.clone(),
            on_failure: input.on_failure.clone(),
            on_success: input.on_success.clone(),
            on_recovery: input.on_recovery.clone(),
            on_cancel: input.on_cancel.clone(),
            on_waiting: input.on_waiting.clone(),
            on_suppressed: input.on_suppressed.clone(),
            member_access: crate::pipelines::MemberAccess::Run,
            access: None,
            site_url: extra.site_url,
            disabled: extra.disabled,
            require_comment: extra.require_comment,
            skip_queued: extra.skip_queued,
            next_run_at: next_run(extra.schedule.as_deref()),
            schedule: extra.schedule,
            timeout_secs: extra.timeout_secs,
            pause_after_failures: extra.pause_after_failures,
            paused_at: None,
            paused_run_id: None,
            paused_run_number: None,
            paused_failures: None,
            consecutive_failures: 0,
            badge_key: None,
            created_at: ts.clone(),
            updated_at: ts,
        })
    }

    /// Chave do badge de um pipeline (para quem gerencia).
    pub fn badge_key(&self, id: Id) -> Result<Option<String>> {
        let conn = self.lock()?;
        Ok(conn
            .query_row(
                "SELECT badge_key FROM pipelines WHERE id = ?1",
                [id],
                |row| row.get::<_, Option<String>>(0),
            )
            .optional()?
            .flatten())
    }

    /// Chaves de todos os pipelines (lista do administrador), numa consulta so.
    pub fn badge_keys(&self) -> Result<HashMap<Id, String>> {
        let conn = self.lock()?;
        let mut stmt =
            conn.prepare("SELECT id, badge_key FROM pipelines WHERE badge_key IS NOT NULL")?;
        let keys = stmt
            .query_map([], |row| {
                Ok((row.get::<_, Id>(0)?, row.get::<_, String>(1)?))
            })?
            .collect::<rusqlite::Result<HashMap<_, _>>>()?;
        Ok(keys)
    }

    /// Troca a chave do badge; None = pipeline inexistente.
    pub fn regenerate_badge_key(&self, id: Id) -> Result<Option<String>> {
        let key = crate::infra::random_key()?;
        let conn = self.lock()?;
        let changed = conn.execute(
            "UPDATE pipelines SET badge_key = ?1 WHERE id = ?2",
            params![key, id],
        )?;
        Ok((changed > 0).then_some(key))
    }

    /// Rota publica: so o que o badge mostra, sem carregar variaveis nem acoes.
    pub fn badge_info(&self, key: &str) -> Result<Option<BadgeInfo>> {
        let conn = self.lock()?;
        Ok(conn
            .query_row(
                "SELECT id, name, disabled, paused_at IS NOT NULL FROM pipelines WHERE badge_key = ?1",
                [key],
                |row| {
                    Ok(BadgeInfo {
                        pipeline_id: row.get(0)?,
                        name: row.get(1)?,
                        disabled: row.get(2)?,
                        paused: row.get(3)?,
                    })
                },
            )
            .optional()?)
    }

    /// Atualiza. Env secreto com `value` vazio no input mantem o valor ja salvo. Numa transacao:
    /// trocar de projeto leva junto as execucoes da linha do tempo (e aplica a retencao no destino) e apaga as
    /// excecoes de permissao de quem nao e membro do projeto novo.
    pub fn update_pipeline(&self, id: Id, input: &PipelineInput) -> Result<Option<Pipeline>> {
        let mut conn = self.lock()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let sql = format!("SELECT {PIPELINE_COLS} FROM pipelines WHERE id = ?1");
        let Some(existing) = query_pipeline_opt(&tx, &sql, [id])? else {
            return Ok(None);
        };
        let env = merge_env(input, &existing.env);
        let env_json = serde_json::to_string(&env).context("serializando env")?;
        let actions_json = serde_json::to_string(&input.actions).context("serializando actions")?;
        let on_failure_json =
            serde_json::to_string(&input.on_failure).context("serializando on_failure")?;
        let on_success_json =
            serde_json::to_string(&input.on_success).context("serializando on_success")?;
        let on_recovery_json =
            serde_json::to_string(&input.on_recovery).context("serializando on_recovery")?;
        let on_cancel_json =
            serde_json::to_string(&input.on_cancel).context("serializando on_cancel")?;
        let on_waiting_json =
            serde_json::to_string(&input.on_waiting).context("serializando on_waiting")?;
        let on_suppressed =
            serde_json::to_string(&input.on_suppressed).context("serializando on_suppressed")?;
        let extra = Extra::from(&existing).merge(input);
        let ts = now();
        tx.execute(
            "UPDATE pipelines
                SET project_id = ?1, name = ?2, branch = ?3, trigger = ?4, workdir = ?5,
                    env = ?6, actions = ?7, on_failure = ?8, on_success = ?9, updated_at = ?10,
                    on_recovery = ?12, on_cancel = ?13, site_url = ?14, disabled = ?15,
                    require_comment = ?16, skip_queued = ?17, schedule = ?18, on_waiting = ?19,
                    on_suppressed = ?20, timeout_secs = ?21, pause_after_failures = ?22
              WHERE id = ?11",
            params![
                input.project_id,
                input.name,
                input.branch,
                trigger_to_str(input.trigger),
                input.workdir,
                env_json,
                actions_json,
                on_failure_json,
                on_success_json,
                ts,
                id,
                on_recovery_json,
                on_cancel_json,
                extra.site_url,
                extra.disabled,
                extra.require_comment,
                extra.skip_queued,
                extra.schedule,
                on_waiting_json,
                on_suppressed,
                extra.timeout_secs.map(|secs| secs as i64),
                extra.pause_after_failures,
            ],
        )?;
        if input.project_id != existing.project_id {
            // Excecoes de quem nao e membro do projeto novo ficariam orfas (e voltariam se a pessoa entrasse nele);
            // as de quem ja nao era membro do antigo sao orfas de antes.
            tx.execute(
                "DELETE FROM pipeline_permissions
                  WHERE pipeline_id = ?1
                    AND (user_id NOT IN (SELECT user_id FROM project_members WHERE project_id = ?2)
                         OR user_id NOT IN (SELECT user_id FROM project_members WHERE project_id = ?3))",
                params![id, input.project_id, existing.project_id],
            )?;
            tx.execute(
                "UPDATE activity SET project_id = ?1 WHERE pipeline_id = ?2",
                params![input.project_id, id],
            )?;
            crate::activity::store::prune(&tx, input.project_id)?;
        }
        tx.commit()?;
        Ok(Some(Pipeline {
            id,
            project_id: input.project_id,
            name: input.name.clone(),
            branch: input.branch.clone(),
            trigger: input.trigger,
            workdir: input.workdir.clone(),
            env,
            actions: input.actions.clone(),
            on_failure: input.on_failure.clone(),
            on_success: input.on_success.clone(),
            on_recovery: input.on_recovery.clone(),
            on_cancel: input.on_cancel.clone(),
            on_waiting: input.on_waiting.clone(),
            on_suppressed: input.on_suppressed.clone(),
            member_access: existing.member_access,
            access: None,
            site_url: extra.site_url,
            disabled: extra.disabled,
            require_comment: extra.require_comment,
            skip_queued: extra.skip_queued,
            next_run_at: next_run(extra.schedule.as_deref()),
            schedule: extra.schedule,
            timeout_secs: extra.timeout_secs,
            pause_after_failures: extra.pause_after_failures,
            paused_at: existing.paused_at,
            paused_run_id: existing.paused_run_id,
            paused_run_number: existing.paused_run_number,
            paused_failures: existing.paused_failures,
            consecutive_failures: existing.consecutive_failures,
            badge_key: None,
            created_at: existing.created_at,
            updated_at: ts,
        }))
    }

    /// Confere o estado atual antes de admitir push ou agendamento.
    pub(crate) fn allows_automatic_run(&self, id: Id) -> Result<bool> {
        let conn = self.lock()?;
        Ok(conn
            .query_row(
                "SELECT NOT disabled AND paused_at IS NULL FROM pipelines WHERE id = ?1",
                [id],
                |row| row.get(0),
            )
            .optional()?
            .unwrap_or(false))
    }

    /// Conta um resultado ja gravado. O runner usa a mesma logica na transacao de termino.
    #[cfg(test)]
    pub fn track_run_result(
        &self,
        pipeline_id: Id,
        run_id: Id,
        status: Status,
    ) -> Result<PauseChange> {
        let mut conn = self.lock()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let change = track_run_result(&tx, pipeline_id, run_id, status)?;
        tx.commit()?;
        Ok(change)
    }

    /// Retoma o disparo automatico e recomeca a contagem.
    pub fn resume_pipeline(&self, id: Id) -> Result<bool> {
        let mut conn = self.lock()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let changed = tx.execute(
            "UPDATE pipelines SET paused_at = NULL, paused_run_id = NULL, paused_failures = NULL,
                                  consecutive_failures = 0
              WHERE id = ?1 AND paused_at IS NOT NULL",
            [id],
        )?;
        tx.commit()?;
        Ok(changed > 0)
    }

    /// Apaga o pipeline e todo o seu historico. A API usa a versao que confere execucao ativa
    /// na mesma transacao (pipelines/api.rs); esta fica para os testes.
    #[cfg(test)]
    pub fn delete_pipeline(&self, id: Id) -> Result<bool> {
        let mut conn = self.lock()?;
        let tx = conn.transaction()?;
        tx.execute(
            "DELETE FROM logs WHERE run_id IN (SELECT id FROM runs WHERE pipeline_id = ?1)",
            [id],
        )?;
        tx.execute(
            "DELETE FROM run_steps WHERE run_id IN (SELECT id FROM runs WHERE pipeline_id = ?1)",
            [id],
        )?;
        tx.execute("DELETE FROM runs WHERE pipeline_id = ?1", [id])?;
        tx.execute(
            "DELETE FROM pipeline_permissions WHERE pipeline_id = ?1",
            [id],
        )?;
        let deleted = tx.execute("DELETE FROM pipelines WHERE id = ?1", [id])?;
        tx.commit()?;
        Ok(deleted > 0)
    }
}

/// Atualiza o contador e a pausa dentro da transacao do chamador.
pub(crate) fn track_run_result(
    conn: &Connection,
    pipeline_id: Id,
    run_id: Id,
    status: Status,
) -> Result<PauseChange> {
    match status {
        Status::Success => {
            conn.execute(
                "UPDATE pipelines SET consecutive_failures = 0 WHERE id = ?1",
                [pipeline_id],
            )?;
            let resumed = conn.execute(
                "UPDATE pipelines SET paused_at = NULL, paused_run_id = NULL, paused_failures = NULL
                  WHERE id = ?1 AND paused_at IS NOT NULL",
                [pipeline_id],
            )?;
            if resumed > 0 {
                return Ok(PauseChange::Resumed);
            }
        }
        Status::Failed => {
            let paused: Option<u32> = conn
                .query_row(
                    "UPDATE pipelines SET consecutive_failures = MIN(consecutive_failures + 1, 4294967295)
                      WHERE id = ?1
                  RETURNING CASE WHEN pause_after_failures > 0 AND paused_at IS NULL
                                       AND consecutive_failures >= pause_after_failures
                                 THEN consecutive_failures END",
                    [pipeline_id],
                    |row| row.get(0),
                )
                .optional()?
                .flatten();
            if let Some(failures) = paused {
                conn.execute(
                    "UPDATE pipelines SET paused_at = ?1, paused_run_id = ?2, paused_failures = ?3
                      WHERE id = ?4",
                    params![now(), run_id, failures, pipeline_id],
                )?;
                return Ok(PauseChange::Paused { failures });
            }
        }
        _ => {}
    }
    Ok(PauseChange::Unchanged)
}

struct PipelineColumns {
    id: Id,
    project_id: Id,
    name: String,
    branch: String,
    trigger: String,
    workdir: String,
    env: String,
    actions: String,
    on_failure: String,
    on_success: String,
    created_at: String,
    updated_at: String,
    on_recovery: String,
    on_cancel: String,
    site_url: Option<String>,
    disabled: bool,
    require_comment: bool,
    skip_queued: bool,
    schedule: Option<String>,
    on_waiting: String,
    member_access: String,
    on_suppressed: String,
    timeout_secs: Option<i64>,
    pause_after_failures: u32,
    paused_at: Option<String>,
    paused_run_id: Option<Id>,
    paused_run_number: Option<i64>,
    paused_failures: Option<u32>,
    consecutive_failures: u32,
}

impl PipelineColumns {
    fn read(row: &rusqlite::Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            id: row.get(0)?,
            project_id: row.get(1)?,
            name: row.get(2)?,
            branch: row.get(3)?,
            trigger: row.get(4)?,
            workdir: row.get(5)?,
            env: row.get(6)?,
            actions: row.get(7)?,
            on_failure: row.get(8)?,
            on_success: row.get(9)?,
            created_at: row.get(10)?,
            updated_at: row.get(11)?,
            on_recovery: row.get(12)?,
            on_cancel: row.get(13)?,
            site_url: row.get(14)?,
            disabled: row.get(15)?,
            require_comment: row.get(16)?,
            skip_queued: row.get(17)?,
            schedule: row.get(18)?,
            on_waiting: row.get(19)?,
            member_access: row.get(20)?,
            on_suppressed: row.get(21)?,
            timeout_secs: row.get(22)?,
            pause_after_failures: row.get("pause_after_failures")?,
            paused_at: row.get("paused_at")?,
            paused_run_id: row.get("paused_run_id")?,
            paused_run_number: row.get("paused_run_number")?,
            paused_failures: row.get("paused_failures")?,
            consecutive_failures: row.get("consecutive_failures")?,
        })
    }

    fn into_pipeline(self) -> Result<Pipeline> {
        Ok(Pipeline {
            id: self.id,
            project_id: self.project_id,
            name: self.name,
            branch: self.branch,
            trigger: trigger_from_str(&self.trigger),
            workdir: self.workdir,
            env: serde_json::from_str(&self.env).context("pipelines.env JSON invalido")?,
            actions: serde_json::from_str(&self.actions)
                .context("pipelines.actions JSON invalido")?,
            on_failure: serde_json::from_str(&self.on_failure)
                .context("pipelines.on_failure JSON invalido")?,
            on_success: serde_json::from_str(&self.on_success)
                .context("pipelines.on_success JSON invalido")?,
            on_recovery: serde_json::from_str(&self.on_recovery)
                .context("pipelines.on_recovery JSON invalido")?,
            on_cancel: serde_json::from_str(&self.on_cancel)
                .context("pipelines.on_cancel JSON invalido")?,
            on_waiting: serde_json::from_str(&self.on_waiting)
                .context("pipelines.on_waiting JSON invalido")?,
            on_suppressed: serde_json::from_str(&self.on_suppressed)
                .context("pipelines.on_suppressed JSON invalido")?,
            member_access: crate::pipelines::MemberAccess::parse(&self.member_access)
                .unwrap_or_default(),
            access: None,
            site_url: self.site_url,
            disabled: self.disabled,
            require_comment: self.require_comment,
            skip_queued: self.skip_queued,
            next_run_at: next_run(self.schedule.as_deref()),
            schedule: self.schedule,
            timeout_secs: self
                .timeout_secs
                .and_then(|secs| u64::try_from(secs).ok())
                .filter(|secs| *secs > 0),
            pause_after_failures: self.pause_after_failures,
            paused_at: self.paused_at,
            paused_run_id: self.paused_run_id,
            paused_run_number: self.paused_run_number,
            paused_failures: self.paused_failures,
            consecutive_failures: self.consecutive_failures,
            badge_key: None,
            created_at: self.created_at,
            updated_at: self.updated_at,
        })
    }
}

fn query_pipelines(
    conn: &rusqlite::Connection,
    sql: &str,
    params: impl rusqlite::Params,
) -> Result<Vec<Pipeline>> {
    let mut stmt = conn.prepare(sql)?;
    let rows = stmt.query_map(params, PipelineColumns::read)?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row?.into_pipeline()?);
    }
    Ok(out)
}

fn query_pipeline_opt(
    conn: &rusqlite::Connection,
    sql: &str,
    params: impl rusqlite::Params,
) -> Result<Option<Pipeline>> {
    let mut stmt = conn.prepare(sql)?;
    let row = stmt.query_row(params, PipelineColumns::read).optional()?;
    row.map(PipelineColumns::into_pipeline).transpose()
}

fn trigger_to_str(trigger: TriggerMode) -> &'static str {
    match trigger {
        TriggerMode::Manual => "manual",
        TriggerMode::OnPush => "on_push",
    }
}

fn trigger_from_str(s: &str) -> TriggerMode {
    match s {
        "on_push" | "onpush" | "push" => TriggerMode::OnPush,
        _ => TriggerMode::Manual,
    }
}

fn mask_env(env: &mut [EnvVar]) {
    for var in env {
        if var.secret {
            var.value.clear();
        }
    }
}

/// Env secreto com valor vazio mantem o valor salvo da mesma key.
fn merge_env(input: &PipelineInput, saved: &[EnvVar]) -> Vec<EnvVar> {
    input
        .env
        .iter()
        .cloned()
        .map(|mut var| {
            if let Some(old) = retained_env(&var, saved, EnvScope::Pipeline) {
                var.value = retained_value(&var, old);
            }
            let previous = saved.iter().find(|old| old.key == var.key);
            keep_persisted(&mut var, previous);
            var
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::infra::db::test_support::*;

    use crate::runs::Run;

    fn pipeline_com_limite(db: &Db, limite: u32) -> Pipeline {
        let mut input = pipeline_input("Loja");
        input.pause_after_failures = Some(limite);
        db.create_pipeline(&input).unwrap()
    }

    fn novo_run(db: &Db, p: &Pipeline) -> Run {
        db.create_run(p, "manual", None, None, None).unwrap()
    }

    fn terminar(db: &Db, run: &Run, status: Status) -> PauseChange {
        db.set_run_status(run.id, status).unwrap();
        db.track_run_result(run.pipeline_id, run.id, status)
            .unwrap()
    }

    #[test]
    fn pausa_apos_falhas_seguidas_e_retoma() {
        let db = test_db();
        let p = pipeline_com_limite(&db, 2);
        assert_eq!(
            terminar(&db, &novo_run(&db, &p), Status::Failed),
            PauseChange::Unchanged
        );
        assert_eq!(
            terminar(&db, &novo_run(&db, &p), Status::Cancelled),
            PauseChange::Unchanged
        );
        let pausa = novo_run(&db, &p);
        assert_eq!(
            terminar(&db, &pausa, Status::Failed),
            PauseChange::Paused { failures: 2 }
        );
        let pausado = db.get_pipeline(p.id, false).unwrap().unwrap();
        assert!(pausado.paused_at.is_some());
        assert_eq!(pausado.paused_run_id, Some(pausa.id));
        assert_eq!(pausado.paused_run_number, Some(3));
        assert_eq!(pausado.paused_failures, Some(2));
        assert_eq!(
            terminar(&db, &novo_run(&db, &p), Status::Failed),
            PauseChange::Unchanged
        );
        let outra_falha = db.get_pipeline(p.id, false).unwrap().unwrap();
        assert_eq!(outra_falha.consecutive_failures, 3);
        assert_eq!(outra_falha.paused_at, pausado.paused_at);
        assert_eq!(outra_falha.paused_run_id, pausado.paused_run_id);
        assert_eq!(outra_falha.paused_failures, pausado.paused_failures);

        assert!(db.resume_pipeline(p.id).unwrap());
        assert!(!db.resume_pipeline(p.id).unwrap());
        assert_eq!(
            terminar(&db, &novo_run(&db, &p), Status::Failed),
            PauseChange::Unchanged
        );
        assert_eq!(
            terminar(&db, &novo_run(&db, &p), Status::Failed),
            PauseChange::Paused { failures: 2 }
        );
        assert_eq!(
            terminar(&db, &novo_run(&db, &p), Status::Success),
            PauseChange::Resumed
        );
        let retomado = db.get_pipeline(p.id, false).unwrap().unwrap();
        assert_eq!(retomado.updated_at, p.updated_at);
        assert_eq!(retomado.consecutive_failures, 0);
        assert_eq!(retomado.paused_at, None);
        assert_eq!(retomado.paused_run_id, None);
        assert_eq!(retomado.paused_run_number, None);
        assert_eq!(retomado.paused_failures, None);
    }

    #[test]
    fn limite_zero_nunca_pausa() {
        let db = test_db();
        let p = pipeline_com_limite(&db, 0);
        for _ in 0..5 {
            assert_eq!(
                terminar(&db, &novo_run(&db, &p), Status::Failed),
                PauseChange::Unchanged
            );
        }
        let p = db.get_pipeline(p.id, false).unwrap().unwrap();
        assert_eq!(p.consecutive_failures, 5);
        assert_eq!(p.paused_at, None);
    }

    #[test]
    fn contagem_segue_a_ordem_de_termino() {
        let db = test_db();
        let p = pipeline_com_limite(&db, 2);
        let antigo = novo_run(&db, &p);
        let novo = novo_run(&db, &p);
        assert_eq!(terminar(&db, &novo, Status::Failed), PauseChange::Unchanged);
        assert_eq!(
            terminar(&db, &antigo, Status::Failed),
            PauseChange::Paused { failures: 2 }
        );
        assert_eq!(
            db.get_pipeline(p.id, false).unwrap().unwrap().paused_run_id,
            Some(antigo.id)
        );

        let p = pipeline_com_limite(&db, 2);
        for status in [Status::Failed, Status::Success, Status::Failed] {
            assert_eq!(
                terminar(&db, &novo_run(&db, &p), status),
                PauseChange::Unchanged
            );
        }
        assert_eq!(
            db.get_pipeline(p.id, false)
                .unwrap()
                .unwrap()
                .consecutive_failures,
            1
        );
    }

    #[test]
    fn retomar_conta_falha_de_run_ja_criado() {
        let db = test_db();
        let p = pipeline_com_limite(&db, 1);
        assert_eq!(
            terminar(&db, &novo_run(&db, &p), Status::Failed),
            PauseChange::Paused { failures: 1 }
        );
        let pendente = novo_run(&db, &p);
        assert!(db.resume_pipeline(p.id).unwrap());
        assert_eq!(
            terminar(&db, &pendente, Status::Failed),
            PauseChange::Paused { failures: 1 }
        );
    }

    #[test]
    fn run_interrompido_soma_na_contagem() {
        let db = test_db();
        let p = pipeline_com_limite(&db, 2);
        assert_eq!(
            terminar(&db, &novo_run(&db, &p), Status::Failed),
            PauseChange::Unchanged
        );
        let interrompido = novo_run(&db, &p);
        db.set_run_status(interrompido.id, Status::Running).unwrap();
        let na_fila = novo_run(&db, &p);
        assert_eq!(db.fail_interrupted_runs().unwrap(), 2);
        assert_eq!(
            db.get_run(interrompido.id).unwrap().unwrap().status,
            Status::Failed
        );
        assert_eq!(
            db.get_run(na_fila.id).unwrap().unwrap().status,
            Status::Cancelled
        );
        let p = db.get_pipeline(p.id, false).unwrap().unwrap();
        assert_eq!(p.paused_at, None);
        assert_eq!(p.consecutive_failures, 2);
        assert_eq!(
            terminar(&db, &novo_run(&db, &p), Status::Failed),
            PauseChange::Paused { failures: 3 }
        );
    }

    #[test]
    fn put_sem_pause_after_failures_mantem_valor_e_nao_mexe_na_pausa() {
        let db = test_db();
        let p = pipeline_com_limite(&db, 3);
        for _ in 0..3 {
            terminar(&db, &novo_run(&db, &p), Status::Failed);
        }
        let pausado = db.get_pipeline(p.id, false).unwrap().unwrap();
        let mut input = pipeline_input("Loja");
        let editado = db.update_pipeline(p.id, &input).unwrap().unwrap();
        assert_eq!(editado.pause_after_failures, 3);
        assert!(editado.paused_at.is_some());
        assert_eq!(editado.paused_at, pausado.paused_at);

        input.pause_after_failures = Some(0);
        let editado = db.update_pipeline(p.id, &input).unwrap().unwrap();
        assert_eq!(editado.pause_after_failures, 0);
        assert_eq!(editado.paused_at, pausado.paused_at);
        assert_eq!(editado.consecutive_failures, 3);
    }

    #[test]
    fn campos_do_pacote1_sao_mantidos_quando_ausentes() {
        let db = test_db();
        let mut input = pipeline_input("P");
        input.site_url = Some(" https://loja.exemplo.com ".into());
        input.disabled = Some(true);
        input.require_comment = Some(true);
        input.skip_queued = Some(true);
        input.schedule = Some("0 3 * * *".into());
        let created = db.create_pipeline(&input).unwrap();
        assert_eq!(
            created.site_url.as_deref(),
            Some("https://loja.exemplo.com")
        );
        assert!(created.next_run_at.is_some());

        // Tela antiga / mover acao: PUT sem os campos novos nao muda nada.
        let updated = db
            .update_pipeline(created.id, &pipeline_input("P2"))
            .unwrap()
            .unwrap();
        assert_eq!(updated.name, "P2");
        assert_eq!(
            updated.site_url.as_deref(),
            Some("https://loja.exemplo.com")
        );
        assert!(updated.disabled && updated.require_comment && updated.skip_queued);
        assert_eq!(updated.schedule.as_deref(), Some("0 3 * * *"));
        let read = db.get_pipeline(created.id, true).unwrap().unwrap();
        assert_eq!(read.schedule.as_deref(), Some("0 3 * * *"));
        assert!(read.disabled);

        // Texto vazio apaga; bool explicito troca.
        let mut clear = pipeline_input("P2");
        clear.site_url = Some(String::new());
        clear.schedule = Some("  ".into());
        clear.disabled = Some(false);
        let cleared = db.update_pipeline(created.id, &clear).unwrap().unwrap();
        assert_eq!(cleared.site_url, None);
        assert_eq!(cleared.schedule, None);
        assert_eq!(cleared.next_run_at, None);
        assert!(!cleared.disabled);
        assert!(cleared.require_comment);
    }

    #[test]
    fn tempo_limite_do_pipeline_mantido_e_removido() {
        let db = test_db();
        let mut input = pipeline_input("Loja");
        input.timeout_secs = Some(600);
        let created = db.create_pipeline(&input).unwrap();
        assert_eq!(created.timeout_secs, Some(600));
        let read = db.get_pipeline(created.id, false).unwrap().unwrap();
        assert_eq!(read.timeout_secs, Some(600));

        // Ausente: mantem o gravado.
        let kept = db
            .update_pipeline(created.id, &pipeline_input("Loja"))
            .unwrap()
            .unwrap();
        assert_eq!(kept.timeout_secs, Some(600));
        let read = db.get_pipeline(created.id, false).unwrap().unwrap();
        assert_eq!(read.timeout_secs, Some(600));

        // Zero remove o limite.
        let mut clear = pipeline_input("Loja");
        clear.timeout_secs = Some(0);
        let cleared = db.update_pipeline(created.id, &clear).unwrap().unwrap();
        assert_eq!(cleared.timeout_secs, None);
        let read = db.get_pipeline(created.id, false).unwrap().unwrap();
        assert_eq!(read.timeout_secs, None);

        // Valor novo troca.
        let mut change = pipeline_input("Loja");
        change.timeout_secs = Some(30);
        let changed = db.update_pipeline(created.id, &change).unwrap().unwrap();
        assert_eq!(changed.timeout_secs, Some(30));
        let listed = db.list_pipelines(false).unwrap();
        assert_eq!(listed[0].timeout_secs, Some(30));

        // Criar sem o campo: sem limite.
        let plain = db.create_pipeline(&pipeline_input("Outro")).unwrap();
        assert_eq!(plain.timeout_secs, None);
    }

    #[test]
    fn pipeline_crud() {
        let db = test_db();
        let created = db.create_pipeline(&pipeline_input("Alpha")).unwrap();
        assert!(created.id > 0);
        assert_eq!(created.name, "Alpha");
        assert_eq!(created.trigger, TriggerMode::Manual);
        assert_eq!(created.member_access, crate::pipelines::MemberAccess::Run);
        assert!(!created.created_at.is_empty());
        assert_eq!(created.created_at, created.updated_at);

        let got = db.get_pipeline(created.id, false).unwrap().unwrap();
        assert_eq!(got, created);

        let listed = db.list_pipelines(false).unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0], created);

        // ordenado por name
        db.create_pipeline(&pipeline_input("Beta")).unwrap();
        db.create_pipeline(&pipeline_input("Aaa")).unwrap();
        let names: Vec<String> = db
            .list_pipelines(false)
            .unwrap()
            .into_iter()
            .map(|p| p.name)
            .collect();
        assert_eq!(names, vec!["Aaa", "Alpha", "Beta"]);

        // update
        let mut upd = pipeline_input("Alpha Renomeado");
        upd.branch = "release".into();
        upd.trigger = TriggerMode::OnPush;
        let updated = db.update_pipeline(created.id, &upd).unwrap().unwrap();
        assert_eq!(updated.id, created.id);
        assert_eq!(updated.name, "Alpha Renomeado");
        assert_eq!(updated.branch, "release");
        assert_eq!(updated.trigger, TriggerMode::OnPush);
        assert_eq!(updated.created_at, created.created_at);
        assert!(updated.updated_at >= created.updated_at);
        let from_db = db.get_pipeline(created.id, false).unwrap().unwrap();
        assert_eq!(from_db, updated);

        // delete
        assert!(db.delete_pipeline(created.id).unwrap());
        assert!(db.get_pipeline(created.id, false).unwrap().is_none());
        assert!(!db.delete_pipeline(created.id).unwrap());
        assert!(!db.delete_pipeline(99_999).unwrap());
        assert!(
            db.update_pipeline(99_999, &pipeline_input("x"))
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn delete_pipeline_apaga_historico() {
        let db = test_db();
        let p = db
            .create_pipeline(&pipeline_input("Com historico"))
            .unwrap();
        let run = db.create_run(&p, "manual", None, None, None).unwrap();
        db.append_log(&LogLine {
            run_id: run.id,
            step: 0,
            seq: 0,
            stream: "out".into(),
            text: "oi".into(),
            ts: now(),
        })
        .unwrap();

        assert!(db.delete_pipeline(p.id).unwrap());
        assert!(db.get_run(run.id).unwrap().is_none());
        assert!(db.get_logs(run.id, 0, 0).unwrap().is_empty());
        assert!(db.list_runs(None, 100).unwrap().is_empty());
    }

    #[test]
    fn mascara_de_segredo() {
        let db = test_db();
        let mut inp = pipeline_input("Segredos");
        inp.env = vec![
            EnvVar {
                key: "TOKEN".into(),
                value: "abc".into(),
                secret: true,
                ..Default::default()
            },
            EnvVar {
                key: "PLAIN".into(),
                value: "123".into(),
                secret: false,
                ..Default::default()
            },
        ];
        let p = db.create_pipeline(&inp).unwrap();
        // create devolve sempre o valor real
        assert_eq!(p.env[0].value, "abc");

        let masked = db.get_pipeline(p.id, true).unwrap().unwrap();
        assert_eq!(masked.env[0].value, "");
        assert_eq!(masked.env[1].value, "123");

        let listed_masked = db.list_pipelines(true).unwrap();
        assert_eq!(listed_masked[0].env[0].value, "");
        assert_eq!(listed_masked[0].env[1].value, "123");

        let real = db.get_pipeline(p.id, false).unwrap().unwrap();
        assert_eq!(real.env[0].value, "abc");
        let listed_real = db.list_pipelines(false).unwrap();
        assert_eq!(listed_real[0].env[0].value, "abc");
    }

    #[test]
    fn update_segredo_vazio_mantem_e_valor_novo_substitui() {
        let db = test_db();
        let mut inp = pipeline_input("Segredo");
        inp.env = vec![EnvVar {
            key: "TOKEN".into(),
            value: "s3cr3t".into(),
            secret: true,
            ..Default::default()
        }];
        let p = db.create_pipeline(&inp).unwrap();

        // valor vazio no input mantem o salvo
        let mut upd = pipeline_input("Segredo 2");
        upd.env = vec![EnvVar {
            key: "TOKEN".into(),
            value: String::new(),
            secret: true,
            ..Default::default()
        }];
        let p2 = db.update_pipeline(p.id, &upd).unwrap().unwrap();
        assert_eq!(p2.name, "Segredo 2");
        assert_eq!(p2.env[0].value, "s3cr3t");

        // valor novo substitui
        upd.env[0].value = "novo".into();
        let p3 = db.update_pipeline(p.id, &upd).unwrap().unwrap();
        assert_eq!(p3.env[0].value, "novo");
        let from_db = db.get_pipeline(p.id, false).unwrap().unwrap();
        assert_eq!(from_db.env[0].value, "novo");

        // segredo com valor vazio e key inexistente fica vazio
        upd.env = vec![EnvVar {
            key: "OUTRO".into(),
            value: String::new(),
            secret: true,
            ..Default::default()
        }];
        let p4 = db.update_pipeline(p.id, &upd).unwrap().unwrap();
        assert_eq!(p4.env[0].value, "");
    }

    #[test]
    fn on_failure_e_on_success_ida_e_volta() {
        let db = test_db();
        let mut inp = pipeline_input("Hooks");
        inp.on_failure = vec![
            teams_action("avisa falha", "https://example.test/hook"),
            action("limpa"),
        ];
        inp.on_success = vec![telegram_action("avisa ok", "123:abc", "-100123456")];
        inp.on_waiting = vec![teams_action(
            "avisa aprovação",
            "https://example.test/waiting",
        )];
        inp.on_suppressed = vec![action("avisa erro ignorado")];

        let created = db.create_pipeline(&inp).unwrap();
        assert_eq!(created.on_failure, inp.on_failure);
        assert_eq!(created.on_success, inp.on_success);
        assert_eq!(created.on_waiting, inp.on_waiting);
        assert_eq!(created.on_suppressed, inp.on_suppressed);
        // Os campos novos da Action passam pelo JSON.
        assert_eq!(created.on_failure[0].kind, ActionKind::Teams);
        assert_eq!(
            created.on_failure[0].url.as_deref(),
            Some("https://example.test/hook")
        );
        assert_eq!(created.on_success[0].kind, ActionKind::Telegram);
        assert_eq!(created.on_success[0].token.as_deref(), Some("123:abc"));
        assert_eq!(created.on_success[0].chat_id.as_deref(), Some("-100123456"));

        let got = db.get_pipeline(created.id, false).unwrap().unwrap();
        assert_eq!(got.on_failure, inp.on_failure);
        assert_eq!(got.on_success, inp.on_success);
        assert_eq!(got.on_waiting, inp.on_waiting);
        assert_eq!(got.on_suppressed, inp.on_suppressed);

        let listed = db.list_pipelines(false).unwrap();
        assert_eq!(listed[0].on_failure, inp.on_failure);
        assert_eq!(listed[0].on_success, inp.on_success);
        assert_eq!(listed[0].on_waiting, inp.on_waiting);
        assert_eq!(listed[0].on_suppressed, inp.on_suppressed);

        // Update troca os grupos.
        let mut upd = pipeline_input("Hooks 2");
        upd.on_failure = vec![telegram_action("outra falha", "9:zzz", "42")];
        upd.on_success = vec![
            teams_action("outro ok", "https://example.test/ok2"),
            action("resumo"),
        ];
        upd.on_suppressed = vec![action("outro aviso de erro ignorado")];
        let updated = db.update_pipeline(created.id, &upd).unwrap().unwrap();
        assert_eq!(updated.on_failure, upd.on_failure);
        assert_eq!(updated.on_success, upd.on_success);
        assert_eq!(updated.on_waiting, upd.on_waiting);
        assert_eq!(updated.on_suppressed, upd.on_suppressed);
        let from_db = db.get_pipeline(created.id, false).unwrap().unwrap();
        assert_eq!(from_db, updated);
        assert_eq!(from_db.on_failure[0].kind, ActionKind::Telegram);
        assert_eq!(from_db.on_success[0].kind, ActionKind::Teams);

        // update com listas vazias limpa os grupos
        let cleared = db
            .update_pipeline(created.id, &pipeline_input("Hooks 3"))
            .unwrap()
            .unwrap();
        assert!(cleared.on_failure.is_empty());
        assert!(cleared.on_success.is_empty());
        assert!(cleared.on_waiting.is_empty());
        assert!(cleared.on_suppressed.is_empty());
        let from_db = db.get_pipeline(created.id, false).unwrap().unwrap();
        assert!(from_db.on_failure.is_empty());
        assert!(from_db.on_success.is_empty());
        assert!(from_db.on_waiting.is_empty());
        assert!(from_db.on_suppressed.is_empty());
    }

    #[test]
    fn pipeline_grava_e_le_project_id() {
        let db = test_db();
        let a = db.create_project(&project_input("A", vec![])).unwrap();
        let b = db.create_project(&project_input("B", vec![])).unwrap();

        let mut inp = pipeline_input("Com projeto");
        inp.project_id = a.id;
        let created = db.create_pipeline(&inp).unwrap();
        assert_eq!(created.project_id, a.id);
        assert_eq!(
            db.get_pipeline(created.id, false)
                .unwrap()
                .unwrap()
                .project_id,
            a.id
        );
        assert_eq!(db.list_pipelines(false).unwrap()[0].project_id, a.id);

        let mut upd = pipeline_input("Mudou de projeto");
        upd.project_id = b.id;
        let updated = db.update_pipeline(created.id, &upd).unwrap().unwrap();
        assert_eq!(updated.project_id, b.id);
        let from_db = db.get_pipeline(created.id, false).unwrap().unwrap();
        assert_eq!(from_db.project_id, b.id);
        assert_eq!(from_db, updated);
    }

    #[test]
    fn mudar_de_projeto_apaga_excecoes_de_quem_nao_e_membro_do_novo() {
        let db = test_db();
        let alice = db.create_user(&user_input("alice", "Alice"), "h").unwrap();
        let bob = db.create_user(&user_input("bob", "Bob"), "h").unwrap();
        let carol = db.create_user(&user_input("carol", "Carol"), "h").unwrap();
        let a = db
            .create_project(&project_input("A", vec![alice.id, bob.id]))
            .unwrap();
        let b = db
            .create_project(&project_input("B", vec![alice.id, carol.id]))
            .unwrap();
        let mut input = pipeline_input("Deploy");
        input.project_id = a.id;
        let pipeline = db.create_pipeline(&input).unwrap();
        let exceptions = || -> Vec<(Id, String)> {
            let conn = db.lock().unwrap();
            let mut stmt = conn
                .prepare(
                    "SELECT user_id, level FROM pipeline_permissions
                      WHERE pipeline_id = ?1 ORDER BY user_id",
                )
                .unwrap();
            stmt.query_map([pipeline.id], |row| Ok((row.get(0)?, row.get(1)?)))
                .unwrap()
                .collect::<rusqlite::Result<_>>()
                .unwrap()
        };
        // carol nao e membro de A: excecao orfa gravada antes da correcao.
        for (user_id, level) in [(alice.id, "view"), (bob.id, "none"), (carol.id, "run")] {
            db.lock()
                .unwrap()
                .execute(
                    "INSERT INTO pipeline_permissions (pipeline_id, user_id, level)
                     VALUES (?1, ?2, ?3)",
                    params![pipeline.id, user_id, level],
                )
                .unwrap();
        }
        // Mesmo projeto: nada muda.
        input.name = "Deploy 2".into();
        db.update_pipeline(pipeline.id, &input).unwrap().unwrap();
        assert_eq!(exceptions().len(), 3);

        input.project_id = b.id;
        db.update_pipeline(pipeline.id, &input).unwrap().unwrap();
        assert_eq!(exceptions(), [(alice.id, "view".to_owned())]);
    }

    fn persistent_env(key: &str, value: &str, secret: bool) -> EnvVar {
        EnvVar {
            key: key.into(),
            value: value.into(),
            secret,
            persistent: true,
            ..Default::default()
        }
    }

    #[test]
    fn persist_pipeline_var_grava_e_devolve_anterior() {
        let db = test_db();
        let mut inp = pipeline_input("Contador");
        inp.env.push(persistent_env("CONTADOR", "41", false));
        inp.env.push(persistent_env("TOKEN", "abc", true));
        let created = db.create_pipeline(&inp).unwrap();
        let old = "2000-01-01T00:00:00+00:00";
        db.lock()
            .unwrap()
            .execute(
                "UPDATE pipelines SET updated_at = ?1 WHERE id = ?2",
                params![old, created.id],
            )
            .unwrap();
        let at = "2026-01-02T03:04:05-03:00";

        assert_eq!(
            db.persist_pipeline_var(created.id, "contador", "42", at)
                .unwrap(),
            PersistOutcome::Saved {
                previous: "41".into(),
                secret: false
            }
        );
        assert_eq!(
            db.persist_pipeline_var(created.id, "TOKEN", "def", at)
                .unwrap(),
            PersistOutcome::Saved {
                previous: "abc".into(),
                secret: true
            }
        );
        let saved = db.get_pipeline(created.id, false).unwrap().unwrap();
        let var = &saved.env[1];
        assert_eq!(
            (
                var.key.as_str(),
                var.value.as_str(),
                var.persist_rev,
                var.persisted_at.as_deref()
            ),
            ("CONTADOR", "42", 1, Some(at))
        );
        assert_eq!(saved.env[2].value, "def");
        assert_eq!(saved.env[0], created.env[0]);
        assert_eq!(saved.updated_at, old);

        assert_eq!(
            db.persist_pipeline_var(created.id, "PLAIN", "2", at)
                .unwrap(),
            PersistOutcome::Missing
        );
        assert_eq!(
            db.persist_pipeline_var(99_999, "CONTADOR", "1", at)
                .unwrap(),
            PersistOutcome::Missing
        );
        let after = db.get_pipeline(created.id, false).unwrap().unwrap();
        assert_eq!(after.env, saved.env);
    }

    #[test]
    fn update_pipeline_mantem_valor_persistido_com_tela_antiga() {
        let db = test_db();
        let mut inp = pipeline_input("Contador");
        inp.env = vec![persistent_env("CONTADOR", "1", false)];
        let created = db.create_pipeline(&inp).unwrap();
        let at = "2026-01-02T03:04:05-03:00";
        db.persist_pipeline_var(created.id, "CONTADOR", "2", at)
            .unwrap();

        // Tela aberta antes da gravacao (persist_rev 0): fica o valor da execucao.
        inp.env[0].value = "10".into();
        let updated = db.update_pipeline(created.id, &inp).unwrap().unwrap();
        let var = &updated.env[0];
        assert_eq!(
            (
                var.value.as_str(),
                var.persist_rev,
                var.persisted_at.as_deref()
            ),
            ("2", 1, Some(at))
        );

        // Tela atualizada: o admin troca o valor.
        inp.env[0].persist_rev = 1;
        let updated = db.update_pipeline(created.id, &inp).unwrap().unwrap();
        assert_eq!(
            (updated.env[0].value.as_str(), updated.env[0].persist_rev),
            ("10", 1)
        );

        // Versao e data enviadas nunca sao gravadas.
        inp.env[0].value = "11".into();
        inp.env[0].persist_rev = 9;
        inp.env[0].persisted_at = Some("2030-01-01T00:00:00+00:00".into());
        db.update_pipeline(created.id, &inp).unwrap().unwrap();
        let from_db = db.get_pipeline(created.id, false).unwrap().unwrap();
        let var = &from_db.env[0];
        assert_eq!(
            (
                var.value.as_str(),
                var.persist_rev,
                var.persisted_at.as_deref()
            ),
            ("10", 1, Some(at))
        );
    }
}

/// Campos do pacote 1 (link, desligado, comentario, fila esperta, agendamento) e tempo limite da
/// execucao. No input, None = mantem o valor atual; texto vazio (ou tempo limite 0) = apaga.
#[derive(Default)]
struct Extra {
    site_url: Option<String>,
    disabled: bool,
    require_comment: bool,
    skip_queued: bool,
    schedule: Option<String>,
    timeout_secs: Option<u64>,
    pause_after_failures: u32,
}

impl Extra {
    fn from(p: &Pipeline) -> Self {
        Self {
            site_url: p.site_url.clone(),
            disabled: p.disabled,
            require_comment: p.require_comment,
            skip_queued: p.skip_queued,
            schedule: p.schedule.clone(),
            timeout_secs: p.timeout_secs,
            pause_after_failures: p.pause_after_failures,
        }
    }

    fn merge(mut self, input: &PipelineInput) -> Self {
        let text = |value: &str| {
            let value = value.trim();
            (!value.is_empty()).then(|| value.to_owned())
        };
        if let Some(url) = &input.site_url {
            self.site_url = text(url);
        }
        if let Some(schedule) = &input.schedule {
            self.schedule = text(schedule);
        }
        self.disabled = input.disabled.unwrap_or(self.disabled);
        self.require_comment = input.require_comment.unwrap_or(self.require_comment);
        self.skip_queued = input.skip_queued.unwrap_or(self.skip_queued);
        if let Some(secs) = input.timeout_secs {
            self.timeout_secs = (secs > 0).then_some(secs);
        }
        self.pause_after_failures = input
            .pause_after_failures
            .unwrap_or(self.pause_after_failures);
        self
    }
}

/// Proxima execucao agendada (ISO 8601 com o fuso do servidor), para a tela mostrar.
fn next_run(schedule: Option<&str>) -> Option<String> {
    crate::pipelines::schedule::next_after(schedule?, chrono::Local::now())
        .map(|at| at.to_rfc3339())
}
