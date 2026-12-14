//! Linha do tempo no banco (tabela `activity`): pushes com o JSON de `PushActivity` e execucoes
//! apontando para `runs` (status lido na hora, pelo JOIN). Cada projeto guarda no maximo
//! `MAX_PER_PROJECT` registros; a cada insercao os mais antigos do projeto saem.

use crate::activity::{ActivityKind, ActivityRun, MAX_PER_PROJECT, PushActivity};
use crate::infra::db::Db;
use crate::infra::{Id, now};
use crate::runs::Status;
use anyhow::{Context, Result, anyhow};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};

/// Tamanhos maximos (em caracteres) dos campos de um push antes de gravar.
const MAX_REPOSITORY: usize = 200;
const MAX_REF_NAME: usize = 255;
const MAX_TRIGGERED_BY: usize = 200;
const MAX_COMMIT_MESSAGE: usize = 300;
const MAX_PIPELINE_NAME: usize = 200;

/// Linha lida do banco antes do filtro de permissao (push com JSON; run com os dados do run).
#[derive(Debug)]
pub struct ActivityRow {
    pub id: Id,
    pub created_at: String,
    pub entry: RowEntry,
}

/// `Unreadable`: push com JSON ilegivel ou run que sumiu; a API pula, mas conta para o cursor.
#[derive(Debug)]
pub enum RowEntry {
    Push(PushActivity),
    Run(ActivityRun),
    Unreadable,
}

impl Db {
    /// Grava um push e apaga o excedente do projeto. Devolve o id.
    pub fn record_push(&self, project_id: Id, push: &PushActivity) -> Result<Id> {
        let json = serde_json::to_string(&clipped(push)).context("serializando o push")?;
        let mut conn = self.lock()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            "INSERT INTO activity (project_id, kind, created_at, pipeline_id, run_id, push)
             VALUES (?1, 'push', ?2, NULL, NULL, ?3)",
            params![project_id, now(), json],
        )?;
        let id = tx.last_insert_rowid();
        prune(&tx, project_id)?;
        tx.commit()?;
        Ok(id)
    }

    /// Ate `limit` linhas fisicas do projeto com id < `before` (None = do mais novo), mais novas primeiro
    /// (inclusive as `Unreadable`, para a paginacao andar pelas linhas reais).
    pub fn list_activity(
        &self,
        project_id: Id,
        before: Option<Id>,
        limit: usize,
        kind: Option<ActivityKind>,
    ) -> Result<Vec<ActivityRow>> {
        let conn = self.lock()?;
        let mut stmt = conn.prepare(
            "SELECT a.id, a.kind, a.created_at, a.push, r.id, r.pipeline_id, p.name, r.number, r.status,
                    r.trigger, r.triggered_by, r.branch, r.commit_sha, r.commit_message, r.started_at,
                    r.finished_at,
                    EXISTS(SELECT 1 FROM run_steps s WHERE s.run_id = r.id AND s.suppressed = 1)
               FROM activity a
               LEFT JOIN runs r ON r.id = a.run_id
               LEFT JOIN pipelines p ON p.id = r.pipeline_id
              WHERE a.project_id = ?1 AND a.id < ?2 AND (?3 IS NULL OR a.kind = ?3)
              ORDER BY a.id DESC LIMIT ?4",
        )?;
        let limit = i64::try_from(limit).unwrap_or(i64::MAX);
        let rows = stmt
            .query_map(
                params![
                    project_id,
                    before.unwrap_or(i64::MAX),
                    kind.map(ActivityKind::as_str),
                    limit
                ],
                read_row,
            )?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }
}

/// Linha "run" na mesma transacao do INSERT do run (chamada por create_run_on_branch). O projeto e lido do
/// banco na propria transacao (o `Pipeline` em memoria pode ser uma copia antiga, de antes de mudar de projeto).
/// Devolve o projeto, para o `prune`.
pub(crate) fn insert_run(
    conn: &Connection,
    pipeline_id: Id,
    run_id: Id,
    created_at: &str,
) -> Result<Id> {
    conn.query_row(
        "INSERT INTO activity (project_id, kind, created_at, pipeline_id, run_id)
         SELECT project_id, 'run', ?2, id, ?3 FROM pipelines WHERE id = ?1
         RETURNING project_id",
        params![pipeline_id, created_at, run_id],
        |row| row.get(0),
    )
    .optional()?
    .ok_or_else(|| anyhow!("pipeline {pipeline_id} nao encontrado ao registrar a atividade"))
}

