//! Destinos de envio (SFTP, FTP e Copiar arquivos): o que ja foi enviado para cada destino.
//!
//! Como o Buddy: cada destino guarda a lista dos arquivos enviados (tamanho, data de modificacao
//! e hash do conteudo). No envio seguinte so sobem os arquivos novos ou alterados, e somem do
//! destino os que sairam da origem. O destino nao precisa de git, e a comparacao vale tambem para
//! arquivos gerados no build (vendor/, dist/) que nao estao no repositorio.
//!
//! Contrato:
//! - Chave do destino (`key`): tipo + integracao + origem resolvida + destino, ja expandidos.
//!   Trocar qualquer um deles = destino novo = envio completo. A chave e unica por pipeline.
//! - O registro so e gravado quando a acao termina com sucesso (`save_target`). Se falhar no meio,
//!   o proximo envio repete o que faltou: reenviar e apagar o que ja nao existe sao seguros.
//! - `compare`: arquivo com o mesmo tamanho e data do registro conta como igual sem ler o conteudo;
//!   se a data mudou, o hash decide (build que regrava o mesmo conteudo nao reenvia).
//!   Arquivo do registro que sumiu da origem so e apagado se `removable` deixar (os ignorados
//!   saem do registro sem apagar nada no destino).
//! - `forget_target` ("Enviar tudo na proxima") apaga o registro: o proximo envio e completo.
//! - O commit guardado e so informativo (mostrado na interface).

use crate::infra::db::Db;
use crate::infra::{Id, now};
use anyhow::Result;
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::io::Read;
use std::path::PathBuf;
use std::time::UNIX_EPOCH;

/// Assinatura de um arquivo enviado.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileSig {
    #[serde(rename = "s")]
    pub size: u64,
    /// Data de modificacao em nanossegundos desde 1970 (0 = desconhecida: sempre le o conteudo).
    #[serde(rename = "m")]
    pub mtime: i64,
    /// sha256 do conteudo (16 primeiros bytes, em hexa).
    #[serde(rename = "h")]
    pub hash: String,
}

/// Caminho relativo (com "/") -> assinatura.
pub type Manifest = BTreeMap<String, FileSig>;

/// Destino registrado (sem a lista de arquivos), como aparece na interface.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct DeployTarget {
    pub id: Id,
    pub pipeline_id: Id,
    /// "sftp", "ftp" ou "copy".
    pub kind: String,
    /// Nome da acao no ultimo envio.
    pub action_name: String,
    /// Destino legivel, ex.: "Servidor:/var/www/site" ou "D:\\sites\\app".
    pub target: String,
    /// HEAD da pasta do pipeline no ultimo envio (None se nao for repositorio git).
    pub commit_sha: Option<String>,
    /// Arquivos no destino depois do ultimo envio.
    pub files: i64,
    pub run_id: Option<Id>,
    pub run_number: Option<i64>,
    pub updated_at: String,
}

/// O que gravar depois de um envio com sucesso.
pub struct TargetRecord<'a> {
    pub pipeline_id: Id,
    pub key: &'a str,
    pub kind: &'a str,
    pub action_name: &'a str,
    pub target: &'a str,
    pub commit_sha: Option<&'a str>,
    pub run_id: Id,
    pub manifest: &'a Manifest,
}

const TARGET_COLS: &str = "t.id, t.pipeline_id, t.kind, t.action_name, t.target, t.commit_sha, \
                           t.files, t.run_id, r.number, t.updated_at";

fn target_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<DeployTarget> {
    Ok(DeployTarget {
        id: row.get(0)?,
        pipeline_id: row.get(1)?,
        kind: row.get(2)?,
        action_name: row.get(3)?,
        target: row.get(4)?,
        commit_sha: row.get(5)?,
        files: row.get(6)?,
        run_id: row.get(7)?,
        run_number: row.get(8)?,
        updated_at: row.get(9)?,
    })
}

impl Db {
    /// Registro do destino e a lista do que foi enviado; None = nunca enviado (ou esquecido).
    pub fn get_target(
        &self,
        pipeline_id: Id,
        key: &str,
    ) -> Result<Option<(DeployTarget, Manifest)>> {
        let conn = self.lock()?;
        let found = conn
            .query_row(
                &format!(
                    "SELECT {TARGET_COLS}, t.manifest FROM deploy_targets t
                       LEFT JOIN runs r ON r.id = t.run_id
                      WHERE t.pipeline_id = ?1 AND t.key = ?2"
                ),
                params![pipeline_id, key],
                |row| Ok((target_row(row)?, row.get::<_, String>(10)?)),
            )
            .optional()?;
        let Some((target, manifest)) = found else {
            return Ok(None);
        };
        // Registro ilegivel (ex.: formato antigo): trata como nunca enviado.
        Ok(serde_json::from_str(&manifest)
            .ok()
            .map(|manifest| (target, manifest)))
    }

