//! Arquivos da troca de versao: estado em disco, binarios ao lado do executavel e copias do banco.
//!
//! Usado pelo servidor (instalar e voltar) e pelo supervisor (volta automatica e restauracao do
//! banco). O supervisor pode ser de uma versao mais antiga que o servidor: o state.json so ganha
//! campos opcionais (`#[serde(default)]`) e nunca muda o significado dos existentes.

use crate::infra::db::Db;
use crate::infra::now;
use crate::setup::config;
use anyhow::{Context, Result, anyhow, ensure};
use serde::{Deserialize, Serialize};
use std::ffi::OsString;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

const HISTORY: usize = 30;
/// Copias do banco mantidas alem das que o estado ainda usa.
const BACKUPS: usize = 5;
const DB_FILE: &str = "deployer.db";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Kind {
    Update,
    Rollback,
}

/// Troca feita por um servidor que ainda nao foi confirmada pelo seguinte.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct Pending {
    pub kind: Kind,
    pub from: String,
    pub to: String,
    pub at: String,
    /// Copia do banco (pasta em updates/backups) a restaurar na volta automatica (atualizacao) ou
    /// antes de subir (volta manual com `restore_db`).
    #[serde(default)]
    pub backup: Option<String>,
    #[serde(default)]
    pub restore_db: bool,
    /// Resultado da restauracao feita pelo supervisor (None = nao pedida ou ainda nao feita).
    #[serde(default)]
    pub db_restored: Option<Result<String, String>>,
}

impl Pending {
    pub(crate) fn db_note(&self) -> Option<String> {
        match &self.db_restored {
            Some(Ok(at)) => Some(format!("Banco restaurado da cópia de {at}.")),
            Some(Err(error)) => Some(format!("O banco não foi restaurado: {error}")),
            None if self.restore_db => Some("O banco não foi restaurado.".into()),
            None => None,
        }
    }
}

