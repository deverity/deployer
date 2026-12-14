//! Projetos e membros no banco.

use crate::infra::db::Db;
use crate::infra::{Id, now};
use crate::pipelines::EnvVar;
use crate::pipelines::env::{PersistOutcome, persist_in};
use crate::projects::{Project, ProjectInput};
use anyhow::{Result, anyhow};
use rusqlite::{OptionalExtension, params};

use std::collections::HashMap;

pub(crate) enum DeleteProject {
    Deleted,
    Missing,
    HasPipelines,
    HasIntegrations,
}

const PROJECT_COLS: &str =
    "id, name, description, repo, created_at, updated_at, env, webhook_secret, webhook_key";

/// Chave aleatoria (128 bits em hex) que identifica o projeto na URL do webhook: com id sequencial
/// qualquer um varreria `/hooks/1, 2, 3...` e faria o servidor ler e assinar cada corpo.
pub(crate) fn new_webhook_key() -> Result<String> {
    crate::infra::random_key()
}

/// Projetos sem chave (bancos de antes da coluna) ganham uma; roda na abertura do banco.
pub(crate) fn fill_webhook_keys(conn: &rusqlite::Connection) -> Result<()> {
    let mut stmt = conn.prepare("SELECT id FROM projects WHERE webhook_key IS NULL")?;
    let ids = stmt
        .query_map([], |row| row.get::<_, Id>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    drop(stmt);
    for id in ids {
        conn.execute(
            "UPDATE projects SET webhook_key = ?1 WHERE id = ?2",
            params![new_webhook_key()?, id],
        )?;
    }
    conn.execute_batch(
        "CREATE UNIQUE INDEX IF NOT EXISTS idx_projects_webhook_key ON projects(webhook_key);",
    )?;
    Ok(())
}

impl Db {
    /// Grava uma variavel persistente sem mudar `updated_at`.
    pub(crate) fn persist_project_var(
        &self,
        project_id: Id,
        key: &str,
        value: &str,
        at: &str,
    ) -> Result<PersistOutcome> {
        let conn = self.lock()?;
        let stored: Option<String> = conn
            .query_row(
                "SELECT env FROM projects WHERE id = ?1",
                [project_id],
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
                "UPDATE projects SET env = ?1 WHERE id = ?2",
                params![serde_json::to_string(&env)?, project_id],
            )?;
        }
        Ok(outcome)
    }

    // ---------- projetos ----------
    pub fn list_projects(&self) -> Result<Vec<Project>> {
        self.query_projects("", [])
    }

    pub fn list_projects_for_member(&self, user_id: Id) -> Result<Vec<Project>> {
        self.query_projects(
            "WHERE EXISTS (SELECT 1 FROM project_members visible
                           WHERE visible.project_id = projects.id AND visible.user_id = ?1)",
            [user_id],
        )
    }

    fn query_projects(
        &self,
        filter: &str,
        params: impl rusqlite::Params + Copy,
    ) -> Result<Vec<Project>> {
        let conn = self.lock()?;
        let sql = format!("SELECT {PROJECT_COLS} FROM projects {filter} ORDER BY name, id");
        let mut stmt = conn.prepare(&sql)?;
        let raw = stmt
            .query_map(params, ProjectColumns::read)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let sql = format!(
            "SELECT pm.project_id, pm.user_id FROM projects
             JOIN project_members pm ON pm.project_id = projects.id
             {filter} ORDER BY pm.project_id, pm.user_id"
        );
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map(params, |row| {
            Ok((row.get::<_, Id>(0)?, row.get::<_, Id>(1)?))
        })?;
        let mut members: HashMap<Id, Vec<Id>> = HashMap::new();
        for row in rows {
            let (project_id, user_id) = row?;
            members.entry(project_id).or_default().push(user_id);
        }
        raw.into_iter()
            .map(|project| {
                let members = members.remove(&project.id).unwrap_or_default();
                project.into_project(members)
            })
            .collect()
    }

    pub fn get_project(&self, id: Id) -> Result<Option<Project>> {
        let conn = self.lock()?;
        let sql = format!("SELECT {PROJECT_COLS} FROM projects WHERE id = ?1");
        project_by_id(&conn, id, &sql)
    }

    pub fn get_project_by_webhook_key(&self, key: &str) -> Result<Option<Project>> {
        let conn = self.lock()?;
        let id: Option<Id> = conn
            .query_row(
                "SELECT id FROM projects WHERE webhook_key = ?1",
                [key],
                |row| row.get(0),
            )
            .optional()?;
        let Some(id) = id else {
            return Ok(None);
        };
        let sql = format!("SELECT {PROJECT_COLS} FROM projects WHERE id = ?1");
        project_by_id(&conn, id, &sql)
    }

    #[cfg(test)]
    pub fn create_project(&self, input: &ProjectInput) -> Result<Project> {
        self.create_project_with_env(input, &[])
    }

    pub fn create_project_with_env(&self, input: &ProjectInput, env: &[EnvVar]) -> Result<Project> {
        let mut conn = self.lock()?;
        let tx = conn.transaction()?;
        let ts = now();
        let repo = normalize_repo(&input.repo);
        tx.execute(
            "INSERT INTO projects
                (name, description, repo, created_at, updated_at, env, webhook_secret, webhook_key)
             VALUES (?1, ?2, ?3, ?4, ?4, ?5, NULLIF(?6, ''), ?7)",
            params![
                input.name,
                input.description,
                repo,
                ts,
                serde_json::to_string(env)?,
                input.webhook_secret,
                new_webhook_key()?
            ],
        )?;
        let id = tx.last_insert_rowid();
        replace_project_members(&tx, id, &input.members)?;
        let sql = format!("SELECT {PROJECT_COLS} FROM projects WHERE id = ?1");
        let project = project_by_id(&tx, id, &sql)?
            .ok_or_else(|| anyhow!("projeto {id} nao encontrado apos o INSERT"))?;
        tx.commit()?;
        Ok(project)
    }

    #[cfg(test)]
    pub fn update_project(&self, id: Id, input: &ProjectInput) -> Result<Option<Project>> {
        self.update_project_with_env(id, input, None)
    }

    pub fn update_project_with_env(
        &self,
        id: Id,
        input: &ProjectInput,
        env: Option<&[EnvVar]>,
    ) -> Result<Option<Project>> {
        let mut conn = self.lock()?;
        let tx = conn.transaction()?;
        let exists: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM projects WHERE id = ?1)",
            [id],
            |row| row.get(0),
        )?;
        if !exists {
            return Ok(None);
        }
        let repo = normalize_repo(&input.repo);
        tx.execute(
            "UPDATE projects SET name = ?1, description = ?2, repo = ?3, updated_at = ?4,
                env = COALESCE(?6, env),
                webhook_secret = CASE WHEN ?7 IS NULL THEN webhook_secret ELSE NULLIF(?7, '') END
             WHERE id = ?5",
            params![
                input.name,
                input.description,
                repo,
                now(),
                id,
                env.map(serde_json::to_string).transpose()?,
                input.webhook_secret
            ],
        )?;
        // Antes: limpa orfas de antes desta correcao (quem entra agora nao herda excecao antiga). Depois: quem
        // saiu do projeto perde as excecoes nos pipelines dele.
        drop_orphan_permissions(&tx, id)?;
        replace_project_members(&tx, id, &input.members)?;
        drop_orphan_permissions(&tx, id)?;
        let sql = format!("SELECT {PROJECT_COLS} FROM projects WHERE id = ?1");
        let project = project_by_id(&tx, id, &sql)?;
        tx.commit()?;
        Ok(project)
    }

    pub fn delete_project(&self, id: Id) -> Result<DeleteProject> {
        let mut conn = self.lock()?;
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let (has_pipelines, has_integrations): (bool, bool) = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM pipelines WHERE project_id = ?1),
                    EXISTS(SELECT 1 FROM integrations WHERE project_id = ?1)",
            [id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        if has_integrations {
            return Ok(DeleteProject::HasIntegrations);
        }
        if has_pipelines {
            return Ok(DeleteProject::HasPipelines);
        }
        let deleted = tx.execute("DELETE FROM projects WHERE id = ?1", [id])?;
        if deleted == 0 {
            return Ok(DeleteProject::Missing);
        }
        tx.execute("DELETE FROM project_members WHERE project_id = ?1", [id])?;
        tx.execute("DELETE FROM activity WHERE project_id = ?1", [id])?;
        tx.commit()?;
        Ok(DeleteProject::Deleted)
    }
}