    /// Grava (ou atualiza) o registro do destino depois de um envio com sucesso.
    pub fn save_target(&self, record: &TargetRecord<'_>) -> Result<()> {
        let manifest = serde_json::to_string(record.manifest)?;
        let conn = self.lock()?;
        conn.execute(
            "INSERT INTO deploy_targets
                (pipeline_id, key, kind, action_name, target, commit_sha, files, manifest, run_id, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
             ON CONFLICT (pipeline_id, key) DO UPDATE SET
                kind = excluded.kind, action_name = excluded.action_name, target = excluded.target,
                commit_sha = excluded.commit_sha, files = excluded.files,
                manifest = excluded.manifest, run_id = excluded.run_id,
                updated_at = excluded.updated_at",
            params![
                record.pipeline_id,
                record.key,
                record.kind,
                record.action_name,
                record.target,
                record.commit_sha,
                record.manifest.len() as i64,
                manifest,
                record.run_id,
                now(),
            ],
        )?;
        Ok(())
    }

    /// Destinos do pipeline, o envio mais recente primeiro.
    pub fn list_targets(&self, pipeline_id: Id) -> Result<Vec<DeployTarget>> {
        let conn = self.lock()?;
        let mut stmt = conn.prepare(&format!(
            "SELECT {TARGET_COLS} FROM deploy_targets t
               LEFT JOIN runs r ON r.id = t.run_id
              WHERE t.pipeline_id = ?1
              ORDER BY t.updated_at DESC, t.id DESC"
        ))?;
        let rows = stmt.query_map([pipeline_id], target_row)?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    /// "Enviar tudo na proxima": apaga o registro. false se nao existia.
    pub fn forget_target(&self, pipeline_id: Id, id: Id) -> Result<bool> {
        let conn = self.lock()?;
        Ok(conn.execute(
            "DELETE FROM deploy_targets WHERE pipeline_id = ?1 AND id = ?2",
            params![pipeline_id, id],
        )? > 0)
    }
}

/// Resultado da comparacao da origem com o ultimo envio.
#[derive(Debug, Default)]
pub struct Comparison {
    /// Novos ou alterados (ordem da lista recebida).
    pub changed: Vec<String>,
    /// Estavam no registro e sairam da origem (em ordem).
    pub removed: Vec<String>,
    /// Iguais ao ultimo envio.
    pub unchanged: usize,
    /// Registro depois do envio (vale so se o envio terminar com sucesso).
    pub next: Manifest,
}

/// Compara os arquivos da origem (`(relativo, caminho)`) com o ultimo envio. `previous` None =
/// primeiro envio: tudo entra em `changed`. Le o disco (hash): rode fora do executor async.
pub fn compare(
    files: &[(String, PathBuf)],
    previous: Option<&Manifest>,
    removable: impl Fn(&str) -> bool,
) -> std::io::Result<Comparison> {
    let mut result = Comparison::default();
    for (rel, path) in files {
        let meta = std::fs::metadata(path)?;
        let size = meta.len();
        let mtime = meta
            .modified()
            .ok()
            .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
            .and_then(|elapsed| i64::try_from(elapsed.as_nanos()).ok())
            .unwrap_or(0);
        let old = previous.and_then(|manifest| manifest.get(rel));
        let sig = match old {
            Some(old) if mtime != 0 && old.mtime == mtime && old.size == size => old.clone(),
            _ => FileSig {
                size,
                mtime,
                hash: hash_file(path)?,
            },
        };
        if old.is_some_and(|old| old.size == sig.size && old.hash == sig.hash) {
            result.unchanged += 1;
        } else {
            result.changed.push(rel.clone());
        }
        result.next.insert(rel.clone(), sig);
    }
    if let Some(previous) = previous {
        let current: HashSet<&str> = files.iter().map(|(rel, _)| rel.as_str()).collect();
        result.removed = previous
            .keys()
            .filter(|rel| !current.contains(rel.as_str()) && removable(rel))
            .cloned()
            .collect();
    }
    Ok(result)
}

/// Ancestrais dos removidos ausentes na origem, da pasta mais funda para cima.
pub fn emptied_dirs<'a>(removed: &'a [String], local_dirs: &HashSet<String>) -> Vec<&'a str> {
    let mut dirs: Vec<_> = removed
        .iter()
        .flat_map(|rel| rel.match_indices('/').map(|(index, _)| &rel[..index]))
        .filter(|dir| !local_dirs.contains(*dir))
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    dirs.sort_by_key(|rel| std::cmp::Reverse(rel.matches('/').count()));
    dirs
}

fn hash_file(path: &std::path::Path) -> std::io::Result<String> {
    let mut file = std::fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0; 64 * 1024];
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok(hasher.finalize()[..16]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect())
}

/// "ha 2 h, execucao #4, commit abc1234": de quando e de onde veio o ultimo envio (para o log).
pub fn describe(target: &DeployTarget) -> String {
    let mut parts = vec![ago(&target.updated_at)];
    if let Some(number) = target.run_number {
        parts.push(format!("execução #{number}"));
    }
    if let Some(sha) = &target.commit_sha {
        parts.push(format!(
            "commit {}",
            sha.chars().take(7).collect::<String>()
        ));
    }
    parts.join(", ")
}