/// Versao cujo binario esta guardado em `Layout::prev`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct Previous {
    pub version: String,
    pub since: String,
    /// Copia do banco feita quando esta versao deixou de rodar.
    #[serde(default)]
    pub backup: Option<String>,
    #[serde(default)]
    pub backup_at: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum EntryKind {
    Update,
    Rollback,
    AutoRollback,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct Entry {
    pub at: String,
    pub kind: EntryKind,
    pub from: String,
    pub to: String,
    pub ok: bool,
    #[serde(default)]
    pub message: Option<String>,
}

impl Entry {
    pub(crate) fn new(
        kind: EntryKind,
        from: &str,
        to: &str,
        ok: bool,
        message: Option<String>,
    ) -> Self {
        Entry {
            at: now(),
            kind,
            from: from.to_owned(),
            to: to.to_owned(),
            ok,
            message,
        }
    }
}

#[derive(Debug, Default, Serialize, Deserialize)]
pub(crate) struct State {
    #[serde(default)]
    pub pending: Option<Pending>,
    #[serde(default)]
    pub previous: Option<Previous>,
    #[serde(default)]
    pub history: Vec<Entry>,
}

impl State {
    pub(crate) fn load(layout: &Layout) -> Result<State> {
        let path = layout.state_file();
        match fs::read(&path) {
            Ok(bytes) => {
                serde_json::from_slice(&bytes).with_context(|| format!("lendo {}", path.display()))
            }
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(State::default()),
            Err(error) => Err(error).with_context(|| format!("lendo {}", path.display())),
        }
    }

    pub(crate) fn save(&self, layout: &Layout) -> Result<()> {
        let dir = layout.updates();
        fs::create_dir_all(&dir).with_context(|| format!("criando {}", dir.display()))?;
        let bytes = serde_json::to_vec_pretty(self)?;
        config::write_private(&layout.state_file(), &bytes)
    }

    pub(crate) fn record(&mut self, entry: Entry) {
        self.history.push(entry);
        let extra = self.history.len().saturating_sub(HISTORY);
        self.history.drain(..extra);
    }

    fn referenced_backups(&self) -> Vec<&str> {
        let pending = self.pending.as_ref().and_then(|p| p.backup.as_deref());
        let previous = self.previous.as_ref().and_then(|p| p.backup.as_deref());
        pending.into_iter().chain(previous).collect()
    }
}

/// Copia do banco feita antes de uma troca.
pub(crate) struct Backup {
    pub name: String,
    pub at: String,
}

/// Onde ficam os arquivos da troca de versao.
#[derive(Clone, Debug)]
pub(crate) struct Layout {
    data: PathBuf,
    exe: PathBuf,
}

impl Layout {
    pub(crate) fn new(data: &Path, exe: &Path) -> Self {
        Layout {
            data: data.to_owned(),
            exe: exe.to_owned(),
        }
    }

    pub(crate) fn exe_dir(&self) -> &Path {
        self.exe.parent().unwrap_or(Path::new("."))
    }

    pub(crate) fn data(&self) -> &Path {
        &self.data
    }

    fn updates(&self) -> PathBuf {
        self.data.join("updates")
    }

    fn state_file(&self) -> PathBuf {
        self.updates().join("state.json")
    }

    pub(crate) fn download_dir(&self) -> PathBuf {
        self.updates().join("download")
    }

    fn backups_dir(&self) -> PathBuf {
        self.updates().join("backups")
    }

    /// `deployer.exe` -> `deployer.<tag>.exe`; `deployer` -> `deployer.<tag>`.
    fn sibling(&self, tag: &str) -> PathBuf {
        let stem = self.exe.file_stem().unwrap_or_default();
        let mut name = OsString::from(stem);
        name.push(".");
        name.push(tag);
        if let Some(ext) = self.exe.extension() {
            name.push(".");
            name.push(ext);
        }
        self.exe.with_file_name(name)
    }

    /// Binario da versao anterior.
    pub(crate) fn prev(&self) -> PathBuf {
        self.sibling("prev")
    }

    /// Binario novo, ja conferido, esperando a troca.
    pub(crate) fn staged(&self) -> PathBuf {
        self.sibling("new")
    }

    /// Nome livre para tirar um binario do caminho. No Windows o executavel em uso pode ser
    /// renomeado, mas nao apagado: ele fica aqui ate `cleanup` conseguir apagar.
    fn trash(&self) -> PathBuf {
        let mut random = [0; 6];
        let tag = getrandom::fill(&mut random)
            .map(|()| hex::encode(random))
            .unwrap_or_else(|_| format!("{}", std::process::id()));
        self.sibling(&format!("old-{tag}"))
    }

    /// Apaga o que sobrou de trocas anteriores (binarios descartados e o novo nao usado).
    pub(crate) fn cleanup(&self) {
        let stem = self.exe.file_stem().unwrap_or_default().to_string_lossy();
        let old = format!("{stem}.old-");
        let swap = self.sibling("swap");
        let Ok(entries) = fs::read_dir(self.exe_dir()) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let name = entry.file_name();
            if name.to_string_lossy().starts_with(&old) || path == swap {
                let _ = fs::remove_file(&path);
            }
        }
        self.discard_staged();
    }

    pub(crate) fn discard_staged(&self) {
        let _ = fs::remove_file(self.staged());
    }

    /// A troca grava na pasta do executavel (o binario novo e o anterior ficam ao lado dele).
    pub(crate) fn check_writable(&self) -> std::io::Result<()> {
        let probe = self.sibling(&format!("write-test-{}", std::process::id()));
        fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&probe)?;
        fs::remove_file(&probe)
    }

    /// Copia o download conferido para `staged`, com as permissoes do executavel atual. Um arquivo
    /// novo (e nao `fs::copy`) herda a ACL da pasta do executavel no Windows.
    pub(crate) fn stage(&self, downloaded: &Path) -> Result<()> {
        let staged = self.staged();
        let copy = || -> std::io::Result<()> {
            let mut source = fs::File::open(downloaded)?;
            let mut target = fs::File::create(&staged)?;
            std::io::copy(&mut source, &mut target)?;
            target.sync_all()?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let mode = fs::metadata(&self.exe)
                    .map(|meta| meta.permissions().mode())
                    .unwrap_or(0o755);
                fs::set_permissions(&staged, fs::Permissions::from_mode(mode | 0o100))?;
            }
            Ok(())
        };
        copy()
            .inspect_err(|_| self.discard_staged())
            .with_context(|| format!("gravando {}", staged.display()))
    }

    /// Atual -> anterior, `staged` -> atual. O anterior que havia vai embora.
    fn swap_in_staged(&self) -> Result<()> {
        let prev = self.prev();
        if prev.exists() {
            fs::rename(&prev, self.trash()).context("tirando o binário anterior do caminho")?;
        }
        fs::rename(&self.exe, &prev).context("guardando o binário atual como anterior")?;
        if let Err(error) = fs::rename(self.staged(), &self.exe) {
            let _ = fs::rename(&prev, &self.exe);
            return Err(error).context("colocando o binário novo no lugar");
        }
        self.cleanup();
        Ok(())
    }

    /// Volta manual: o anterior vira o atual e o atual vira o anterior.
    fn swap_with_previous(&self) -> Result<()> {
        let prev = self.prev();
        ensure!(prev.is_file(), "binário anterior não encontrado");
        let parked = self.sibling("swap");
        fs::rename(&self.exe, &parked).context("tirando o binário atual do caminho")?;
        if let Err(error) = fs::rename(&prev, &self.exe) {
            let _ = fs::rename(&parked, &self.exe);
            return Err(error).context("colocando o binário anterior no lugar");
        }
        fs::rename(&parked, &prev).context("guardando o binário atual como anterior")
    }

    /// Volta automatica: descarta o atual e poe o anterior no lugar.
    pub(crate) fn restore_previous(&self) -> Result<()> {
        let prev = self.prev();
        ensure!(prev.is_file(), "binário anterior não encontrado");
        let trash = self.trash();
        let moved = match fs::rename(&self.exe, &trash) {
            Ok(()) => true,
            // Caiu no meio de uma troca: o caminho ja esta livre.
            Err(error) if error.kind() == ErrorKind::NotFound => false,
            Err(error) => return Err(error).context("tirando o binário com problema do caminho"),
        };
        if let Err(error) = fs::rename(&prev, &self.exe) {
            if moved {
                let _ = fs::rename(&trash, &self.exe);
            }
            return Err(error).context("colocando o binário anterior no lugar");
        }
        self.cleanup();
        Ok(())
    }
}

