//! Persistencia em SQLite (um arquivo, sem servidor): conexao, schema e migracoes.
//!
//! Regras:
//! - `Db` e barato de clonar (Arc interno) e seguro entre threads.
//! - Todas as funcoes sao sincronas; quem chama de codigo async usa `tokio::task::spawn_blocking`
//!   ou aceita o bloqueio curto (operacoes pequenas).
//! - As consultas de cada dominio ficam no `store.rs` dele (`impl Db` em cada um): pipelines, runs,
//!   projects e users.

use crate::infra::now;
use anyhow::{Context, Result, anyhow};
use std::path::Path;
use std::sync::{Arc, Mutex};

#[derive(Clone)]
pub struct Db {
    conn: Arc<Mutex<rusqlite::Connection>>,
}

impl Db {
    /// Abre (ou cria) o banco e aplica o schema. Use ":memory:" nos testes.
    pub fn open(path: &Path) -> Result<Db> {
        let conn = rusqlite::Connection::open(path)
            .with_context(|| format!("abrindo banco {}", path.display()))?;
        // Em ":memory:" o journal_mode nao vira WAL; o erro/valor "memory" e esperado e ignorado.
        let _ = conn.query_row("PRAGMA journal_mode=WAL", [], |_| Ok(()));
        // Com WAL, NORMAL so sincroniza o disco no checkpoint: um commit por lote de log fica barato e
        // uma queda do processo nao perde nada (so uma queda de energia pode perder os ultimos commits).
        conn.execute_batch(
            "PRAGMA foreign_keys=ON;
             PRAGMA busy_timeout=5000;
             PRAGMA synchronous=NORMAL;",
        )?;
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS pipelines (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                name TEXT NOT NULL,
                branch TEXT NOT NULL,
                trigger TEXT NOT NULL,
                workdir TEXT NOT NULL,
                env TEXT NOT NULL,
                actions TEXT NOT NULL,
                on_failure TEXT NOT NULL DEFAULT '[]',
                on_success TEXT NOT NULL DEFAULT '[]',
                member_access TEXT NOT NULL DEFAULT 'run',
                created_at TEXT,
                updated_at TEXT
             );
             CREATE TABLE IF NOT EXISTS runs (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                pipeline_id INTEGER NOT NULL REFERENCES pipelines(id) ON DELETE CASCADE,
                number INTEGER NOT NULL,
                status TEXT NOT NULL,
                trigger TEXT NOT NULL,
                triggered_by TEXT,
                commit_sha TEXT,
                commit_message TEXT,
                started_at TEXT,
                finished_at TEXT,
                created_at TEXT NOT NULL
             );
             CREATE TABLE IF NOT EXISTS run_steps (
                run_id INTEGER NOT NULL REFERENCES runs(id) ON DELETE CASCADE,
                idx INTEGER NOT NULL,
                name TEXT NOT NULL,
                status TEXT NOT NULL,
                grp TEXT NOT NULL DEFAULT 'main',
                exit_code INTEGER,
                started_at TEXT,
                finished_at TEXT,
                PRIMARY KEY (run_id, idx)
             );
             CREATE TABLE IF NOT EXISTS logs (
                run_id INTEGER NOT NULL REFERENCES runs(id) ON DELETE CASCADE,
                step INTEGER NOT NULL,
                seq INTEGER NOT NULL,
                stream TEXT NOT NULL,
                text TEXT NOT NULL,
                ts TEXT NOT NULL,
                PRIMARY KEY (run_id, step, seq)
             );
             CREATE INDEX IF NOT EXISTS idx_runs_pipeline ON runs(pipeline_id, id);
             CREATE TABLE IF NOT EXISTS projects (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                name TEXT NOT NULL,
                description TEXT NOT NULL DEFAULT '',
                repo TEXT,
                env TEXT NOT NULL DEFAULT '[]',
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL
             );
             CREATE TABLE IF NOT EXISTS settings (
                key TEXT PRIMARY KEY,
                value TEXT NOT NULL
             );
             CREATE TABLE IF NOT EXISTS project_members (
                project_id INTEGER NOT NULL,
                user_id INTEGER NOT NULL,
                PRIMARY KEY (project_id, user_id)
             );
             CREATE TABLE IF NOT EXISTS users (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                username TEXT NOT NULL UNIQUE,
                name TEXT NOT NULL,
                role TEXT NOT NULL DEFAULT 'member',
                active INTEGER NOT NULL DEFAULT 1,
                password_hash TEXT NOT NULL,
                created_at TEXT NOT NULL
             );
             CREATE TABLE IF NOT EXISTS pipeline_permissions (
                pipeline_id INTEGER NOT NULL REFERENCES pipelines(id) ON DELETE CASCADE,
                user_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
                level TEXT NOT NULL,
                PRIMARY KEY (pipeline_id, user_id)
             );
             CREATE TABLE IF NOT EXISTS sessions (
                token_hash TEXT PRIMARY KEY,
                user_id INTEGER NOT NULL,
                created_at TEXT NOT NULL,
                expires_at TEXT NOT NULL
             );
             CREATE INDEX IF NOT EXISTS idx_sessions_user ON sessions(user_id);
             CREATE TABLE IF NOT EXISTS integrations (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                project_id INTEGER,
                kind TEXT NOT NULL,
                name TEXT NOT NULL,
                settings TEXT NOT NULL DEFAULT '{}',
                secrets TEXT NOT NULL DEFAULT '{}',
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL
             );
             CREATE INDEX IF NOT EXISTS idx_integrations_project ON integrations(project_id);
             CREATE TABLE IF NOT EXISTS deploy_targets (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                pipeline_id INTEGER NOT NULL REFERENCES pipelines(id) ON DELETE CASCADE,
                key TEXT NOT NULL,
                kind TEXT NOT NULL,
                action_name TEXT NOT NULL,
                target TEXT NOT NULL,
                commit_sha TEXT,
                files INTEGER NOT NULL,
                manifest TEXT NOT NULL,
                run_id INTEGER,
                updated_at TEXT NOT NULL,
                UNIQUE (pipeline_id, key)
             );
             CREATE TABLE IF NOT EXISTS activity (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                project_id INTEGER NOT NULL,
                kind TEXT NOT NULL,
                created_at TEXT NOT NULL,
                pipeline_id INTEGER,
                run_id INTEGER REFERENCES runs(id) ON DELETE CASCADE,
                push TEXT
             );
             CREATE INDEX IF NOT EXISTS idx_activity_project ON activity(project_id, id);
             CREATE INDEX IF NOT EXISTS idx_activity_run ON activity(run_id);",
        )?;
        // Bancos criados antes dos hooks/grupos ganham as colunas aqui.
        ensure_column(
            &conn,
            "pipelines",
            "on_failure",
            "TEXT NOT NULL DEFAULT '[]'",
        )?;
        ensure_column(
            &conn,
            "pipelines",
            "on_success",
            "TEXT NOT NULL DEFAULT '[]'",
        )?;
        ensure_column(
            &conn,
            "pipelines",
            "member_access",
            "TEXT NOT NULL DEFAULT 'run'",
        )?;
        ensure_column(&conn, "run_steps", "grp", "TEXT NOT NULL DEFAULT 'main'")?;
        // Grupo Ao ignorar erro e marca de erro ignorado no passo.
        ensure_column(
            &conn,
            "pipelines",
            "on_suppressed",
            "TEXT NOT NULL DEFAULT '[]'",
        )?;
        ensure_column(
            &conn,
            "run_steps",
            "suppressed",
            "INTEGER NOT NULL DEFAULT 0",
        )?;
        // Changeset do run (base, head e o JSON de Changeset).
        ensure_column(&conn, "runs", "pre_commit", "TEXT")?;
        ensure_column(&conn, "runs", "head_commit", "TEXT")?;
        ensure_column(&conn, "runs", "changes", "TEXT")?;
        // Bancos criados antes dos projetos ganham a coluna e o projeto "Geral" (uma unica vez).
        ensure_column(
            &conn,
            "pipelines",
            "project_id",
            "INTEGER NOT NULL DEFAULT 0",
        )?;
        ensure_column(&conn, "projects", "env", "TEXT NOT NULL DEFAULT '[]'")?;
        // Webhook do projeto (POST /hooks/{webhook_key}); segredo NULL = desligado.
        ensure_column(&conn, "projects", "webhook_secret", "TEXT")?;
        ensure_column(&conn, "projects", "webhook_key", "TEXT")?;
        crate::projects::store::fill_webhook_keys(&conn)?;
        migrate_pipelines_project(&conn)?;
        // Grupos "Voltou ao normal" e "Ao cancelar".
        ensure_column(
            &conn,
            "pipelines",
            "on_recovery",
            "TEXT NOT NULL DEFAULT '[]'",
        )?;
        ensure_column(
            &conn,
            "pipelines",
            "on_cancel",
            "TEXT NOT NULL DEFAULT '[]'",
        )?;
        ensure_column(
            &conn,
            "pipelines",
            "on_waiting",
            "TEXT NOT NULL DEFAULT '[]'",
        )?;
        // Valores usados no run (aba Valores): JSON de [RunValue], secretos ja mascarados.
        ensure_column(&conn, "runs", "vals", "TEXT")?;
        // Aprovacao: quem aprovou/rejeitou e quando (acao Approval).
        ensure_column(&conn, "runs", "approved_by", "TEXT")?;
        ensure_column(&conn, "runs", "approved_at", "TEXT")?;
        // Pacote 1: link do site, desligar pipeline, exigir comentario, fila esperta, agendamento.
        ensure_column(&conn, "pipelines", "site_url", "TEXT")?;
        ensure_column(&conn, "pipelines", "disabled", "INTEGER NOT NULL DEFAULT 0")?;
        ensure_column(
            &conn,
            "pipelines",
            "require_comment",
            "INTEGER NOT NULL DEFAULT 0",
        )?;
        // Pipelines antigos: fila esperta desligada (pipelines novos ligam pela interface).
        ensure_column(
            &conn,
            "pipelines",
            "skip_queued",
            "INTEGER NOT NULL DEFAULT 0",
        )?;
        ensure_column(&conn, "pipelines", "schedule", "TEXT")?;
        // Pausar apos falhas: limite, estado da pausa e contador.
        ensure_column(
            &conn,
            "pipelines",
            "pause_after_failures",
            "INTEGER NOT NULL DEFAULT 0",
        )?;
        ensure_column(&conn, "pipelines", "paused_at", "TEXT")?;
        ensure_column(&conn, "pipelines", "paused_run_id", "INTEGER")?;
        ensure_column(&conn, "pipelines", "paused_failures", "INTEGER")?;
        ensure_column(
            &conn,
            "pipelines",
            "consecutive_failures",
            "INTEGER NOT NULL DEFAULT 0",
        )?;
        // Comentario e variaveis do run (modal Executar).
        ensure_column(&conn, "runs", "comment", "TEXT")?;
        ensure_column(&conn, "runs", "run_vars", "TEXT")?;
        // Run encerrado pela acao Encerrar execucao.
        ensure_column(&conn, "runs", "early_exit", "INTEGER NOT NULL DEFAULT 0")?;
        // Tempo limite da execucao inteira (NULL = sem limite) e a marca do run que estourou.
        ensure_column(&conn, "pipelines", "timeout_secs", "INTEGER")?;
        ensure_column(&conn, "runs", "timed_out", "INTEGER NOT NULL DEFAULT 0")?;
        // Branch real do run; NULL em runs antigos.
        ensure_column(&conn, "runs", "branch", "TEXT")?;
        // Log apagado pela retencao (runs::store::prune_logs_step).
        ensure_column(&conn, "runs", "logs_pruned", "INTEGER NOT NULL DEFAULT 0")?;
        // Badge de status: chave aleatoria da URL publica.
        ensure_column(&conn, "pipelines", "badge_key", "TEXT")?;
        crate::pipelines::store::fill_badge_keys(&conn)?;
        conn.execute_batch(
            "CREATE INDEX IF NOT EXISTS idx_pipelines_project ON pipelines(project_id);
             CREATE INDEX IF NOT EXISTS idx_runs_pipeline_branch ON runs(pipeline_id, branch, id);",
        )?;
        Ok(Db {
            conn: Arc::new(Mutex::new(conn)),
        })
    }

    pub(crate) fn lock(&self) -> Result<std::sync::MutexGuard<'_, rusqlite::Connection>> {
        self.conn.lock().map_err(|_| anyhow!("db lock"))
    }
}

