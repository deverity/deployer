//! Execucoes, passos, logs e changeset no banco.

use crate::infra::db::Db;
use crate::infra::{Id, now};
use crate::pipelines::store::{PauseChange, track_run_result};
use crate::pipelines::{Pipeline, StepGroup};
use crate::runs::{Changeset, LogLine, Run, RunStep, RunValue, RunVar, Status};
use anyhow::{Context, Result, anyhow};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use std::collections::HashMap;

fn write_run_status(conn: &Connection, run_id: Id, status: Status) -> Result<()> {
    conn.execute(
        "UPDATE runs
            SET status = ?1,
                started_at = CASE WHEN ?1 = 'running' AND started_at IS NULL THEN ?2 ELSE started_at END,
                finished_at = CASE WHEN ?3 THEN ?2 ELSE finished_at END
          WHERE id = ?4",
        params![status.as_str(), now(), status.is_final(), run_id],
    )?;
    Ok(())
}

const RUN_COLS: &str = "id, pipeline_id, number, status, trigger, triggered_by, commit_sha, \
                        commit_message, started_at, finished_at, created_at, pre_commit, head_commit, \
                        approved_by, approved_at, comment, run_vars, early_exit, timed_out, branch, \
                        logs_pruned";

/// Retencao dos logs (README, "Retencao dos logs"): as linhas de log dos runs terminados ha mais de
/// LOG_RETENTION_DAYS dias sao apagadas, menos as dos LOG_KEEP_RUNS runs mais novos de cada pipeline.
/// O run continua (status, passos, valores, mudancas) com `logs_pruned` marcado.
pub const LOG_RETENTION_DAYS: i64 = 90;
pub const LOG_KEEP_RUNS: i64 = 50;
/// Linhas apagadas por transacao: o lock do banco fica preso so por um lote.
pub const LOG_PRUNE_CHUNK: i64 = 2000;

impl Db {
    // ---------- execucoes ----------
    /// Cria uma execucao `Queued` com numero sequencial do pipeline e um RunStep `Queued` por
    /// acao de `Pipeline::all_steps()`; grupos novos sao acrescentados ao fim para manter indices.
    #[cfg(test)]
    pub fn create_run(
        &self,
        pipeline: &Pipeline,
        trigger: &str,
        triggered_by: Option<&str>,
        commit: Option<&str>,
        commit_message: Option<&str>,
    ) -> Result<Run> {
        self.create_run_on_branch(
            pipeline,
            pipeline.branch.trim(),
            trigger,
            triggered_by,
            commit,
            commit_message,
        )
    }

    /// Como `create_run`, gravando o branch real da execucao.
    pub fn create_run_on_branch(
        &self,
        pipeline: &Pipeline,
        branch: &str,
        trigger: &str,
        triggered_by: Option<&str>,
        commit: Option<&str>,
        commit_message: Option<&str>,
    ) -> Result<Run> {
        let mut conn = self.lock()?;
        let tx = conn.transaction()?;
        let number: i64 = tx.query_row(
            "SELECT COALESCE(MAX(number), 0) + 1 FROM runs WHERE pipeline_id = ?1",
            [pipeline.id],
            |row| row.get(0),
        )?;
        let ts = now();
        tx.execute(
            "INSERT INTO runs
                (pipeline_id, number, status, trigger, triggered_by, commit_sha, commit_message,
                 started_at, finished_at, created_at, branch)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, NULL, NULL, ?8, ?9)",
            params![
                pipeline.id,
                number,
                Status::Queued.as_str(),
                trigger,
                triggered_by,
                commit,
                commit_message,
                ts,
                branch
            ],
        )?;
        let run_id = tx.last_insert_rowid();
        // Linha do tempo: o projeto vem do banco, nao da copia `pipeline` (pode ter mudado de projeto).
        let project_id = crate::activity::store::insert_run(&tx, pipeline.id, run_id, &ts)?;
        crate::activity::store::prune(&tx, project_id)?;

        let all_steps = pipeline.all_steps();
        let mut steps = Vec::with_capacity(all_steps.len());
        for (idx, (group, action)) in all_steps.into_iter().enumerate() {
            tx.execute(
                "INSERT INTO run_steps (run_id, idx, name, status, grp, exit_code, started_at, finished_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, NULL, NULL, NULL)",
                params![
                    run_id,
                    idx as i64,
                    action.name,
                    Status::Queued.as_str(),
                    group.as_str()
                ],
            )?;
            steps.push(RunStep {
                index: idx,
                group,
                name: action.name.clone(),
                status: Status::Queued,
                suppressed: false,
                exit_code: None,
                started_at: None,
                finished_at: None,
            });
        }
        tx.commit()?;