/// Copia consistente do banco (`VACUUM INTO`, funciona com o banco aberto) e do config.json.
pub(crate) fn backup(layout: &Layout, db: &Db, version: &str, state: &State) -> Result<Backup> {
    let stamp = chrono::Local::now().format("%Y%m%d-%H%M%S");
    let base = format!("{stamp}-v{version}");
    let root = layout.backups_dir();
    fs::create_dir_all(&root).with_context(|| format!("criando {}", root.display()))?;
    let (name, dir) = (0..100)
        .map(|n| {
            let name = if n == 0 {
                base.clone()
            } else {
                format!("{base}-{n}")
            };
            let dir = root.join(&name);
            (name, dir)
        })
        .find(|(_, dir)| fs::create_dir(dir).is_ok())
        .ok_or_else(|| anyhow!("não foi possível criar a pasta da cópia do banco"))?;
    let target = dir.join(DB_FILE);
    let result = (|| -> Result<()> {
        let target = target
            .to_str()
            .ok_or_else(|| anyhow!("caminho da cópia não é UTF-8"))?;
        db.lock()?
            .execute("VACUUM INTO ?1", [target])
            .context("copiando o banco")?;
        let config = config::config_path(layout.data());
        if config.is_file() {
            fs::copy(&config, dir.join("config.json")).context("copiando o config.json")?;
        }
        Ok(())
    })();
    if let Err(error) = result {
        let _ = fs::remove_dir_all(&dir);
        return Err(error);
    }
    prune_backups(layout, state, &name);
    Ok(Backup { name, at: now() })
}