/// Adiciona `column` em `table` se ela ainda nao existir (migracao de bancos antigos).
fn ensure_column(
    conn: &rusqlite::Connection,
    table: &str,
    column: &str,
    definition: &str,
) -> Result<()> {
    let mut stmt = conn
        .prepare(&format!("PRAGMA table_info({table})"))
        .with_context(|| format!("lendo colunas de {table}"))?;
    let columns: Vec<String> = stmt
        .query_map([], |row| row.get::<_, String>(1))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    drop(stmt);
    if !columns.iter().any(|c| c == column) {
        conn.execute_batch(&format!(
            "ALTER TABLE {table} ADD COLUMN {column} {definition}"
        ))
        .with_context(|| format!("adicionando coluna {table}.{column}"))?;
    }
    Ok(())
}

/// Bancos antigos: pipelines.project_id = 0 sao movidos para o projeto "Geral" (so cria se preciso,
/// entao abrir o banco de novo nao duplica o projeto).
fn migrate_pipelines_project(conn: &rusqlite::Connection) -> Result<()> {
    let orfaos: i64 = conn.query_row(
        "SELECT COUNT(*) FROM pipelines WHERE project_id = 0",
        [],
        |row| row.get(0),
    )?;
    if orfaos == 0 {
        return Ok(());
    }
    let tx = conn.unchecked_transaction()?;
    let ts = now();
    tx.execute(
        "INSERT INTO projects (name, description, repo, created_at, updated_at)
         VALUES ('Geral', 'Criado na migracao', NULL, ?1, ?1)",
        [&ts],
    )?;
    let project_id = tx.last_insert_rowid();
    tx.execute(
        "UPDATE pipelines SET project_id = ?1 WHERE project_id = 0",
        [project_id],
    )?;
    tx.commit()?;
    Ok(())
}

