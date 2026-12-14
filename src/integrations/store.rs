//! Integracoes no banco (tabela `integrations`; settings e secrets como JSON em TEXT).
//! As funcoes devolvem os segredos reais: quem responde pela API usa `Integration::masked()`.

use crate::infra::db::Db;
use crate::infra::{Id, now};
use crate::integrations::{Integration, IntegrationInput, IntegrationKind, SECRET_MASK};
use anyhow::{Context, Result, anyhow};
use rusqlite::{OptionalExtension, params};
use std::collections::BTreeMap;

const COLS: &str = "id, project_id, kind, name, settings, secrets, created_at, updated_at";

impl Db {
    /// Todas as integracoes (globais primeiro, depois por projeto e nome).
    pub fn list_integrations(&self) -> Result<Vec<Integration>> {
        let conn = self.lock()?;
        let sql = format!(
            "SELECT {COLS} FROM integrations ORDER BY project_id IS NOT NULL, project_id, name"
        );
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map([], read_row)?;
        rows.map(|row| row?.into_integration()).collect()
    }

    pub fn get_integration(&self, id: Id) -> Result<Option<Integration>> {
        let conn = self.lock()?;
        let sql = format!("SELECT {COLS} FROM integrations WHERE id = ?1");
        conn.query_row(&sql, [id], read_row)
            .optional()?
            .map(IntegrationRow::into_integration)
            .transpose()
    }

    pub fn create_integration(&self, input: &IntegrationInput) -> Result<Integration> {
        let secrets = clean_secrets(&input.secrets, &BTreeMap::new());
        let ts = now();
        let conn = self.lock()?;
        conn.execute(
            "INSERT INTO integrations (project_id, kind, name, settings, secrets, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?6)",
            params![
                input.project_id,
                input.kind.as_str(),
                input.name,
                serde_json::to_string(&input.settings)?,
                serde_json::to_string(&secrets)?,
                ts
            ],
        )?;
        let id = conn.last_insert_rowid();
        drop(conn);
        self.get_integration(id)?
            .ok_or_else(|| anyhow!("integracao {id} nao encontrada apos o INSERT"))
    }

    /// Atualiza. Segredo com `SECRET_MASK` (ou ausente) mantem o valor guardado; "" apaga.
    pub fn update_integration(
        &self,
        id: Id,
        input: &IntegrationInput,
    ) -> Result<Option<Integration>> {
        let Some(existing) = self.get_integration(id)? else {
            return Ok(None);
        };
        let secrets = clean_secrets(&input.secrets, &existing.secrets);
        let conn = self.lock()?;
        conn.execute(
            "UPDATE integrations SET project_id = ?1, kind = ?2, name = ?3, settings = ?4,
                    secrets = ?5, updated_at = ?6
              WHERE id = ?7",
            params![
                input.project_id,
                input.kind.as_str(),
                input.name,
                serde_json::to_string(&input.settings)?,
                serde_json::to_string(&secrets)?,
                now(),
                id
            ],
        )?;
        drop(conn);
        self.get_integration(id)
    }

    /// Fixa a primeira chave do servidor e devolve o valor efetivo.
    pub(crate) fn pin_integration_host_key(&self, id: Id, fingerprint: &str) -> Result<String> {
        let mut conn = self.lock()?;
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let json: String = tx.query_row(
            "SELECT settings FROM integrations WHERE id = ?1",
            [id],
            |row| row.get(0),
        )?;
        let mut settings: BTreeMap<String, String> = serde_json::from_str(&json)?;
        if let Some(key) = settings
            .get("host_key")
            .filter(|key| !key.trim().is_empty())
        {
            return Ok(key.clone());
        }
        settings.insert("host_key".to_owned(), fingerprint.to_owned());
        tx.execute(
            "UPDATE integrations SET settings = ?1, updated_at = ?2 WHERE id = ?3",
            params![serde_json::to_string(&settings)?, now(), id],
        )?;
        tx.commit()?;
        Ok(fingerprint.to_owned())
    }

    pub fn delete_integration(&self, id: Id) -> Result<bool> {
        let conn = self.lock()?;
        Ok(conn.execute("DELETE FROM integrations WHERE id = ?1", [id])? > 0)
    }
}

/// Junta os segredos enviados com os guardados: mascara/ausente mantem, "" apaga.
fn clean_secrets(
    sent: &BTreeMap<String, String>,
    stored: &BTreeMap<String, String>,
) -> BTreeMap<String, String> {
    let mut out = stored.clone();
    for (key, value) in sent {
        if value == SECRET_MASK {
            continue;
        }
        if value.is_empty() {
            out.remove(key);
        } else {
            out.insert(key.clone(), value.clone());
        }
    }
    out
}

struct IntegrationRow {
    id: Id,
    project_id: Option<Id>,
    kind: String,
    name: String,
    settings: String,
    secrets: String,
    created_at: String,
    updated_at: String,
}

fn read_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<IntegrationRow> {
    Ok(IntegrationRow {
        id: row.get(0)?,
        project_id: row.get(1)?,
        kind: row.get(2)?,
        name: row.get(3)?,
        settings: row.get(4)?,
        secrets: row.get(5)?,
        created_at: row.get(6)?,
        updated_at: row.get(7)?,
    })
}

impl IntegrationRow {
    fn into_integration(self) -> Result<Integration> {
        Ok(Integration {
            id: self.id,
            project_id: self.project_id,
            kind: IntegrationKind::parse(&self.kind)
                .ok_or_else(|| anyhow!("integrations.kind invalido: {}", self.kind))?,
            name: self.name,
            settings: serde_json::from_str(&self.settings)
                .context("integrations.settings JSON invalido")?,
            secrets: serde_json::from_str(&self.secrets)
                .context("integrations.secrets JSON invalido")?,
            created_at: self.created_at,
            updated_at: self.updated_at,
        })
    }
}