struct ProjectColumns {
    id: Id,
    name: String,
    description: String,
    repo: Option<String>,
    created_at: String,
    updated_at: String,
    env: String,
    webhook_secret: Option<String>,
    webhook_key: Option<String>,
}

impl ProjectColumns {
    fn read(row: &rusqlite::Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            id: row.get(0)?,
            name: row.get(1)?,
            description: row.get(2)?,
            repo: row.get(3)?,
            created_at: row.get(4)?,
            updated_at: row.get(5)?,
            env: row.get(6)?,
            webhook_secret: row.get(7)?,
            webhook_key: row.get(8)?,
        })
    }

    fn into_project(self, members: Vec<Id>) -> Result<Project> {
        Ok(Project {
            id: self.id,
            name: self.name,
            description: self.description,
            repo: self.repo,
            members,
            created_at: self.created_at,
            updated_at: self.updated_at,
            env: serde_json::from_str(&self.env)?,
            webhook_secret: self.webhook_secret,
            webhook_key: self.webhook_key,
        })
    }
}

fn project_by_id(conn: &rusqlite::Connection, id: Id, sql: &str) -> Result<Option<Project>> {
    let mut stmt = conn.prepare(sql)?;
    let Some(cols) = stmt.query_row([id], ProjectColumns::read).optional()? else {
        return Ok(None);
    };
    drop(stmt);
    let members = load_project_members(conn, id)?;
    Ok(Some(cols.into_project(members)?))
}