/// Ajudantes dos testes de banco de todos os dominios.
#[cfg(test)]
pub(crate) mod test_support {
    pub(crate) use super::Db;
    pub(crate) use crate::infra::Id;
    pub(crate) use crate::pipelines::{
        Action, ActionKind, EnvVar, PipelineInput, StepGroup, TriggerMode,
    };
    pub(crate) use crate::projects::ProjectInput;
    pub(crate) use crate::runs::{LogLine, Status};
    pub(crate) use crate::users::{Role, UserInput};
    pub(crate) use std::path::Path;

    pub(crate) fn test_db() -> Db {
        Db::open(Path::new(":memory:")).unwrap()
    }

    pub(crate) fn action(name: &str) -> Action {
        Action {
            name: name.into(),
            script: format!("echo {name}"),
            workdir: None,
            shell: None,
            continue_on_error: false,
            timeout_secs: None,
            ..Default::default()
        }
    }

    pub(crate) fn pipeline_input(name: &str) -> PipelineInput {
        PipelineInput {
            project_id: 1,
            name: name.into(),
            branch: "main".into(),
            trigger: TriggerMode::Manual,
            workdir: "/tmp/app".into(),
            env: vec![EnvVar {
                key: "PLAIN".into(),
                value: "1".into(),
                secret: false,
                ..Default::default()
            }],
            actions: vec![action("build"), action("deploy")],
            on_failure: vec![],
            on_success: vec![],
            on_recovery: vec![],
            on_cancel: vec![],
            ..Default::default()
        }
    }