/// Mantem as BACKUPS copias mais novas, alem das que o estado ainda usa.
fn prune_backups(layout: &Layout, state: &State, keep: &str) {
    let Ok(entries) = fs::read_dir(layout.backups_dir()) else {
        return;
    };
    let mut names: Vec<String> = entries
        .flatten()
        .filter(|e| e.path().is_dir())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    // O nome comeca com a data (AAAAMMDD-HHMMSS): ordem alfabetica = ordem de criacao.
    names.sort_unstable_by(|a, b| b.cmp(a));
    let referenced = state.referenced_backups();
    for name in names.iter().skip(BACKUPS) {
        if name != keep && !referenced.contains(&name.as_str()) {
            let _ = fs::remove_dir_all(layout.backups_dir().join(name));
        }
    }
}

/// Poe a copia `backup` no lugar do banco. So com o servidor parado (supervisor).
pub(crate) fn restore_db(layout: &Layout, backup: &str) -> Result<()> {
    ensure!(
        !backup.is_empty() && !backup.contains(['/', '\\']) && backup != "..",
        "nome de cópia inválido"
    );
    let source = layout.backups_dir().join(backup).join(DB_FILE);
    ensure!(source.is_file(), "cópia do banco não encontrada ({backup})");
    let db = layout.data().join(DB_FILE);
    let mut tmp = db.clone().into_os_string();
    tmp.push(".restore");
    let tmp = PathBuf::from(tmp);
    fs::copy(&source, &tmp).context("copiando a cópia do banco")?;
    // O -wal e o -shm sao do banco que sai; com eles, o SQLite reaplicaria escritas dele.
    for suffix in ["-wal", "-shm"] {
        let mut path = db.clone().into_os_string();
        path.push(suffix);
        match fs::remove_file(&path) {
            Ok(()) => {}
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            Err(error) => {
                let _ = fs::remove_file(&tmp);
                return Err(error).with_context(|| format!("apagando {}", path.display()));
            }
        }
    }
    fs::rename(&tmp, &db).context("colocando a cópia no lugar do banco")
}

/// Atualizacao: binario novo no lugar, o atual vira o anterior e a troca fica pendente ate o
/// servidor novo confirmar (ou o supervisor voltar).
pub(crate) fn apply_update(
    layout: &Layout,
    state: &mut State,
    from: &str,
    to: &str,
    backup: Backup,
) -> Result<()> {
    layout.swap_in_staged()?;
    let previous = state.previous.replace(Previous {
        version: from.to_owned(),
        since: now(),
        backup: Some(backup.name.clone()),
        backup_at: Some(backup.at),
    });
    state.pending = Some(Pending {
        kind: Kind::Update,
        from: from.to_owned(),
        to: to.to_owned(),
        at: now(),
        backup: Some(backup.name),
        restore_db: false,
        db_restored: None,
    });
    if let Err(error) = state.save(layout) {
        // Sem o estado gravado o supervisor nao saberia voltar: desfaz a troca.
        let _ = layout.restore_previous();
        state.pending = None;
        state.previous = previous;
        return Err(error);
    }
    Ok(())
}