/// Mantem so os MAX_PER_PROJECT registros mais novos do projeto.
pub(crate) fn prune(conn: &Connection, project_id: Id) -> Result<()> {
    conn.execute(
        "DELETE FROM activity
          WHERE project_id = ?1
            AND id <= (SELECT id FROM activity WHERE project_id = ?1
                        ORDER BY id DESC LIMIT 1 OFFSET ?2)",
        params![project_id, MAX_PER_PROJECT],
    )?;
    Ok(())
}

/// Corta o que passar de `max` caracteres, terminando com reticencias (um caractere so).
fn clip(value: &str, max: usize) -> String {
    if value.chars().count() <= max {
        return value.to_owned();
    }
    let mut cut: String = value.chars().take(max.saturating_sub(1)).collect();
    cut.push('…');
    cut
}

/// Copia do push com os campos dentro dos limites (o corpo autenticado pode ter ate 2 MiB).
fn clipped(push: &PushActivity) -> PushActivity {
    let mut push = push.clone();
    push.repository = push.repository.map(|value| clip(&value, MAX_REPOSITORY));
    push.ref_name = clip(&push.ref_name, MAX_REF_NAME);
    push.triggered_by = push
        .triggered_by
        .map(|value| clip(&value, MAX_TRIGGERED_BY));
    push.commit_message = push.commit_message.map(|message| {
        let first = message.lines().next().unwrap_or_default();
        clip(first, MAX_COMMIT_MESSAGE)
    });
    for pipeline in &mut push.pipelines {
        pipeline.name = clip(&pipeline.name, MAX_PIPELINE_NAME);
    }
    push
}

fn read_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<ActivityRow> {
    let id: Id = row.get(0)?;
    let kind: String = row.get(1)?;
    let created_at: String = row.get(2)?;
    let entry = match kind.as_str() {
        "push" => {
            let json: Option<String> = row.get(3)?;
            match json.as_deref().map(serde_json::from_str::<PushActivity>) {
                Some(Ok(push)) => RowEntry::Push(push),
                Some(Err(error)) => {
                    tracing::warn!(activity_id = id, %error, "push ilegivel na atividade");
                    RowEntry::Unreadable
                }
                None => {
                    tracing::warn!(activity_id = id, "push sem dados na atividade");
                    RowEntry::Unreadable
                }
            }
        }
        "run" => read_run(id, row)?,
        other => {
            tracing::warn!(
                activity_id = id,
                kind = other,
                "tipo desconhecido na atividade"
            );
            RowEntry::Unreadable
        }
    };
    Ok(ActivityRow {
        id,
        created_at,
        entry,
    })
}