    pub(crate) fn teams_action(name: &str, url: &str) -> Action {
        Action {
            name: name.into(),
            kind: ActionKind::Teams,
            script: "deu ruim".into(),
            url: Some(url.into()),
            ..Default::default()
        }
    }

    pub(crate) fn telegram_action(name: &str, token: &str, chat_id: &str) -> Action {
        Action {
            name: name.into(),
            kind: ActionKind::Telegram,
            script: "deu bom".into(),
            token: Some(token.into()),
            chat_id: Some(chat_id.into()),
            ..Default::default()
        }
    }

    pub(crate) fn user_input(username: &str, name: &str) -> UserInput {
        UserInput {
            username: username.into(),
            name: name.into(),
            role: Role::Member,
            active: true,
            password: None,
        }
    }

    pub(crate) fn project_input(name: &str, members: Vec<Id>) -> ProjectInput {
        ProjectInput {
            name: name.into(),
            description: format!("descricao de {name}"),
            repo: None,
            members,
            webhook_secret: None,
        }
    }

    /// Data RFC3339 no mesmo formato de `infra::now()`, deslocada em dias (negativo = passado).
    pub(crate) fn in_days(days: i64) -> String {
        (chrono::Local::now() + chrono::Duration::days(days))
            .to_rfc3339_opts(chrono::SecondsFormat::Secs, false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::infra::db::test_support::*;
    use rusqlite::params;

    #[test]
    fn migra_banco_antigo_de_forma_idempotente() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("antigo.sqlite");
        let old_actions = r#"[{"name":"build","script":"echo build"}]"#;
        {
            // Schema antigo: sem pipelines.on_failure/on_success e sem run_steps.grp.
            let conn = rusqlite::Connection::open(&path).unwrap();
            conn.execute_batch(
                "CREATE TABLE pipelines (
                    id INTEGER PRIMARY KEY AUTOINCREMENT,
                    name TEXT NOT NULL,
                    branch TEXT NOT NULL,
                    trigger TEXT NOT NULL,
                    workdir TEXT NOT NULL,
                    env TEXT NOT NULL,
                    actions TEXT NOT NULL,
                    created_at TEXT,
                    updated_at TEXT
                 );
                 CREATE TABLE runs (
                    id INTEGER PRIMARY KEY AUTOINCREMENT,
                    pipeline_id INTEGER NOT NULL REFERENCES pipelines(id) ON DELETE CASCADE,
                    number INTEGER NOT NULL,
                    status TEXT NOT NULL,
                    trigger TEXT NOT NULL,
                    triggered_by TEXT,
                    commit_sha TEXT,
                    commit_message TEXT,
                    started_at TEXT,
                    finished_at TEXT,
                    created_at TEXT NOT NULL
                 );
                 CREATE TABLE run_steps (
                    run_id INTEGER NOT NULL REFERENCES runs(id) ON DELETE CASCADE,
                    idx INTEGER NOT NULL,
                    name TEXT NOT NULL,
                    status TEXT NOT NULL,
                    exit_code INTEGER,
                    started_at TEXT,
                    finished_at TEXT,
                    PRIMARY KEY (run_id, idx)
                 );
                 CREATE TABLE logs (
                    run_id INTEGER NOT NULL REFERENCES runs(id) ON DELETE CASCADE,
                    step INTEGER NOT NULL,
                    seq INTEGER NOT NULL,
                    stream TEXT NOT NULL,
                    text TEXT NOT NULL,
                    ts TEXT NOT NULL,
                    PRIMARY KEY (run_id, step, seq)
                 );",
            )
            .unwrap();
            conn.execute(
                "INSERT INTO pipelines
                    (name, branch, trigger, workdir, env, actions, created_at, updated_at)
                 VALUES ('Antigo', 'main', 'manual', '/tmp', '[]', ?1, '2024-01-01', '2024-01-01')",
                [old_actions],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO runs (pipeline_id, number, status, trigger, created_at)
                 VALUES (1, 1, 'success', 'manual', '2024-01-01')",
                [],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO run_steps
                    (run_id, idx, name, status, exit_code, started_at, finished_at)
                 VALUES (1, 0, 'build', 'success', 0, '2024-01-01', '2024-01-01')",
                [],
            )
            .unwrap();
        }

        let db = Db::open(&path).unwrap();
        let badge = db.badge_key(1).unwrap().unwrap();
        assert!(crate::infra::is_random_key(&badge));
        assert_eq!(db.badge_info(&badge).unwrap().unwrap().pipeline_id, 1);
        let p = db.get_pipeline(1, false).unwrap().unwrap();
        assert!(p.badge_key.is_none());
        assert_eq!(p.pause_after_failures, 0);
        assert_eq!(p.paused_at, None);
        assert_eq!(p.member_access, crate::pipelines::MemberAccess::Run);
        assert_eq!(p.timeout_secs, None);
        assert!(p.on_failure.is_empty());
        assert!(p.on_success.is_empty());
        assert!(p.on_waiting.is_empty());
        assert!(p.on_suppressed.is_empty());
        assert_eq!(p.actions.len(), 1);
        assert_eq!(p.actions[0].name, "build");
        assert_eq!(p.actions[0].kind, ActionKind::Shell);
        assert_eq!(
            p.actions[0].condition_mode,
            crate::pipelines::ConditionMode::All
        );

        let run = db.get_run(1).unwrap().unwrap();
        assert_eq!(run.branch, None);
        assert_eq!(run.steps.len(), 1);
        assert_eq!(run.steps[0].group, StepGroup::Main);
        assert!(!run.steps[0].suppressed);
        assert!(!run.timed_out);
        assert!(!run.logs_pruned);
        // WAL com synchronous=NORMAL (1).
        let (journal, synchronous): (String, i64) = {
            let conn = db.lock().unwrap();
            (
                conn.query_row("PRAGMA journal_mode", [], |row| row.get(0))
                    .unwrap(),
                conn.query_row("PRAGMA synchronous", [], |row| row.get(0))
                    .unwrap(),
            )
        };
        assert_eq!((journal.as_str(), synchronous), ("wal", 1));

        // Depois da migracao da para gravar e ler os hooks.
        let mut upd = pipeline_input("Antigo");
        upd.on_failure = vec![teams_action("avisa falha", "https://example.test/hook")];
        upd.on_success = vec![telegram_action("avisa ok", "1:t", "7")];
        upd.on_waiting = vec![teams_action(
            "avisa aprovação",
            "https://example.test/approval",
        )];
        upd.on_suppressed = vec![action("Avisar erro ignorado")];
        let updated = db.update_pipeline(1, &upd).unwrap().unwrap();
        assert_eq!(updated.on_failure, upd.on_failure);
        assert_eq!(updated.on_success, upd.on_success);
        assert_eq!(updated.on_waiting, upd.on_waiting);
        assert_eq!(updated.on_suppressed, upd.on_suppressed);
        drop(db);

        // Segunda abertura: migracao idempotente e dados persistem.
        let db2 = Db::open(&path).unwrap();
        let p2 = db2.get_pipeline(1, false).unwrap().unwrap();
        assert_eq!(p2.on_failure, upd.on_failure);
        assert_eq!(p2.on_success, upd.on_success);
        assert_eq!(p2.on_waiting, upd.on_waiting);
        assert_eq!(p2.on_suppressed, upd.on_suppressed);
        let run2 = db2.get_run(1).unwrap().unwrap();
        assert_eq!(run2.steps[0].group, StepGroup::Main);
        assert!(!run2.steps[0].suppressed);
        assert!(!run2.timed_out);
        assert_eq!(p2.timeout_secs, None);
        drop(db2);

        // Terceira abertura para garantir que nao ha ALTER duplicado.
        let db3 = Db::open(&path).unwrap();
        assert!(db3.get_pipeline(1, false).unwrap().is_some());
        assert_eq!(db3.badge_key(1).unwrap().unwrap(), badge);
    }