/// Volta manual: troca o atual pelo anterior. O atual vira o anterior (da para ir e voltar), com a
/// copia do banco feita agora. Com `restore_db`, o supervisor poe a copia do banco da versao
/// anterior no lugar antes de subi-la.
pub(crate) fn apply_rollback(
    layout: &Layout,
    state: &mut State,
    from: &str,
    restore_db: bool,
    backup: Backup,
) -> Result<()> {
    let target = state
        .previous
        .clone()
        .ok_or_else(|| anyhow!("não há versão anterior guardada"))?;
    ensure!(
        !restore_db || target.backup.is_some(),
        "não há cópia do banco da versão anterior"
    );
    layout.swap_with_previous()?;
    state.previous = Some(Previous {
        version: from.to_owned(),
        since: now(),
        backup: Some(backup.name),
        backup_at: Some(backup.at),
    });
    state.pending = Some(Pending {
        kind: Kind::Rollback,
        from: from.to_owned(),
        to: target.version.clone(),
        at: now(),
        backup: target.backup.clone(),
        restore_db,
        db_restored: None,
    });
    if let Err(error) = state.save(layout) {
        let _ = layout.swap_with_previous();
        state.pending = None;
        state.previous = Some(target);
        return Err(error);
    }
    Ok(())
}

/// Supervisor, antes de subir o servidor: restaura o banco pedido na volta manual.
pub(crate) fn before_start(layout: &Layout) -> Result<()> {
    let mut state = State::load(layout)?;
    let Some(pending) = state.pending.as_mut() else {
        return Ok(());
    };
    if !pending.restore_db || pending.db_restored.is_some() {
        return Ok(());
    }
    let backup = pending.backup.clone().unwrap_or_default();
    let result = restore_db(layout, &backup);
    pending.db_restored = Some(match &result {
        Ok(()) => Ok(backup_label(&backup)),
        Err(error) => Err(format!("{error:#}")),
    });
    state.save(layout)?;
    result
}

/// Nome da copia (`AAAAMMDD-HHMMSS-vX`) em texto: `AAAA-MM-DD HH:MM:SS`.
fn backup_label(name: &str) -> String {
    let b = name.as_bytes();
    if b.len() >= 15 && b[8] == b'-' && b[..8].iter().chain(&b[9..15]).all(u8::is_ascii_digit) {
        format!(
            "{}-{}-{} {}:{}:{}",
            &name[0..4],
            &name[4..6],
            &name[6..8],
            &name[9..11],
            &name[11..13],
            &name[13..15]
        )
    } else {
        name.to_owned()
    }
}

/// Supervisor, quando o servidor sai sem pedir reinicio: se havia atualizacao em teste, poe a
/// versao anterior de volta e restaura o banco. true = voltou (suba o servidor de novo).
pub(crate) fn auto_rollback(layout: &Layout, reason: &str) -> Result<bool> {
    let mut state = State::load(layout)?;
    let Some(pending) = state.pending.clone() else {
        return Ok(false);
    };
    if pending.kind != Kind::Update {
        // Volta manual que nao subiu: voltar de novo poderia virar um vaivem sem fim.
        return Ok(false);
    }
    if let Err(error) = layout.restore_previous() {
        state.pending = None;
        state.record(Entry::new(
            EntryKind::AutoRollback,
            &pending.to,
            &pending.from,
            false,
            Some(format!(
                "A versão {} parou antes de confirmar ({reason}) e a volta para a {} falhou: {error:#}",
                pending.to, pending.from
            )),
        ));
        state.save(layout)?;
        return Err(error);
    }
    let db = match pending.backup.as_deref().map(|b| restore_db(layout, b)) {
        Some(Ok(())) => " e restaurou o banco de antes da atualização".to_owned(),
        Some(Err(error)) => format!("; o banco não foi restaurado: {error:#}"),
        None => String::new(),
    };
    state.pending = None;
    // O binario anterior voltou para o lugar: nao ha mais anterior guardado.
    state.previous = None;
    state.record(Entry::new(
        EntryKind::AutoRollback,
        &pending.to,
        &pending.from,
        true,
        Some(format!(
            "A versão {} parou antes de confirmar ({reason}). Voltou para a {}{db}.",
            pending.to, pending.from
        )),
    ));
    state.save(layout)?;
    Ok(true)
}