/// "ha 2 h" para o log ("agora ha pouco" para menos de um minuto).
pub fn ago(rfc3339: &str) -> String {
    let Ok(when) = chrono::DateTime::parse_from_rfc3339(rfc3339) else {
        return rfc3339.to_owned();
    };
    let secs = (chrono::Utc::now() - when.with_timezone(&chrono::Utc)).num_seconds();
    match secs {
        ..60 => "há pouco".into(),
        60..3600 => format!("há {} min", secs / 60),
        3600..86400 => format!("há {} h", secs / 3600),
        _ => format!("há {} dias", secs / 86400),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn files(dir: &std::path::Path, names: &[&str]) -> Vec<(String, PathBuf)> {
        names
            .iter()
            .map(|name| ((*name).to_owned(), dir.join(name)))
            .collect()
    }

    #[test]
    fn pastas_dos_removidos_sem_duplicatas_e_das_mais_fundas_para_cima() {
        let removed = ["a/b/x", "a/b/y", "a/z", "c/d/x", "raiz"].map(String::from);
        let local_dirs = HashSet::from(["c".into()]);
        assert_eq!(emptied_dirs(&removed, &local_dirs), ["a/b", "c/d", "a"]);
    }

    #[test]
    fn primeiro_envio_manda_tudo_e_o_seguinte_so_o_que_mudou() {
        let dir = tempfile::tempdir().unwrap();
        for (name, content) in [("a.txt", "a"), ("b.txt", "b"), ("c.txt", "c")] {
            std::fs::write(dir.path().join(name), content).unwrap();
        }
        let list = files(dir.path(), &["a.txt", "b.txt", "c.txt"]);
        let first = compare(&list, None, |_| true).unwrap();
        assert_eq!(first.changed, ["a.txt", "b.txt", "c.txt"]);
        assert!(first.removed.is_empty());
        assert_eq!(first.next.len(), 3);

        // b muda de conteudo, c some, d entra; a so ganha data nova com o mesmo conteudo.
        std::fs::write(dir.path().join("b.txt"), "bb").unwrap();
        std::fs::remove_file(dir.path().join("c.txt")).unwrap();
        std::fs::write(dir.path().join("d.txt"), "d").unwrap();
        let mut previous = first.next.clone();
        previous.get_mut("a.txt").unwrap().mtime -= 1;
        let list = files(dir.path(), &["a.txt", "b.txt", "d.txt"]);
        let second = compare(&list, Some(&previous), |_| true).unwrap();
        assert_eq!(second.changed, ["b.txt", "d.txt"]);
        assert_eq!(second.removed, ["c.txt"]);
        assert_eq!(second.unchanged, 1);
        assert!(!second.next.contains_key("c.txt"));
        assert_ne!(second.next["a.txt"].mtime, previous["a.txt"].mtime);
    }

    #[test]
    fn removidos_que_nao_podem_ser_apagados_so_saem_do_registro() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.txt"), "a").unwrap();
        let mut previous = compare(&files(dir.path(), &["a.txt"]), None, |_| true)
            .unwrap()
            .next;
        previous.insert(
            "config.php".into(),
            FileSig {
                size: 1,
                mtime: 1,
                hash: "x".into(),
            },
        );
        let result = compare(&files(dir.path(), &["a.txt"]), Some(&previous), |rel| {
            rel != "config.php"
        })
        .unwrap();
        assert!(result.removed.is_empty());
        assert!(!result.next.contains_key("config.php"));
        assert_eq!(result.unchanged, 1);
    }

    #[test]
    fn registro_grava_lista_e_esquece() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open(&dir.path().join("t.sqlite")).unwrap();
        let pipeline = db
            .create_pipeline(&crate::pipelines::PipelineInput {
                project_id: 1,
                name: "P".into(),
                branch: "main".into(),
                workdir: dir.path().to_str().unwrap().into(),
                ..Default::default()
            })
            .unwrap();
        let run = db
            .create_run(&pipeline, "manual", None, None, None)
            .unwrap();
        assert!(db.get_target(pipeline.id, "k").unwrap().is_none());
        let manifest = Manifest::from([(
            "a.txt".to_owned(),
            FileSig {
                size: 1,
                mtime: 2,
                hash: "ab".into(),
            },
        )]);
        for name in ["Envio", "Envio renomeado"] {
            db.save_target(&TargetRecord {
                pipeline_id: pipeline.id,
                key: "k",
                kind: "sftp",
                action_name: name,
                target: "Servidor:/site",
                commit_sha: Some("abc"),
                run_id: run.id,
                manifest: &manifest,
            })
            .unwrap();
        }
        let (target, saved) = db.get_target(pipeline.id, "k").unwrap().unwrap();
        assert_eq!(saved, manifest);
        assert_eq!(target.action_name, "Envio renomeado");
        assert_eq!(target.files, 1);
        assert_eq!(target.run_number, Some(run.number));
        let listed = db.list_targets(pipeline.id).unwrap();
        assert_eq!(listed, std::slice::from_ref(&target));
        assert!(db.forget_target(pipeline.id, target.id).unwrap());
        assert!(!db.forget_target(pipeline.id, target.id).unwrap());
        assert!(db.get_target(pipeline.id, "k").unwrap().is_none());
    }
}