    #[test]
    fn migra_projetos_sem_env() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("old.sqlite");
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.execute_batch(
            "CREATE TABLE projects (
                id INTEGER PRIMARY KEY, name TEXT NOT NULL, description TEXT NOT NULL,
                repo TEXT, created_at TEXT NOT NULL, updated_at TEXT NOT NULL
             );
             INSERT INTO projects VALUES (1, 'Antigo', '', NULL, 'antes', 'antes');
             INSERT INTO projects VALUES (2, 'Outro', '', NULL, 'antes', 'antes');",
        )
        .unwrap();
        drop(conn);

        // Projetos antigos ganham chave de webhook aleatoria, distinta e estavel entre aberturas.
        let mut keys = None;
        for _ in 0..2 {
            let db = Db::open(&path).unwrap();
            let project = db.get_project(1).unwrap().unwrap();
            assert_eq!(project.name, "Antigo");
            assert!(project.env.is_empty());
            assert!(project.webhook_secret.is_none());
            assert!(db.global_env().unwrap().is_empty());
            let opened: Vec<String> = db
                .list_projects()
                .unwrap()
                .into_iter()
                .map(|project| project.webhook_key.unwrap())
                .collect();
            assert!(
                opened
                    .iter()
                    .all(|key| key.len() == 32 && key.bytes().all(|byte| byte.is_ascii_hexdigit()))
            );
            assert_ne!(opened[0], opened[1]);
            assert_eq!(
                db.get_project_by_webhook_key(&opened[0])
                    .unwrap()
                    .unwrap()
                    .name,
                "Antigo"
            );
            assert_eq!(*keys.get_or_insert_with(|| opened.clone()), opened);
        }
    }

    #[test]
    fn migracao_project_id_cria_geral_uma_vez() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sem-project-id.sqlite");
        let actions = serde_json::to_string(&vec![action("build")]).unwrap();
        {
            // Formato antigo: pipelines sem project_id.
            let conn = rusqlite::Connection::open(&path).unwrap();
            conn.execute_batch(
                "CREATE TABLE pipelines (
                    id INTEGER PRIMARY KEY AUTOINCREMENT,
                    name TEXT NOT NULL,
                    branch TEXT NOT NULL,
                    trigger TEXT NOT NULL,
                    workdir TEXT NOT NULL,
                    env TEXT NOT NULL,
                    actions TEXT NOT NULL,
                    on_failure TEXT NOT NULL DEFAULT '[]',
                    on_success TEXT NOT NULL DEFAULT '[]',
                    created_at TEXT,
                    updated_at TEXT
                 );",
            )
            .unwrap();
            for (id, name) in [(1i64, "Antigo"), (2i64, "Outro")] {
                conn.execute(
                    "INSERT INTO pipelines
                        (id, name, branch, trigger, workdir, env, actions, created_at, updated_at)
                     VALUES (?1, ?2, 'main', 'manual', '/tmp', '[]', ?3, '2024-01-01', '2024-01-01')",
                    params![id, name, &actions],
                )
                .unwrap();
            }
        }

        let db = Db::open(&path).unwrap();
        let projetos = db.list_projects().unwrap();
        assert_eq!(projetos.len(), 1, "so um projeto Geral: {projetos:?}");
        let geral = &projetos[0];
        assert_eq!(geral.name, "Geral");
        assert_eq!(geral.description, "Criado na migracao");
        assert!(geral.repo.is_none());
        let pipelines = db.list_pipelines(false).unwrap();
        assert_eq!(pipelines.len(), 2);
        assert!(pipelines.iter().all(|p| p.project_id == geral.id));
        drop(db);

        // Abrir de novo nao duplica o "Geral" nem mexe nos pipelines.
        let db2 = Db::open(&path).unwrap();
        let projetos2 = db2.list_projects().unwrap();
        assert_eq!(projetos2.len(), 1);
        assert_eq!(projetos2[0].id, geral.id);
        let again = db2.get_pipeline(1, false).unwrap().unwrap();
        assert_eq!(again.project_id, geral.id);
        drop(db2);

        // Banco novo (sem pipelines) nao ganha "Geral".
        let novo_path = dir.path().join("novo.sqlite");
        let novo = Db::open(&novo_path).unwrap();
        assert!(novo.list_projects().unwrap().is_empty());
        drop(novo);
    }
}