        Ok(Run {
            id: run_id,
            pipeline_id: pipeline.id,
            number,
            status: Status::Queued,
            trigger: trigger.to_string(),
            triggered_by: triggered_by.map(str::to_string),
            commit: commit.map(str::to_string),
            commit_message: commit_message.map(str::to_string),
            branch: Some(branch.to_owned()),
            pre_commit: None,
            head_commit: None,
            approved_by: None,
            approved_at: None,
            comment: None,
            run_vars: Vec::new(),
            early_exit: false,
            timed_out: false,
            logs_pruned: false,
            started_at: None,
            finished_at: None,
            created_at: ts,
            steps,
        })
    }

    pub fn get_run(&self, run_id: Id) -> Result<Option<Run>> {
        let conn = self.lock()?;
        let sql = format!("SELECT {RUN_COLS} FROM runs WHERE id = ?1");
        let Some(raw) = conn
            .query_row(&sql, [run_id], RunColumns::read)
            .optional()?
        else {
            return Ok(None);
        };
        let steps = load_steps(&conn, &[raw.id])?
            .remove(&raw.id)
            .unwrap_or_default();
        Ok(Some(raw.into_run(steps)?))
    }

    /// Mais recentes primeiro. `pipeline_id = None` lista de todos.
    pub fn list_runs(&self, pipeline_id: Option<Id>, limit: usize) -> Result<Vec<Run>> {
        let conn = self.lock()?;
        match pipeline_id {
            Some(id) => query_runs(
                &conn,
                "WHERE pipeline_id = ?1 ORDER BY id DESC LIMIT ?2",
                params![id, limit as i64],
            ),
            None => query_runs(&conn, "ORDER BY id DESC LIMIT ?1", [limit as i64]),
        }
    }

    pub fn list_runs_for_pipelines(&self, ids: &[Id], limit: usize) -> Result<Vec<Run>> {
        let conn = self.lock()?;
        query_runs(
            &conn,
            "WHERE pipeline_id IN (SELECT value FROM json_each(?1)) ORDER BY id DESC LIMIT ?2",
            params![serde_json::to_string(ids)?, limit as i64],
        )
    }

    pub fn latest_runs(&self, ids: Option<&[Id]>) -> Result<Vec<Run>> {
        let conn = self.lock()?;
        match ids {
            Some(ids) => query_runs(
                &conn,
                "WHERE id IN (SELECT MAX(id) FROM runs
                              WHERE pipeline_id IN (SELECT value FROM json_each(?1))
                              GROUP BY pipeline_id) ORDER BY id DESC",
                [serde_json::to_string(ids)?],
            ),
            None => query_runs(
                &conn,
                "WHERE id IN (SELECT MAX(id) FROM runs GROUP BY pipeline_id) ORDER BY id DESC",
                [],
            ),
        }
    }

    /// HEAD do ultimo run com sucesso do pipeline antes de `run_id`: a base do changeset.
    /// Com `branch` (pipeline com coringa), so runs daquele branch: um push em release/2 nao
    /// compara com o ultimo sucesso de release/1.
    pub fn last_success_head(
        &self,
        pipeline_id: Id,
        run_id: Id,
        branch: Option<&str>,
    ) -> Result<Option<String>> {
        const BASE: &str = "SELECT head_commit FROM runs
                  WHERE pipeline_id = ?1 AND id < ?2 AND status = 'success' AND head_commit IS NOT NULL
                    AND early_exit = 0";
        let conn = self.lock()?;
        let found = match branch {
            None => conn
                .query_row(
                    &format!("{BASE} ORDER BY id DESC LIMIT 1"),
                    params![pipeline_id, run_id],
                    |row| row.get(0),
                )
                .optional()?,
            Some(branch) => conn
                .query_row(
                    &format!("{BASE} AND branch = ?3 ORDER BY id DESC LIMIT 1"),
                    params![pipeline_id, run_id, branch],
                    |row| row.get(0),
                )
                .optional()?,
        };
        Ok(found)
    }

    /// Status do ultimo run terminado (sucesso ou falha; cancelados nao contam) do pipeline antes
    /// de `run_id`. Base do grupo "Voltou ao normal".
    pub fn previous_finished_status(&self, pipeline_id: Id, run_id: Id) -> Result<Option<Status>> {
        let conn = self.lock()?;
        let status: Option<String> = conn
            .query_row(
                "SELECT status FROM runs
                  WHERE pipeline_id = ?1 AND id < ?2 AND status IN ('success', 'failed')
                  ORDER BY id DESC LIMIT 1",
                params![pipeline_id, run_id],
                |row| row.get(0),
            )
            .optional()?;
        status.as_deref().map(parse_status).transpose()
    }

    /// Grava o comentario e as variaveis do run (modal Executar), ja validados.
    pub fn set_run_request(
        &self,
        run_id: Id,
        comment: Option<&str>,
        vars: &[RunVar],
    ) -> Result<()> {
        let json = if vars.is_empty() {
            None
        } else {
            Some(serde_json::to_string(vars)?)
        };
        let conn = self.lock()?;
        conn.execute(
            "UPDATE runs SET comment = ?1, run_vars = ?2 WHERE id = ?3",
            params![comment, json, run_id],
        )?;
        Ok(())
    }

    /// Grava quem aprovou/rejeitou a acao de aprovacao e quando.
    pub fn set_run_approval(&self, run_id: Id, by: &str, at: &str) -> Result<()> {
        let conn = self.lock()?;
        conn.execute(
            "UPDATE runs SET approved_by = ?1, approved_at = ?2 WHERE id = ?3",
            params![by, at, run_id],
        )?;
        Ok(())
    }

    /// Marca o run como encerrado pela acao "Encerrar execucao" no grupo principal.
    pub fn set_run_early_exit(&self, run_id: Id) -> Result<()> {
        let conn = self.lock()?;
        conn.execute("UPDATE runs SET early_exit = 1 WHERE id = ?1", [run_id])?;
        Ok(())
    }

    /// Marca o run cujo tempo limite da execucao estourou e interrompeu uma acao.
    pub fn set_run_timed_out(&self, run_id: Id) -> Result<()> {
        let conn = self.lock()?;
        conn.execute("UPDATE runs SET timed_out = 1 WHERE id = ?1", [run_id])?;
        Ok(())
    }

    /// Valores do run (aba Valores), secretos ja mascarados.
    pub fn set_run_values(&self, run_id: Id, values: &[RunValue]) -> Result<()> {
        let json = serde_json::to_string(values)?;
        let conn = self.lock()?;
        conn.execute(
            "UPDATE runs SET vals = ?1 WHERE id = ?2",
            params![json, run_id],
        )?;
        Ok(())
    }

    /// Valores gravados do run; run antigo ou que nao rodou: lista vazia.
    pub fn get_run_values(&self, run_id: Id) -> Result<Vec<RunValue>> {
        let conn = self.lock()?;
        let json: Option<String> = conn
            .query_row("SELECT vals FROM runs WHERE id = ?1", [run_id], |row| {
                row.get(0)
            })
            .optional()?
            .flatten();
        Ok(match json {
            Some(json) => serde_json::from_str(&json)?,
            None => Vec::new(),
        })
    }

    pub fn set_run_pre_commit(&self, run_id: Id, pre_commit: Option<&str>) -> Result<()> {
        let conn = self.lock()?;
        conn.execute(
            "UPDATE runs SET pre_commit = ?1 WHERE id = ?2",
            params![pre_commit, run_id],
        )?;
        Ok(())
    }

    /// Grava o changeset e o HEAD visto. `follow_head = Some(assunto)` (runs sem commit do gatilho)
    /// tambem troca o commit exibido pelo HEAD e o assunto dele.
    pub fn set_run_changes(
        &self,
        run_id: Id,
        changes: &Changeset,
        follow_head: Option<Option<&str>>,
    ) -> Result<()> {
        let json = serde_json::to_string(changes)?;
        let conn = self.lock()?;
        conn.execute(
            "UPDATE runs SET head_commit = ?1, changes = ?2 WHERE id = ?3",
            params![changes.head, json, run_id],
        )?;
        if let Some(subject) = follow_head {
            let short: String = changes.head.chars().take(7).collect();
            conn.execute(
                "UPDATE runs SET commit_sha = ?1, commit_message = ?2 WHERE id = ?3",
                params![short, subject, run_id],
            )?;
        }
        Ok(())
    }

    pub fn get_run_changes(&self, run_id: Id) -> Result<Option<Changeset>> {
        let conn = self.lock()?;
        let json: Option<String> = conn
            .query_row("SELECT changes FROM runs WHERE id = ?1", [run_id], |row| {
                row.get(0)
            })
            .optional()?
            .flatten();
        Ok(match json {
            Some(json) => Some(serde_json::from_str(&json)?),
            None => None,
        })
    }

    /// Status do run mais recente do pipeline que nao foi pulado (e se teve erro ignorado);
    /// com `branch`, so desse branch. Duas consultas separadas: `?2 IS NULL OR branch = ?2`
    /// atrapalharia o uso do indice (`idx_runs_pipeline` / `idx_runs_pipeline_branch`).
    pub fn badge_status(
        &self,
        pipeline_id: Id,
        branch: Option<&str>,
    ) -> Result<Option<(Status, bool)>> {
        const BASE: &str = "SELECT r.status, EXISTS(SELECT 1 FROM run_steps s \
             WHERE s.run_id = r.id AND s.suppressed = 1) \
             FROM runs r WHERE r.pipeline_id = ?1 AND r.status <> 'skipped'";
        let conn = self.lock()?;
        let map = |row: &rusqlite::Row<'_>| Ok((row.get::<_, String>(0)?, row.get::<_, bool>(1)?));
        let found = match branch {
            None => conn
                .query_row(
                    &format!("{BASE} ORDER BY r.id DESC LIMIT 1"),
                    [pipeline_id],
                    map,
                )
                .optional()?,
            Some(branch) => conn
                .query_row(
                    &format!("{BASE} AND r.branch = ?2 ORDER BY r.id DESC LIMIT 1"),
                    params![pipeline_id, branch],
                    map,
                )
                .optional()?,
        };
        found
            .map(|(status, suppressed)| Ok((parse_status(&status)?, suppressed)))
            .transpose()
    }

    /// Muda o status; grava started_at ao entrar em Running e finished_at ao entrar em status final.
    pub fn set_run_status(&self, run_id: Id, status: Status) -> Result<()> {
        let conn = self.lock()?;
        write_run_status(&conn, run_id, status)
    }

    /// Grava o termino e conta o resultado sob o mesmo lock, em ordem de termino.
    /// A contagem pode falhar sem impedir a gravacao do status.
    pub(crate) fn finish_run(
        &self,
        run_id: Id,
        pipeline_id: Id,
        status: Status,
    ) -> Result<Result<PauseChange>> {
        let mut conn = self.lock()?;
        let mut tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        write_run_status(&tx, run_id, status)?;
        let change = (|| {
            let savepoint = tx.savepoint()?;
            let change = track_run_result(&savepoint, pipeline_id, run_id, status)?;
            savepoint.commit()?;
            Ok(change)
        })();
        tx.commit()?;
        Ok(change)
    }

    /// Mesmas regras de datas de `set_run_status`, por passo.
    pub fn set_step_status(
        &self,
        run_id: Id,
        step: usize,
        status: Status,
        exit_code: Option<i32>,
    ) -> Result<()> {
        let ts = now();
        let conn = self.lock()?;
        conn.execute(
            "UPDATE run_steps
                SET status = ?1,
                    started_at = CASE WHEN ?1 = 'running' AND started_at IS NULL THEN ?2 ELSE started_at END,
                    finished_at = CASE WHEN ?3 THEN ?2 ELSE finished_at END,
                    exit_code = COALESCE(?4, exit_code)
              WHERE run_id = ?5 AND idx = ?6",
            params![
                status.as_str(),
                ts,
                status.is_final(),
                exit_code,
                run_id,
                step as i64
            ],
        )?;
        Ok(())
    }

    /// Marca o passo como "erro ignorado" (falhou com continue_on_error).
    pub fn set_step_suppressed(&self, run_id: Id, step: usize) -> Result<()> {
        self.lock()?.execute(
            "UPDATE run_steps SET suppressed = 1 WHERE run_id = ?1 AND idx = ?2",
            params![run_id, step as i64],
        )?;
        Ok(())
    }

    /// Execucoes que ficaram Queued/Running/Waiting (ex.: o servidor caiu) viram Failed na
    /// inicializacao: passos Running/Waiting viram Failed e os Queued, Skipped.
    pub fn fail_interrupted_runs(&self) -> Result<usize> {
        let mut conn = self.lock()?;
        let tx = conn.transaction()?;
        let ids: Vec<Id> = {
            let mut stmt =
                tx.prepare("SELECT id FROM runs WHERE status IN ('queued', 'running', 'waiting')")?;
            let rows = stmt.query_map([], |row| row.get(0))?;
            rows.collect::<rusqlite::Result<Vec<_>>>()?
        };
        if ids.is_empty() {
            return Ok(0);
        }
        let ts = now();
        // Na fila e nunca comecou: cancelado (nao conta como falha para on_recovery/only_first_failure).
        let mut changed = tx.execute(
            "UPDATE runs SET status = 'cancelled', finished_at = ?1 WHERE status = 'queued'",
            [&ts],
        )?;
        // Interrompido no meio (running/waiting): conta como falha sem pausar na inicializacao.
        tx.execute(
            "UPDATE pipelines
                SET consecutive_failures = MIN(consecutive_failures + (
                    SELECT COUNT(*) FROM runs WHERE pipeline_id = pipelines.id
                      AND status IN ('running', 'waiting')
                ), 4294967295)
              WHERE id IN (SELECT pipeline_id FROM runs WHERE status IN ('running', 'waiting'))",
            [],
        )?;
        changed += tx.execute(
            "UPDATE runs SET status = 'failed', finished_at = ?1
              WHERE status IN ('running', 'waiting')",
            [&ts],
        )?;
        for id in &ids {
            tx.execute(
                "UPDATE run_steps
                    SET status = CASE WHEN status = 'queued' THEN 'skipped' ELSE 'failed' END,
                        finished_at = ?1
                  WHERE run_id = ?2 AND status IN ('queued', 'running', 'waiting')",
                params![ts, id],
            )?;
        }
        tx.commit()?;
        Ok(changed)
    }

    // ---------- logs ----------
    #[cfg(test)]
    pub fn append_log(&self, line: &LogLine) -> Result<()> {
        self.append_logs(std::slice::from_ref(line))
    }

    /// Grava as linhas numa transacao so (o runner grava a saida dos processos em lotes).
    pub fn append_logs(&self, lines: &[LogLine]) -> Result<()> {
        let mut conn = self.lock()?;
        let tx = conn.transaction()?;
        {
            let mut insert = tx.prepare_cached(
                "INSERT OR IGNORE INTO logs (run_id, step, seq, stream, text, ts)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            )?;
            for line in lines {
                insert.execute(params![
                    line.run_id,
                    line.step as i64,
                    line.seq,
                    line.stream,
                    line.text,
                    line.ts
                ])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// Um passo da retencao dos logs: acha o run mais antigo que terminou antes de `cutoff`, ainda tem
    /// log e nao esta entre os `keep_runs` mais novos do pipeline, e apaga ate `chunk` linhas dele.
    /// Quando o log do run acaba, marca `logs_pruned` (o run continua; a tela mostra o aviso).
    /// None = nada a fazer; Some(true) = terminou um run; Some(false) = apagou um lote, falta mais.
    /// Cada passo e uma transacao curta: quem chama solta o lock entre os passos.
    pub fn prune_logs_step(
        &self,
        cutoff: &str,
        keep_runs: i64,
        chunk: i64,
    ) -> Result<Option<bool>> {
        let mut conn = self.lock()?;
        let tx = conn.transaction()?;
        // O run fica fora dos `keep_runs` mais novos se existir o `keep_runs`-esimo run mais novo que ele.
        let run_id: Option<Id> = tx
            .query_row(
                "SELECT r.id FROM runs r
                  WHERE r.logs_pruned = 0 AND r.finished_at IS NOT NULL AND r.finished_at < ?1
                    AND (SELECT n.id FROM runs n
                          WHERE n.pipeline_id = r.pipeline_id AND n.id > r.id
                          ORDER BY n.id LIMIT 1 OFFSET ?2) IS NOT NULL
                  ORDER BY r.id LIMIT 1",
                params![cutoff, keep_runs.max(1) - 1],
                |row| row.get(0),
            )
            .optional()?;
        let Some(run_id) = run_id else {
            return Ok(None);
        };
        let deleted = tx.execute(
            "DELETE FROM logs WHERE rowid IN (SELECT rowid FROM logs WHERE run_id = ?1 LIMIT ?2)",
            params![run_id, chunk],
        )?;
        let done = (deleted as i64) < chunk;
        if done {
            tx.execute("UPDATE runs SET logs_pruned = 1 WHERE id = ?1", [run_id])?;
        }
        tx.commit()?;
        Ok(Some(done))
    }

    #[cfg(test)]
    pub fn get_logs(&self, run_id: Id, step: usize, from_seq: i64) -> Result<Vec<LogLine>> {
        self.get_log_page(run_id, step, from_seq, 5000)
    }

    /// Linhas do passo com seq >= `from_seq`, em ordem.
    pub fn get_log_page(
        &self,
        run_id: Id,
        step: usize,
        from_seq: i64,
        limit: i64,
    ) -> Result<Vec<LogLine>> {
        let conn = self.lock()?;
        let mut stmt = conn.prepare(
            "SELECT run_id, step, seq, stream, text, ts FROM logs
              WHERE run_id = ?1 AND step = ?2 AND seq >= ?3
              ORDER BY seq LIMIT ?4",
        )?;
        let rows = stmt.query_map(params![run_id, step as i64, from_seq, limit], |row| {
            Ok(LogLine {
                run_id: row.get(0)?,
                step: row.get::<_, i64>(1)? as usize,
                seq: row.get(2)?,
                stream: row.get(3)?,
                text: row.get(4)?,
                ts: row.get(5)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    /// Ate `limit` linhas do passo em ordem decrescente de seq, so as anteriores a `before_seq`
    /// (None = a partir do fim). Quem chama le de tras para frente com um orcamento de bytes.
    pub fn get_log_page_desc(
        &self,
        run_id: Id,
        step: usize,
        before_seq: Option<i64>,
        limit: i64,
    ) -> Result<Vec<LogLine>> {
        let conn = self.lock()?;
        let mut stmt = conn.prepare(
            "SELECT run_id, step, seq, stream, text, ts FROM logs
              WHERE run_id = ?1 AND step = ?2 AND seq < ?3
              ORDER BY seq DESC LIMIT ?4",
        )?;
        let rows = stmt.query_map(
            params![run_id, step as i64, before_seq.unwrap_or(i64::MAX), limit],
            |row| {
                Ok(LogLine {
                    run_id: row.get(0)?,
                    step: row.get::<_, i64>(1)? as usize,
                    seq: row.get(2)?,
                    stream: row.get(3)?,
                    text: row.get(4)?,
                    ts: row.get(5)?,
                })
            },
        )?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    /// Quantas linhas de log o passo tem.
    pub fn count_log_lines(&self, run_id: Id, step: usize) -> Result<i64> {
        let conn = self.lock()?;
        Ok(conn.query_row(
            "SELECT COUNT(*) FROM logs WHERE run_id = ?1 AND step = ?2",
            params![run_id, step as i64],
            |row| row.get(0),
        )?)
    }
}

struct RunColumns {
    id: Id,
    pipeline_id: Id,
    number: i64,
    status: String,
    trigger: String,
    triggered_by: Option<String>,
    commit: Option<String>,
    commit_message: Option<String>,
    started_at: Option<String>,
    finished_at: Option<String>,
    created_at: String,
    pre_commit: Option<String>,
    head_commit: Option<String>,
    approved_by: Option<String>,
    approved_at: Option<String>,
    comment: Option<String>,
    run_vars: Option<String>,
    early_exit: bool,
    timed_out: bool,
    branch: Option<String>,
    logs_pruned: bool,
}

impl RunColumns {
    fn read(row: &rusqlite::Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            id: row.get(0)?,
            pipeline_id: row.get(1)?,
            number: row.get(2)?,
            status: row.get(3)?,
            trigger: row.get(4)?,
            triggered_by: row.get(5)?,
            commit: row.get(6)?,
            commit_message: row.get(7)?,
            started_at: row.get(8)?,
            finished_at: row.get(9)?,
            created_at: row.get(10)?,
            pre_commit: row.get(11)?,
            head_commit: row.get(12)?,
            approved_by: row.get(13)?,
            approved_at: row.get(14)?,
            comment: row.get(15)?,
            run_vars: row.get(16)?,
            early_exit: row.get(17)?,
            timed_out: row.get(18)?,
            branch: row.get("branch")?,
            logs_pruned: row.get("logs_pruned")?,
        })
    }

    fn into_run(self, steps: Vec<RunStep>) -> Result<Run> {
        Ok(Run {
            id: self.id,
            pipeline_id: self.pipeline_id,
            number: self.number,
            status: parse_status(&self.status)?,
            trigger: self.trigger,
            triggered_by: self.triggered_by,
            commit: self.commit,
            commit_message: self.commit_message,
            branch: self.branch,
            pre_commit: self.pre_commit,
            head_commit: self.head_commit,
            approved_by: self.approved_by,
            approved_at: self.approved_at,
            comment: self.comment,
            run_vars: match self.run_vars.as_deref() {
                Some(json) if !json.is_empty() => {
                    serde_json::from_str(json).context("runs.run_vars JSON invalido")?
                }
                _ => Vec::new(),
            },
            early_exit: self.early_exit,
            timed_out: self.timed_out,
            logs_pruned: self.logs_pruned,
            started_at: self.started_at,
            finished_at: self.finished_at,
            created_at: self.created_at,
            steps,
        })
    }
}

fn query_runs(
    conn: &rusqlite::Connection,
    filter: &str,
    params: impl rusqlite::Params,
) -> Result<Vec<Run>> {
    let mut stmt = conn.prepare(&format!("SELECT {RUN_COLS} FROM runs {filter}"))?;
    let raw = stmt
        .query_map(params, RunColumns::read)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let ids = raw.iter().map(|run| run.id).collect::<Vec<_>>();
    let mut steps = load_steps(conn, &ids)?;
    raw.into_iter()
        .map(|run| {
            let steps = steps.remove(&run.id).unwrap_or_default();
            run.into_run(steps)
        })
        .collect()
}

fn load_steps(conn: &rusqlite::Connection, ids: &[Id]) -> Result<HashMap<Id, Vec<RunStep>>> {
    let mut steps: HashMap<Id, Vec<RunStep>> = HashMap::new();
    if ids.is_empty() {
        return Ok(steps);
    }
    let mut stmt = conn.prepare(
        "SELECT idx, name, status, grp, exit_code, started_at, finished_at, run_id, suppressed
           FROM run_steps WHERE run_id IN (SELECT value FROM json_each(?1)) ORDER BY run_id, idx",
    )?;
    let rows = stmt.query_map([serde_json::to_string(ids)?], |row| {
        Ok((
            row.get::<_, i64>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, String>(2)?,
            row.get::<_, String>(3)?,
            row.get::<_, Option<i32>>(4)?,
            row.get::<_, Option<String>>(5)?,
            row.get::<_, Option<String>>(6)?,
            row.get::<_, Id>(7)?,
            row.get::<_, bool>(8)?,
        ))
    })?;
    for row in rows {
        let (idx, name, status, grp, exit_code, started_at, finished_at, run_id, suppressed) = row?;
        steps.entry(run_id).or_default().push(RunStep {
            index: idx as usize,
            group: StepGroup::parse(&grp).unwrap_or_default(),
            name,
            status: parse_status(&status)?,
            suppressed,
            exit_code,
            started_at,
            finished_at,
        });
    }
    Ok(steps)
}

fn parse_status(s: &str) -> Result<Status> {
    Status::parse(s).ok_or_else(|| anyhow!("status desconhecido no banco: {s}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::infra::db::test_support::*;

    #[test]
    fn badge_status_ignora_pulados_e_filtra_branch() {
        let db = test_db();
        let mut input = pipeline_input("Loja");
        input.actions = vec![action("build")];
        let pipeline = db.create_pipeline(&input).unwrap();
        assert_eq!(db.badge_status(pipeline.id, None).unwrap(), None);
        let make = |branch: &str, status: Status| {
            let run = db
                .create_run_on_branch(&pipeline, branch, "push", None, None, None)
                .unwrap();
            db.set_run_status(run.id, status).unwrap();
            run
        };
        let ok = make("release/1", Status::Success);
        make("release/2", Status::Failed);
        make("release/2", Status::Skipped);
        assert_eq!(
            db.badge_status(pipeline.id, None).unwrap(),
            Some((Status::Failed, false))
        );
        assert_eq!(
            db.badge_status(pipeline.id, Some("release/1")).unwrap(),
            Some((Status::Success, false))
        );
        assert_eq!(
            db.badge_status(pipeline.id, Some("release/3")).unwrap(),
            None
        );
        db.lock()
            .unwrap()
            .execute(
                "UPDATE run_steps SET suppressed = 1 WHERE run_id = ?1",
                [ok.id],
            )
            .unwrap();
        assert_eq!(
            db.badge_status(pipeline.id, Some("release/1")).unwrap(),
            Some((Status::Success, true))
        );
    }

    #[test]
    fn badge_status_usa_indices() {
        let db = test_db();
        let conn = db.lock().unwrap();
        for (sql, index) in [
            (
                "EXPLAIN QUERY PLAN SELECT r.status FROM runs r WHERE r.pipeline_id = 1 \
                 AND r.status <> 'skipped' ORDER BY r.id DESC LIMIT 1",
                "idx_runs_pipeline",
            ),
            (
                "EXPLAIN QUERY PLAN SELECT r.status FROM runs r WHERE r.pipeline_id = 1 \
                 AND r.status <> 'skipped' AND r.branch = 'x' ORDER BY r.id DESC LIMIT 1",
                "idx_runs_pipeline_branch",
            ),
        ] {
            let plan: Vec<String> = conn
                .prepare(sql)
                .unwrap()
                .query_map([], |row| row.get::<_, String>(3))
                .unwrap()
                .collect::<rusqlite::Result<_>>()
                .unwrap();
            assert!(plan.iter().any(|line| line.contains(index)), "{plan:?}");
        }
    }

    #[test]
    fn create_run_on_branch_grava_branch() {
        let db = test_db();
        let mut input = pipeline_input("Loja");
        input.branch = " develop ".into();
        let pipeline = db.create_pipeline(&input).unwrap();
        let fixed = db
            .create_run(&pipeline, "manual", None, None, None)
            .unwrap();
        let explicit = db
            .create_run_on_branch(&pipeline, "release/1", "push", None, None, None)
            .unwrap();
        for (run, branch) in [(&fixed, "develop"), (&explicit, "release/1")] {
            assert_eq!(run.branch.as_deref(), Some(branch));
            let stored = db.get_run(run.id).unwrap().unwrap();
            assert_eq!(stored.branch, run.branch);
        }
        let runs = db.list_runs(Some(pipeline.id), 10).unwrap();
        assert_eq!(
            runs.iter()
                .map(|run| run.branch.as_deref())
                .collect::<Vec<_>>(),
            vec![Some("release/1"), Some("develop")]
        );
    }

    #[test]
    fn encerrar_nao_vira_base_das_mudancas() {
        let db = test_db();
        let mut inp = pipeline_input("Pipeline");
        inp.actions = vec![action("build")];
        let p = db.create_pipeline(&inp).unwrap();
        let changes = |head: &str| Changeset {
            head: head.to_owned(),
            ..Changeset::default()
        };
        let r1 = db.create_run(&p, "manual", None, None, None).unwrap();
        db.set_run_changes(r1.id, &changes("aaa"), None).unwrap();
        db.set_run_status(r1.id, Status::Success).unwrap();
        let r2 = db.create_run(&p, "manual", None, None, None).unwrap();
        db.set_run_changes(r2.id, &changes("bbb"), None).unwrap();
        db.set_run_status(r2.id, Status::Success).unwrap();
        assert_eq!(
            db.last_success_head(p.id, r2.id + 1, None)
                .unwrap()
                .as_deref(),
            Some("bbb")
        );
        db.set_run_early_exit(r2.id).unwrap();
        assert!(db.get_run(r2.id).unwrap().unwrap().early_exit);
        assert!(!db.get_run(r1.id).unwrap().unwrap().early_exit);
        assert_eq!(
            db.last_success_head(p.id, r2.id + 1, None)
                .unwrap()
                .as_deref(),
            Some("aaa")
        );
    }

    #[test]
    fn base_das_mudancas_separa_por_branch() {
        let db = test_db();
        let mut inp = pipeline_input("Loja");
        inp.branch = "release/*".into();
        let p = db.create_pipeline(&inp).unwrap();
        let changes = |head: &str| Changeset {
            head: head.to_owned(),
            ..Changeset::default()
        };
        let r1 = db
            .create_run_on_branch(&p, "release/1", "push", None, None, None)
            .unwrap();
        db.set_run_changes(r1.id, &changes("aaa"), None).unwrap();
        db.set_run_status(r1.id, Status::Success).unwrap();
        let r2 = db
            .create_run_on_branch(&p, "release/2", "push", None, None, None)
            .unwrap();
        db.set_run_changes(r2.id, &changes("bbb"), None).unwrap();
        db.set_run_status(r2.id, Status::Success).unwrap();
        let next = r2.id + 1;
        assert_eq!(
            db.last_success_head(p.id, next, Some("release/1"))
                .unwrap()
                .as_deref(),
            Some("aaa")
        );
        assert_eq!(
            db.last_success_head(p.id, next, Some("release/2"))
                .unwrap()
                .as_deref(),
            Some("bbb")
        );
        assert_eq!(
            db.last_success_head(p.id, next, Some("release/3")).unwrap(),
            None
        );
        assert_eq!(
            db.last_success_head(p.id, next, None).unwrap().as_deref(),
            Some("bbb")
        );
    }

    #[test]
    fn set_run_timed_out_marca_o_run() {
        let db = test_db();
        let p = db.create_pipeline(&pipeline_input("Loja")).unwrap();
        let run = db.create_run(&p, "manual", None, None, None).unwrap();
        assert!(!run.timed_out);
        assert!(!db.get_run(run.id).unwrap().unwrap().timed_out);
        let other = db.create_run(&p, "manual", None, None, None).unwrap();
        db.set_run_timed_out(run.id).unwrap();
        assert!(db.get_run(run.id).unwrap().unwrap().timed_out);
        assert!(!db.get_run(other.id).unwrap().unwrap().timed_out);
        let listed = db.list_runs(Some(p.id), 10).unwrap();
        let marked: Vec<_> = listed.iter().map(|r| (r.id, r.timed_out)).collect();
        assert_eq!(marked, [(other.id, false), (run.id, true)]);
    }

    #[test]
    fn create_run_numero_e_steps() {
        let db = test_db();
        let mut inp = pipeline_input("Pipeline");
        inp.actions = vec![action("build"), action("test"), action("deploy")];
        let p = db.create_pipeline(&inp).unwrap();

        let r1 = db
            .create_run(
                &p,
                "manual",
                Some("alice"),
                Some("abc123"),
                Some("mensagem"),
            )
            .unwrap();
        assert_eq!(r1.number, 1);
        assert_eq!(r1.pipeline_id, p.id);
        assert_eq!(r1.status, Status::Queued);
        assert_eq!(r1.trigger, "manual");
        assert_eq!(r1.triggered_by.as_deref(), Some("alice"));
        assert_eq!(r1.commit.as_deref(), Some("abc123"));
        assert_eq!(r1.commit_message.as_deref(), Some("mensagem"));
        assert!(r1.started_at.is_none());
        assert!(r1.finished_at.is_none());
        assert_eq!(r1.steps.len(), 3);
        assert!(r1.steps.iter().all(|s| s.status == Status::Queued));
        assert_eq!(
            r1.steps.iter().map(|s| s.index).collect::<Vec<_>>(),
            vec![0, 1, 2]
        );
        assert_eq!(
            r1.steps.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(),
            vec!["build", "test", "deploy"]
        );

        let r2 = db.create_run(&p, "manual", None, None, None).unwrap();
        assert_eq!(r2.number, 2);
        assert_eq!(r2.steps.len(), 3);

        let other = db.create_pipeline(&pipeline_input("Outro")).unwrap();
        let r3 = db.create_run(&other, "retry", None, None, None).unwrap();
        assert_eq!(r3.number, 1);

        let got = db.get_run(r1.id).unwrap().unwrap();
        assert_eq!(got, r1);
    }

    #[test]
    fn set_run_status_grava_datas() {
        let db = test_db();
        let p = db.create_pipeline(&pipeline_input("P")).unwrap();
        let run = db.create_run(&p, "manual", None, None, None).unwrap();

        db.set_run_status(run.id, Status::Running).unwrap();
        let r = db.get_run(run.id).unwrap().unwrap();
        assert_eq!(r.status, Status::Running);
        assert!(r.started_at.is_some());
        assert!(r.finished_at.is_none());

        db.set_run_status(run.id, Status::Success).unwrap();
        let r = db.get_run(run.id).unwrap().unwrap();
        assert_eq!(r.status, Status::Success);
        assert!(r.started_at.is_some());
        assert!(r.finished_at.is_some());

        // status final sem nunca ter rodado: started_at continua NULL
        let run2 = db.create_run(&p, "manual", None, None, None).unwrap();
        db.set_run_status(run2.id, Status::Failed).unwrap();
        let r2 = db.get_run(run2.id).unwrap().unwrap();
        assert_eq!(r2.status, Status::Failed);
        assert!(r2.started_at.is_none());
        assert!(r2.finished_at.is_some());
    }

    #[test]
    fn set_step_status_grava_datas_e_exit_code() {
        let db = test_db();
        let p = db.create_pipeline(&pipeline_input("P")).unwrap();
        let run = db.create_run(&p, "manual", None, None, None).unwrap();

        db.set_step_status(run.id, 1, Status::Running, None)
            .unwrap();
        let r = db.get_run(run.id).unwrap().unwrap();
        assert_eq!(r.steps[1].status, Status::Running);
        assert!(r.steps[1].started_at.is_some());
        assert!(r.steps[1].finished_at.is_none());
        assert!(r.steps[1].exit_code.is_none());

        db.set_step_status(run.id, 1, Status::Failed, Some(7))
            .unwrap();
        let r = db.get_run(run.id).unwrap().unwrap();
        assert_eq!(r.steps[1].status, Status::Failed);
        assert_eq!(r.steps[1].exit_code, Some(7));
        assert!(r.steps[1].finished_at.is_some());

        // passos nao tocados continuam queued
        assert_eq!(r.steps[0].status, Status::Queued);
        assert!(r.steps[0].started_at.is_none());
    }

    #[test]
    fn fail_interrupted_runs_marca_falha_e_skipped() {
        let db = test_db();
        let p = db.create_pipeline(&pipeline_input("P")).unwrap();
        let r1 = db.create_run(&p, "manual", None, None, None).unwrap();
        let r2 = db.create_run(&p, "manual", None, None, None).unwrap();
        db.set_run_status(r2.id, Status::Running).unwrap();
        db.set_step_status(r2.id, 0, Status::Running, None).unwrap();

        assert_eq!(db.fail_interrupted_runs().unwrap(), 2);

        let a = db.get_run(r1.id).unwrap().unwrap();
        assert_eq!(a.status, Status::Cancelled);
        assert!(a.finished_at.is_some());
        assert!(a.steps.iter().all(|s| s.status == Status::Skipped));
        assert!(a.steps.iter().all(|s| s.finished_at.is_some()));

        let b = db.get_run(r2.id).unwrap().unwrap();
        assert_eq!(b.status, Status::Failed);
        assert!(b.finished_at.is_some());
        assert_eq!(b.steps[0].status, Status::Failed);
        assert!(b.steps[0].finished_at.is_some());
        assert!(b.steps.iter().skip(1).all(|s| s.status == Status::Skipped));

        // nada mais para corrigir
        assert_eq!(db.fail_interrupted_runs().unwrap(), 0);

        // execucao ja finalizada nao e tocada
        let r3 = db.create_run(&p, "manual", None, None, None).unwrap();
        db.set_run_status(r3.id, Status::Success).unwrap();
        db.set_step_status(r3.id, 0, Status::Success, Some(0))
            .unwrap();
        assert_eq!(db.fail_interrupted_runs().unwrap(), 0);
        let c = db.get_run(r3.id).unwrap().unwrap();
        assert_eq!(c.status, Status::Success);
        assert_eq!(c.steps[0].status, Status::Success);
    }

    #[test]
    fn fail_interrupted_runs_trata_waiting() {
        let db = test_db();
        let p = db.create_pipeline(&pipeline_input("P")).unwrap();
        let run = db.create_run(&p, "manual", None, None, None).unwrap();
        db.set_run_status(run.id, Status::Waiting).unwrap();
        db.set_step_status(run.id, 0, Status::Waiting, None)
            .unwrap();
        assert!(!Status::Waiting.is_final());

        assert_eq!(db.fail_interrupted_runs().unwrap(), 1);
        let r = db.get_run(run.id).unwrap().unwrap();
        assert_eq!(r.status, Status::Failed);
        assert_eq!(r.steps[0].status, Status::Failed);
        assert_eq!(r.steps[1].status, Status::Skipped);
    }

    #[test]
    fn aprovacao_e_valores_do_run() {
        let db = test_db();
        let p = db.create_pipeline(&pipeline_input("P")).unwrap();
        let run = db.create_run(&p, "manual", None, None, None).unwrap();
        assert_eq!(run.approved_by, None);
        assert!(db.get_run_values(run.id).unwrap().is_empty());

        db.set_run_approval(run.id, "Ana", "2026-01-01T00:00:00-03:00")
            .unwrap();
        let r = db.get_run(run.id).unwrap().unwrap();
        assert_eq!(r.approved_by.as_deref(), Some("Ana"));
        assert_eq!(r.approved_at.as_deref(), Some("2026-01-01T00:00:00-03:00"));

        let values = vec![RunValue {
            key: "PLAIN".into(),
            value: "1".into(),
            secret: false,
            kind: crate::pipelines::EnvKind::Text,
            source: "pipeline".into(),
        }];
        db.set_run_values(run.id, &values).unwrap();
        assert_eq!(db.get_run_values(run.id).unwrap(), values);
    }

    #[test]
    fn previous_finished_status_ignora_cancelados() {
        let db = test_db();
        let p = db.create_pipeline(&pipeline_input("P")).unwrap();
        let r1 = db.create_run(&p, "manual", None, None, None).unwrap();
        let r2 = db.create_run(&p, "manual", None, None, None).unwrap();
        let r3 = db.create_run(&p, "manual", None, None, None).unwrap();
        assert_eq!(db.previous_finished_status(p.id, r1.id).unwrap(), None);
        db.set_run_status(r1.id, Status::Failed).unwrap();
        db.set_run_status(r2.id, Status::Cancelled).unwrap();
        assert_eq!(
            db.previous_finished_status(p.id, r3.id).unwrap(),
            Some(Status::Failed)
        );
        db.set_run_status(r2.id, Status::Success).unwrap();
        assert_eq!(
            db.previous_finished_status(p.id, r3.id).unwrap(),
            Some(Status::Success)
        );
    }

    #[test]
    fn get_log_page_percorre_12000_linhas() {
        let db = test_db();
        let p = db.create_pipeline(&pipeline_input("P")).unwrap();
        let run = db.create_run(&p, "manual", None, None, None).unwrap();
        let mut line = LogLine {
            run_id: run.id,
            step: 0,
            seq: 0,
            stream: "out".into(),
            text: "linha".into(),
            ts: now(),
        };
        for seq in 0..12000 {
            line.seq = seq;
            db.append_log(&line).unwrap();
        }

        let mut from = 0;
        for expected in [5000, 5000, 2000] {
            let page = db.get_log_page(run.id, 0, from, 5000).unwrap();
            assert_eq!(page.len(), expected);
            assert!(
                page.iter()
                    .map(|line| line.seq)
                    .eq(from..from + expected as i64)
            );
            from = page.last().unwrap().seq + 1;
        }
        assert!(db.get_log_page(run.id, 0, from, 5000).unwrap().is_empty());
    }

    #[test]
    fn append_log_e_get_logs_com_from_seq() {
        let db = test_db();
        let p = db.create_pipeline(&pipeline_input("P")).unwrap();
        let run = db.create_run(&p, "manual", None, None, None).unwrap();

        for seq in 0..5i64 {
            db.append_log(&LogLine {
                run_id: run.id,
                step: 0,
                seq,
                stream: "out".into(),
                text: format!("linha {seq}"),
                ts: now(),
            })
            .unwrap();
        }

        let all = db.get_log_page(run.id, 0, 0, 5000).unwrap();
        assert_eq!(all.len(), 5);
        assert_eq!(
            all.iter().map(|l| l.seq).collect::<Vec<_>>(),
            vec![0, 1, 2, 3, 4]
        );

        let from2 = db.get_log_page(run.id, 0, 2, 5000).unwrap();
        assert_eq!(from2.len(), 3);
        assert_eq!(
            from2.iter().map(|l| l.seq).collect::<Vec<_>>(),
            vec![2, 3, 4]
        );
        assert_eq!(from2[0].text, "linha 2");

        assert!(db.get_log_page(run.id, 1, 0, 5000).unwrap().is_empty());

        // INSERT OR IGNORE: seq repetido nao duplica
        db.append_log(&LogLine {
            run_id: run.id,
            step: 0,
            seq: 0,
            stream: "out".into(),
            text: "duplicada".into(),
            ts: now(),
        })
        .unwrap();
        assert_eq!(db.get_log_page(run.id, 0, 0, 5000).unwrap().len(), 5);
    }

    #[test]
    fn append_logs_grava_o_lote_inteiro() {
        let db = test_db();
        let p = db.create_pipeline(&pipeline_input("P")).unwrap();
        let run = db.create_run(&p, "manual", None, None, None).unwrap();
        let line = |seq: i64| LogLine {
            run_id: run.id,
            step: 1,
            seq,
            stream: "err".into(),
            text: format!("linha {seq}"),
            ts: now(),
        };
        db.append_logs(&(0..300).map(line).collect::<Vec<_>>())
            .unwrap();
        db.append_logs(&[]).unwrap();
        let lines = db.get_log_page(run.id, 1, 0, 5000).unwrap();
        assert_eq!(lines.len(), 300);
        assert!(lines.iter().map(|l| l.seq).eq(0..300));
        assert_eq!(lines[299].text, "linha 299");
    }

    #[test]
    fn retencao_apaga_logs_antigos_e_mantem_os_ultimos_runs() {
        let db = test_db();
        let loja = db.create_pipeline(&pipeline_input("Loja")).unwrap();
        let outro = db.create_pipeline(&pipeline_input("Outro")).unwrap();
        let old = in_days(-100);
        let make = |pipeline: &crate::pipelines::Pipeline, finished: Option<&str>| {
            let run = db.create_run(pipeline, "manual", None, None, None).unwrap();
            let lines: Vec<_> = (0..5)
                .map(|seq| LogLine {
                    run_id: run.id,
                    step: 0,
                    seq,
                    stream: "out".into(),
                    text: format!("linha {seq}"),
                    ts: now(),
                })
                .collect();
            db.append_logs(&lines).unwrap();
            if let Some(finished) = finished {
                db.lock()
                    .unwrap()
                    .execute(
                        "UPDATE runs SET status = 'success', finished_at = ?1 WHERE id = ?2",
                        params![finished, run.id],
                    )
                    .unwrap();
            }
            run.id
        };
        // Loja: um run ainda rodando, tres antigos e um novo. Outro: um antigo, que e o mais novo dele.
        let rodando = make(&loja, None);
        let antigo1 = make(&loja, Some(&old));
        let antigo2 = make(&loja, Some(&old));
        let recente_antigo = make(&loja, Some(&old));
        let novo = make(&loja, Some(&now()));
        let unico = make(&outro, Some(&old));

        // Mantem os 2 mais novos por pipeline; lotes de 3 linhas (cada run tem 5).
        let cutoff = in_days(-90);
        let mut steps = Vec::new();
        while let Some(done) = db.prune_logs_step(&cutoff, 2, 3).unwrap() {
            steps.push(done);
        }
        assert_eq!(steps, [false, true, false, true]);

        for id in [antigo1, antigo2] {
            let run = db.get_run(id).unwrap().unwrap();
            assert!(run.logs_pruned, "{id}");
            assert_eq!(run.status, Status::Success);
            assert_eq!(run.steps.len(), 2);
            assert_eq!(db.count_log_lines(id, 0).unwrap(), 0);
        }
        for id in [rodando, recente_antigo, novo, unico] {
            assert!(!db.get_run(id).unwrap().unwrap().logs_pruned, "{id}");
            assert_eq!(db.count_log_lines(id, 0).unwrap(), 5, "{id}");
        }
        // Nada mais a fazer.
        assert_eq!(db.prune_logs_step(&cutoff, 2, 3).unwrap(), None);
    }

    #[test]
    fn list_runs_ordem_decrescente_e_limit() {
        let db = test_db();
        let p = db.create_pipeline(&pipeline_input("P")).unwrap();
        let mut ids = Vec::new();
        for _ in 0..3 {
            ids.push(db.create_run(&p, "manual", None, None, None).unwrap().id);
        }
        let other = db.create_pipeline(&pipeline_input("Outro")).unwrap();
        let other_run = db.create_run(&other, "manual", None, None, None).unwrap();

        let runs = db.list_runs(Some(p.id), 10).unwrap();
        assert_eq!(runs.len(), 3);
        assert_eq!(
            runs.iter().map(|r| r.id).collect::<Vec<_>>(),
            vec![ids[2], ids[1], ids[0]]
        );
        assert!(runs.iter().all(|r| !r.steps.is_empty()));

        let limited = db.list_runs(Some(p.id), 2).unwrap();
        assert_eq!(limited.len(), 2);
        assert_eq!(limited[0].id, ids[2]);
        assert_eq!(limited[1].id, ids[1]);

        let all = db.list_runs(None, 10).unwrap();
        assert_eq!(all.len(), 4);
        assert_eq!(all[0].id, other_run.id);
    }

    #[test]
    fn set_step_suppressed_marca_so_o_passo() {
        let db = test_db();
        let mut input = pipeline_input("Loja");
        input.actions = vec![action("A"), action("B")];
        let pipeline = db.create_pipeline(&input).unwrap();
        let run = db
            .create_run(&pipeline, "manual", None, None, None)
            .unwrap();
        assert!(run.steps.iter().all(|step| !step.suppressed));
        db.set_step_suppressed(run.id, 1).unwrap();
        // O runner marca antes de publicar o status; o status final nao apaga a marca.
        db.set_step_status(run.id, 1, Status::Failed, Some(3))
            .unwrap();

        let got = db.get_run(run.id).unwrap().unwrap();
        assert_eq!(
            got.steps.iter().map(|s| s.suppressed).collect::<Vec<_>>(),
            [false, true]
        );
        assert_eq!(got.steps[1].status, Status::Failed);
        assert_eq!(got.steps[1].exit_code, Some(3));
        let listed = db.list_runs(Some(pipeline.id), 1).unwrap();
        assert_eq!(
            listed[0]
                .steps
                .iter()
                .map(|s| s.suppressed)
                .collect::<Vec<_>>(),
            [false, true]
        );
    }

    #[test]
    fn create_run_com_grupos_e_on_suppressed_no_fim() {
        let db = test_db();
        let mut inp = pipeline_input("Grupos");
        inp.actions = vec![action("build"), action("deploy")];
        inp.on_failure = vec![action("avisa falha")];
        inp.on_success = vec![action("avisa ok"), action("resumo")];
        inp.on_waiting = vec![action("avisa aprovação")];
        inp.on_suppressed = vec![action("avisa erro ignorado")];
        let p = db.create_pipeline(&inp).unwrap();

        let run = db.create_run(&p, "manual", None, None, None).unwrap();
        let expected_groups = vec![
            StepGroup::Main,
            StepGroup::Main,
            StepGroup::OnFailure,
            StepGroup::OnSuccess,
            StepGroup::OnSuccess,
            StepGroup::OnWaiting,
            StepGroup::OnSuppressed,
        ];
        assert_eq!(run.steps.len(), 7);
        assert_eq!(
            run.steps.iter().map(|s| s.index).collect::<Vec<_>>(),
            vec![0, 1, 2, 3, 4, 5, 6]
        );
        assert_eq!(
            run.steps.iter().map(|s| s.group).collect::<Vec<_>>(),
            expected_groups
        );
        assert_eq!(
            run.steps
                .iter()
                .map(|s| s.name.as_str())
                .collect::<Vec<_>>(),
            vec![
                "build",
                "deploy",
                "avisa falha",
                "avisa ok",
                "resumo",
                "avisa aprovação",
                "avisa erro ignorado"
            ]
        );

        let got = db.get_run(run.id).unwrap().unwrap();
        assert_eq!(got, run);
        assert_eq!(
            got.steps.iter().map(|s| s.group).collect::<Vec<_>>(),
            expected_groups
        );

        // fail_interrupted_runs continua marcando todos os passos.
        db.set_run_status(run.id, Status::Running).unwrap();
        assert_eq!(db.fail_interrupted_runs().unwrap(), 1);
        let failed = db.get_run(run.id).unwrap().unwrap();
        assert_eq!(failed.status, Status::Failed);
        assert_eq!(failed.steps.len(), 7);
        assert_eq!(
            failed.steps.iter().map(|s| s.group).collect::<Vec<_>>(),
            expected_groups
        );
        assert!(failed.steps.iter().all(|s| s.status == Status::Skipped));
    }
}