fn load_project_members(conn: &rusqlite::Connection, project_id: Id) -> Result<Vec<Id>> {
    let mut stmt =
        conn.prepare("SELECT user_id FROM project_members WHERE project_id = ?1 ORDER BY user_id")?;
    let rows = stmt.query_map([project_id], |row| row.get(0))?;
    Ok(rows.collect::<rusqlite::Result<Vec<Id>>>()?)
}

/// Apaga as excecoes de permissao dos pipelines do projeto de quem nao e membro dele: sem isso, quem saiu voltaria
/// com o nivel antigo ao ser incluido de novo.
fn drop_orphan_permissions(conn: &rusqlite::Connection, project_id: Id) -> Result<()> {
    conn.execute(
        "DELETE FROM pipeline_permissions
          WHERE pipeline_id IN (SELECT id FROM pipelines WHERE project_id = ?1)
            AND user_id NOT IN (SELECT user_id FROM project_members WHERE project_id = ?1)",
        [project_id],
    )?;
    Ok(())
}

/// Substitui o conjunto de membros; ids que nao sao usuarios existentes ficam de fora.
fn replace_project_members(
    conn: &rusqlite::Connection,
    project_id: Id,
    members: &[Id],
) -> Result<()> {
    conn.execute(
        "DELETE FROM project_members WHERE project_id = ?1",
        [project_id],
    )?;
    for user_id in members {
        conn.execute(
            "INSERT OR IGNORE INTO project_members (project_id, user_id)
             SELECT ?1, id FROM users WHERE id = ?2",
            params![project_id, user_id],
        )?;
    }
    Ok(())
}