fn read_run(id: Id, row: &rusqlite::Row<'_>) -> rusqlite::Result<RowEntry> {
    let run_id: Option<Id> = row.get(4)?;
    let pipeline_name: Option<String> = row.get(6)?;
    let (Some(run_id), Some(pipeline_name)) = (run_id, pipeline_name) else {
        tracing::warn!(activity_id = id, "execucao da atividade nao existe mais");
        return Ok(RowEntry::Unreadable);
    };
    let status: String = row.get(8)?;
    let Some(status) = Status::parse(&status) else {
        tracing::warn!(
            activity_id = id,
            run_id,
            status,
            "status desconhecido na atividade"
        );
        return Ok(RowEntry::Unreadable);
    };
    Ok(RowEntry::Run(ActivityRun {
        suppressed: row.get(16)?,
        run_id,
        pipeline_id: row.get(5)?,
        pipeline_name,
        number: row.get(7)?,
        status,
        trigger: row.get(9)?,
        triggered_by: row.get(10)?,
        branch: row.get(11)?,
        commit: row.get(12)?,
        commit_message: row.get(13)?,
        started_at: row.get(14)?,
        finished_at: row.get(15)?,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::activity::{PipelineSkip, PushPipeline, PushReason};
    use crate::infra::db::test_support::*;

    fn push(ref_name: &str) -> PushActivity {
        PushActivity {
            repository: Some("minha-org/loja".into()),
            ref_type: "branch".into(),
            ref_name: ref_name.into(),
            commit: Some("1a2b3c4d".into()),
            commit_message: Some("Corrige o carrinho".into()),
            triggered_by: Some("deploy".into()),
            reason: None,
            pipelines: vec![],
        }
    }

    fn project(db: &Db, name: &str) -> Id {
        db.create_project(&project_input(name, vec![])).unwrap().id
    }

    fn pipeline_in(db: &Db, project_id: Id, name: &str) -> crate::pipelines::Pipeline {
        let mut input = pipeline_input(name);
        input.project_id = project_id;
        db.create_pipeline(&input).unwrap()
    }

    fn count(db: &Db, project_id: Id) -> i64 {
        db.lock()
            .unwrap()
            .query_row(
                "SELECT COUNT(*) FROM activity WHERE project_id = ?1",
                [project_id],
                |row| row.get(0),
            )
            .unwrap()
    }

    fn all(db: &Db, project_id: Id) -> Vec<ActivityRow> {
        db.list_activity(project_id, None, 5000, None).unwrap()
    }

    fn run_ids(rows: &[ActivityRow]) -> Vec<Id> {
        rows.iter()
            .filter_map(|row| match &row.entry {
                RowEntry::Run(run) => Some(run.run_id),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn registra_push_e_lista_do_mais_novo_para_o_mais_antigo() {
        let db = test_db();
        let loja = project(&db, "Loja");
        let pipeline = pipeline_in(&db, loja, "Deploy");
        let mut first = push("develop");
        first.pipelines = vec![PushPipeline {
            pipeline_id: pipeline.id,
            name: "Deploy".into(),
            run_id: None,
            run_number: None,
            skipped: Some(PipelineSkip::Paused),
        }];
        first.reason = Some(PushReason::AllOff);
        let mut second = push("main");
        second.ref_type = "tag".into();
        second.reason = Some(PushReason::Tag);
        let first_id = db.record_push(loja, &first).unwrap();
        let second_id = db.record_push(loja, &second).unwrap();
        let run = db
            .create_run_on_branch(&pipeline, "release/1", "push", Some("deploy"), None, None)
            .unwrap();

        let rows = all(&db, loja);
        assert_eq!(rows.len(), 3);
        assert!(rows[0].id > second_id && second_id > first_id);
        match &rows[0].entry {
            RowEntry::Run(read) => {
                assert_eq!(read.run_id, run.id);
                assert_eq!(read.pipeline_id, pipeline.id);
                assert_eq!(read.pipeline_name, "Deploy");
                assert_eq!(read.number, 1);
                assert_eq!(read.status, Status::Queued);
                assert_eq!(read.branch.as_deref(), Some("release/1"));
                assert_eq!(read.trigger, "push");
                assert!(!read.suppressed);
            }
            other => panic!("esperava run: {other:?}"),
        }
        match (&rows[1].entry, &rows[2].entry) {
            (RowEntry::Push(a), RowEntry::Push(b)) => {
                assert_eq!(a, &second);
                assert_eq!(b, &first);
            }
            other => panic!("esperava dois pushes: {other:?}"),
        }
        assert_eq!(rows[1].id, second_id);
        assert!(!rows[1].created_at.is_empty());
    }

    #[test]
    fn create_run_entra_na_atividade_do_projeto() {
        let db = test_db();
        let outro = project(&db, "Outro");
        let loja = project(&db, "Loja");
        let pipeline = pipeline_in(&db, loja, "Deploy");
        let run = db
            .create_run(&pipeline, "manual", Some("Ana"), Some("1a2b3c4d"), None)
            .unwrap();
        assert!(all(&db, outro).is_empty());
        let read = |db: &Db| match &all(db, loja)[..] {
            [row] => match &row.entry {
                RowEntry::Run(read) => read.clone(),
                other => panic!("esperava run: {other:?}"),
            },
            rows => panic!("esperava uma linha: {rows:?}"),
        };
        let first = read(&db);
        assert_eq!(first.run_id, run.id);
        assert_eq!(first.status, Status::Queued);
        assert_eq!(first.triggered_by.as_deref(), Some("Ana"));
        assert_eq!(first.commit.as_deref(), Some("1a2b3c4d"));
        assert_eq!(first.started_at, None);

        db.set_run_status(run.id, Status::Running).unwrap();
        db.set_run_status(run.id, Status::Success).unwrap();
        db.lock()
            .unwrap()
            .execute(
                "UPDATE run_steps SET suppressed = 1 WHERE run_id = ?1 AND idx = 0",
                [run.id],
            )
            .unwrap();
        let now = read(&db);
        assert_eq!(now.status, Status::Success);
        assert!(now.started_at.is_some() && now.finished_at.is_some());
        assert!(now.suppressed);
    }

    #[test]
    fn mantem_so_os_1000_mais_recentes_por_projeto() {
        let db = test_db();
        let a = project(&db, "Loja");
        let b = project(&db, "Outro");
        for index in 0..1005 {
            db.record_push(a, &push(&format!("p{index}"))).unwrap();
            if index < 3 {
                db.record_push(b, &push(&format!("b{index}"))).unwrap();
            }
        }
        assert_eq!(count(&db, a), MAX_PER_PROJECT);
        assert_eq!(count(&db, b), 3);
        let rows = all(&db, a);
        assert_eq!(rows.len(), 1000);
        match &rows.last().unwrap().entry {
            // O mais antigo que ficou e o 6o gravado (p0..p4 sairam).
            RowEntry::Push(oldest) => assert_eq!(oldest.ref_name, "p5"),
            other => panic!("esperava push: {other:?}"),
        }
        match &rows[0].entry {
            RowEntry::Push(newest) => assert_eq!(newest.ref_name, "p1004"),
            other => panic!("esperava push: {other:?}"),
        }
    }

    #[test]
    fn paginacao_e_filtro_por_tipo() {
        let db = test_db();
        let loja = project(&db, "Loja");
        let pipeline = pipeline_in(&db, loja, "Deploy");
        for index in 0..3 {
            db.record_push(loja, &push(&format!("p{index}"))).unwrap();
            if index < 2 {
                db.create_run(&pipeline, "manual", None, None, None)
                    .unwrap();
            }
        }
        let mut seen = Vec::new();
        let mut before = None;
        loop {
            let rows = db.list_activity(loja, before, 2, None).unwrap();
            assert!(rows.len() <= 2);
            seen.extend(rows.iter().map(|row| row.id));
            if rows.len() < 2 {
                break;
            }
            before = rows.last().map(|row| row.id);
        }
        let expected: Vec<Id> = all(&db, loja).iter().map(|row| row.id).collect();
        assert_eq!(seen, expected);
        let unique: std::collections::HashSet<Id> = seen.iter().copied().collect();
        assert_eq!(unique.len(), 5);

        let pushes = db
            .list_activity(loja, None, 50, Some(ActivityKind::Push))
            .unwrap();
        assert_eq!(pushes.len(), 3);
        assert!(
            pushes
                .iter()
                .all(|row| matches!(row.entry, RowEntry::Push(_)))
        );
        let runs = db
            .list_activity(loja, None, 50, Some(ActivityKind::Run))
            .unwrap();
        assert_eq!(runs.len(), 2);
        assert!(runs.iter().all(|row| matches!(row.entry, RowEntry::Run(_))));
        // `before` respeita o filtro: so pushes mais antigos que o segundo.
        let older = db
            .list_activity(loja, Some(pushes[1].id), 50, Some(ActivityKind::Push))
            .unwrap();
        assert_eq!(older.len(), 1);
        assert_eq!(older[0].id, pushes[2].id);
    }

    #[test]
    fn apagar_pipeline_remove_as_execucoes_da_atividade() {
        let db = test_db();
        let loja = project(&db, "Loja");
        let pipeline = pipeline_in(&db, loja, "Deploy");
        let other = pipeline_in(&db, loja, "Outro");
        db.create_run(&pipeline, "manual", None, None, None)
            .unwrap();
        db.record_push(loja, &push("develop")).unwrap();
        db.create_run(&pipeline, "manual", None, None, None)
            .unwrap();
        let kept = db.create_run(&other, "manual", None, None, None).unwrap();
        assert_eq!(count(&db, loja), 4);

        db.lock()
            .unwrap()
            .execute("DELETE FROM pipelines WHERE id = ?1", [pipeline.id])
            .unwrap();
        let rows = all(&db, loja);
        assert_eq!(rows.len(), 2);
        assert_eq!(run_ids(&rows), vec![kept.id]);
        assert!(matches!(rows[1].entry, RowEntry::Push(_)));
    }

    #[test]
    fn mover_pipeline_de_projeto_leva_as_execucoes() {
        let db = test_db();
        let a = project(&db, "Loja");
        let b = project(&db, "Outro");
        let pipeline = pipeline_in(&db, a, "Deploy");
        let first = db
            .create_run(&pipeline, "manual", None, None, None)
            .unwrap();
        let second = db
            .create_run(&pipeline, "manual", None, None, None)
            .unwrap();
        db.record_push(a, &push("develop")).unwrap();

        let mut input = pipeline_input("Deploy");
        input.project_id = b;
        db.update_pipeline(pipeline.id, &input).unwrap().unwrap();
        let in_a = all(&db, a);
        assert_eq!(in_a.len(), 1, "o push fica no projeto de origem");
        assert!(matches!(in_a[0].entry, RowEntry::Push(_)));
        assert_eq!(run_ids(&all(&db, b)), vec![second.id, first.id]);

        // Destino ja cheio: depois de mover continua com o maximo.
        let c = project(&db, "Cheio");
        for index in 0..MAX_PER_PROJECT {
            db.record_push(c, &push(&format!("c{index}"))).unwrap();
        }
        assert_eq!(count(&db, c), MAX_PER_PROJECT);
        input.project_id = c;
        db.update_pipeline(pipeline.id, &input).unwrap().unwrap();
        assert_eq!(count(&db, c), MAX_PER_PROJECT);
        assert_eq!(count(&db, b), 0);
        // Mudar outro campo, sem trocar de projeto, nao mexe na atividade.
        input.name = "Deploy novo".into();
        db.update_pipeline(pipeline.id, &input).unwrap().unwrap();
        assert_eq!(count(&db, c), MAX_PER_PROJECT);
    }

    #[test]
    fn run_de_copia_antiga_vai_para_o_projeto_atual() {
        let db = test_db();
        let a = project(&db, "Loja");
        let b = project(&db, "Outro");
        let copy = pipeline_in(&db, a, "Deploy");
        let mut input = pipeline_input("Deploy");
        input.project_id = b;
        db.update_pipeline(copy.id, &input).unwrap().unwrap();
        assert_eq!(copy.project_id, a);

        let run = db
            .create_run_on_branch(&copy, "main", "push", None, None, None)
            .unwrap();
        assert!(all(&db, a).is_empty());
        assert_eq!(run_ids(&all(&db, b)), vec![run.id]);
    }

    #[test]
    fn push_com_campos_grandes_e_cortado() {
        let db = test_db();
        let loja = project(&db, "Loja");
        let mut big = push(&"r".repeat(1000));
        big.repository = Some("o".repeat(1000));
        big.triggered_by = Some("a".repeat(1000));
        big.commit_message = Some(format!(
            "{}\n{}\n{}",
            "x".repeat(10_000),
            "y".repeat(100),
            "z"
        ));
        big.pipelines = vec![PushPipeline {
            pipeline_id: 1,
            name: "n".repeat(1000),
            run_id: Some(1),
            run_number: Some(1),
            skipped: None,
        }];
        db.record_push(loja, &big).unwrap();
        let stored = match &all(&db, loja)[0].entry {
            RowEntry::Push(stored) => stored.clone(),
            other => panic!("esperava push: {other:?}"),
        };
        let message = stored.commit_message.unwrap();
        assert_eq!(message.chars().count(), 300);
        assert!(message.starts_with('x') && message.ends_with('…'));
        assert!(!message.contains('\n') && !message.contains('y'));
        let len = |value: &str| value.chars().count();
        assert_eq!(len(stored.repository.as_deref().unwrap()), 200);
        assert_eq!(len(&stored.ref_name), 255);
        assert_eq!(len(stored.triggered_by.as_deref().unwrap()), 200);
        assert_eq!(len(&stored.pipelines[0].name), 200);
        assert!(stored.ref_name.ends_with('…'));

        // Mensagem curta de varias linhas: so a primeira, sem corte.
        let mut short = push("develop");
        short.commit_message = Some("Primeira linha\nSegunda".into());
        db.record_push(loja, &short).unwrap();
        match &all(&db, loja)[0].entry {
            RowEntry::Push(stored) => {
                assert_eq!(stored.commit_message.as_deref(), Some("Primeira linha"));
                assert_eq!(stored.ref_name, "develop");
            }
            other => panic!("esperava push: {other:?}"),
        }
    }

    #[test]
    fn apagar_projeto_remove_a_atividade() {
        let db = test_db();
        let loja = project(&db, "Loja");
        let outro = project(&db, "Outro");
        db.record_push(loja, &push("develop")).unwrap();
        db.record_push(loja, &push("main")).unwrap();
        db.record_push(outro, &push("main")).unwrap();
        assert!(matches!(
            db.delete_project(loja).unwrap(),
            crate::projects::store::DeleteProject::Deleted
        ));
        assert_eq!(count(&db, loja), 0);
        assert_eq!(count(&db, outro), 1);
    }
}