/// Repositorio vazio (ou so espacos) e gravado como NULL.
fn normalize_repo(repo: &Option<String>) -> Option<String> {
    repo.as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

#[cfg(test)]
mod tests {

    use crate::infra::db::test_support::*;
    #[test]
    fn projeto_crud_com_membros() {
        let db = test_db();
        let alice = db
            .create_user(&user_input("alice", "Alice"), "hash-a")
            .unwrap();
        let bob = db.create_user(&user_input("bob", "Bob"), "hash-b").unwrap();

        // Ordem de insercao fora de ordem + id inexistente: members volta por user_id.
        let mut inp = project_input("Loja", vec![bob.id, alice.id, 99_999]);
        inp.repo = Some("minha-org/loja".into());
        let created = db.create_project(&inp).unwrap();
        assert!(created.id > 0);
        assert_eq!(created.name, "Loja");
        assert_eq!(created.description, "descricao de Loja");
        assert_eq!(created.repo.as_deref(), Some("minha-org/loja"));
        assert_eq!(created.members, vec![alice.id, bob.id]);
        assert!(!created.created_at.is_empty());
        assert_eq!(created.created_at, created.updated_at);
        assert_eq!(db.get_project(created.id).unwrap().unwrap(), created);
        assert!(db.get_project(99_999).unwrap().is_none());

        // Ordem de listagem consistente (por nome).
        let outro = db.create_project(&project_input("Alpha", vec![])).unwrap();
        let nomes: Vec<String> = db
            .list_projects()
            .unwrap()
            .into_iter()
            .map(|p| p.name)
            .collect();
        assert_eq!(nomes, vec!["Alpha", "Loja"]);

        // Update substitui o conjunto de membros (e ignora ids invalidos).
        let mut upd = project_input("Loja 2", vec![bob.id, 123_456]);
        upd.repo = Some("   ".into());
        assert!(db.update_project(9999, &upd).unwrap().is_none());
        let updated = db.update_project(created.id, &upd).unwrap().unwrap();
        assert_eq!(updated.id, created.id);
        assert_eq!(updated.name, "Loja 2");
        assert_eq!(updated.members, vec![bob.id]);
        assert!(updated.repo.is_none(), "repo so espacos vira NULL");
        assert_eq!(updated.created_at, created.created_at);

        // Conjunto vazio esvazia os membros.
        let vazio = db
            .update_project(created.id, &project_input("Loja 3", vec![]))
            .unwrap()
            .unwrap();
        assert!(vazio.members.is_empty());
        assert_eq!(db.get_project(created.id).unwrap().unwrap(), vazio);

        let mut pi = pipeline_input("Do projeto");
        pi.project_id = created.id;
        db.create_pipeline(&pi).unwrap();
        assert!(matches!(
            db.delete_project(created.id).unwrap(),
            super::DeleteProject::HasPipelines
        ));
        assert!(db.get_project(created.id).unwrap().is_some());
        assert!(matches!(
            db.delete_project(outro.id).unwrap(),
            super::DeleteProject::Deleted
        ));
        assert!(db.get_project(outro.id).unwrap().is_none());
        assert!(matches!(
            db.delete_project(outro.id).unwrap(),
            super::DeleteProject::Missing
        ));
        assert!(outro.id > 0);
    }

    /// Excecoes (user_id, nivel) de um pipeline.
    fn exceptions(db: &Db, pipeline_id: Id) -> Vec<(Id, String)> {
        let conn = db.lock().unwrap();
        let mut stmt = conn
            .prepare(
                "SELECT user_id, level FROM pipeline_permissions
                  WHERE pipeline_id = ?1 ORDER BY user_id",
            )
            .unwrap();
        stmt.query_map([pipeline_id], |row| Ok((row.get(0)?, row.get(1)?)))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap()
    }

    fn set_exception(db: &Db, pipeline_id: Id, user_id: Id, level: &str) {
        db.lock()
            .unwrap()
            .execute(
                "INSERT OR REPLACE INTO pipeline_permissions (pipeline_id, user_id, level)
                 VALUES (?1, ?2, ?3)",
                rusqlite::params![pipeline_id, user_id, level],
            )
            .unwrap();
    }

    #[test]
    fn tirar_membro_apaga_as_excecoes_dele_nos_pipelines_do_projeto() {
        let db = test_db();
        let alice = db.create_user(&user_input("alice", "Alice"), "h").unwrap();
        let bob = db.create_user(&user_input("bob", "Bob"), "h").unwrap();
        let loja = db
            .create_project(&project_input("Loja", vec![alice.id, bob.id]))
            .unwrap();
        let outro = db
            .create_project(&project_input("Outro", vec![alice.id, bob.id]))
            .unwrap();
        let mut input = pipeline_input("Deploy");
        input.project_id = loja.id;
        let deploy = db.create_pipeline(&input).unwrap();
        input.project_id = outro.id;
        let vizinho = db.create_pipeline(&input).unwrap();
        for pipeline in [deploy.id, vizinho.id] {
            set_exception(&db, pipeline, alice.id, "view");
            set_exception(&db, pipeline, bob.id, "none");
        }

        db.update_project(loja.id, &project_input("Loja", vec![alice.id]))
            .unwrap()
            .unwrap();
        assert_eq!(exceptions(&db, deploy.id), [(alice.id, "view".into())]);
        // Outro projeto nao muda.
        assert_eq!(exceptions(&db, vizinho.id).len(), 2);

        // Incluido de novo, bob volta sem excecao (segue o padrao do pipeline).
        db.update_project(loja.id, &project_input("Loja", vec![alice.id, bob.id]))
            .unwrap()
            .unwrap();
        assert_eq!(exceptions(&db, deploy.id), [(alice.id, "view".into())]);

        // Orfa gravada antes da correcao (bob fora do projeto) nao volta quando ele e incluido.
        db.update_project(loja.id, &project_input("Loja", vec![alice.id]))
            .unwrap()
            .unwrap();
        set_exception(&db, deploy.id, bob.id, "run");
        db.update_project(loja.id, &project_input("Loja", vec![alice.id, bob.id]))
            .unwrap()
            .unwrap();
        assert_eq!(exceptions(&db, deploy.id), [(alice.id, "view".into())]);
    }

    #[test]
    fn persist_project_var_grava_e_devolve_anterior() {
        use crate::pipelines::env::PersistOutcome;

        let db = test_db();
        let env = |key: &str, value: &str, secret, persistent| EnvVar {
            key: key.into(),
            value: value.into(),
            secret,
            persistent,
            ..Default::default()
        };
        let created = db
            .create_project_with_env(
                &project_input("Loja", vec![]),
                &[
                    env("PLAIN", "1", false, false),
                    env("VERSAO", "41", false, true),
                    env("TOKEN", "abc", true, true),
                ],
            )
            .unwrap();
        let old = "2000-01-01T00:00:00+00:00";
        db.lock()
            .unwrap()
            .execute(
                "UPDATE projects SET updated_at = ?1 WHERE id = ?2",
                rusqlite::params![old, created.id],
            )
            .unwrap();
        let at = "2026-01-02T03:04:05-03:00";

        assert_eq!(
            db.persist_project_var(created.id, "versao", "42", at)
                .unwrap(),
            PersistOutcome::Saved {
                previous: "41".into(),
                secret: false
            }
        );
        assert_eq!(
            db.persist_project_var(created.id, "TOKEN", "def", at)
                .unwrap(),
            PersistOutcome::Saved {
                previous: "abc".into(),
                secret: true
            }
        );
        let saved = db.get_project(created.id).unwrap().unwrap();
        let var = &saved.env[1];
        assert_eq!(
            (
                var.key.as_str(),
                var.value.as_str(),
                var.persist_rev,
                var.persisted_at.as_deref()
            ),
            ("VERSAO", "42", 1, Some(at))
        );
        assert_eq!(saved.env[2].value, "def");
        assert_eq!(saved.env[0], created.env[0]);
        assert_eq!(saved.updated_at, old);

        assert_eq!(
            db.persist_project_var(created.id, "PLAIN", "2", at)
                .unwrap(),
            PersistOutcome::Missing
        );
        assert_eq!(
            db.persist_project_var(99_999, "VERSAO", "1", at).unwrap(),
            PersistOutcome::Missing
        );
        assert_eq!(db.get_project(created.id).unwrap().unwrap().env, saved.env);
    }
}
