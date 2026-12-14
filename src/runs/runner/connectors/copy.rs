//! Sincronizacao incremental entre pastas locais.
//!
//! Padrao: cada arquivo da origem e comparado com o destino (tamanho e data) e so os diferentes
//! sao copiados. Com changed_only="true" (opcional, como no SFTP) o destino guarda o que ja
//! recebeu (runs/targets.rs) e a copia seguinte nem lista o destino: copia o que mudou na origem
//! desde a ultima copia com sucesso e apaga o que saiu dela (util em pasta de rede grande). A
//! primeira copia rastreada (ou depois de "Enviar tudo na proxima") faz a comparacao normal.
//!
//! Seguranca do destino: workdir, source e target com ${VAR} inexistente ou vazia falham o passo;
//! target com ".." e recusado (nada de resolver pelo texto); o destino nunca fica dentro da pasta
//! de dados do Deployer (nem a contem); com delete_removed, nunca na raiz de uma unidade ou na
//! pasta pessoal do usuario do servico. `ignore` segue as regras do SFTP/FTP (transfer::Ignore,
//! `.git` sempre ignorado).

use super::transfer::Ignore;
use super::{ActionCtx, ssh};
use crate::pipelines::{
    COPY_CHANGED_ONLY, COPY_DELETE_REMOVED, COPY_IGNORE, COPY_SOURCE, COPY_TARGET,
};
use crate::runs::{changeset, targets};
use anyhow::{Context, Result, bail};
use std::collections::HashSet;
use std::fs::{FileTimes, Metadata};
use std::io::ErrorKind;
use std::path::{Component, Path, PathBuf};
use tokio::{fs, io::AsyncWriteExt};

const LOG_LIMIT: usize = 500;

/// Campos de caminho ja expandidos (workdir, source, target), com a regra de expand_required.
fn paths(ctx: &ActionCtx<'_>) -> Result<(String, String, String), String> {
    let workdir = ctx.expand_required(
        ctx.action
            .workdir
            .as_deref()
            .unwrap_or(&ctx.pipeline.workdir),
        "workdir",
    )?;
    Ok((
        workdir,
        ctx.param_required(COPY_SOURCE)?,
        ctx.param_required(COPY_TARGET)?,
    ))
}

/// Pasta de dados do Deployer (a do banco), para o destino nunca cair nela. None = banco em
/// memoria (testes) ou caminho indisponivel.
fn data_dir(ctx: &ActionCtx<'_>) -> Option<PathBuf> {
    let conn = ctx.runner.db.lock().ok()?;
    let file = conn.path().filter(|path| !path.is_empty())?;
    let dir = Path::new(file).parent()?.to_owned();
    drop(conn);
    std::fs::canonicalize(dir).ok()
}

pub(super) async fn run(ctx: &ActionCtx<'_>) -> Result<Option<i32>> {
    let (workdir, source, target) = match paths(ctx) {
        Ok(paths) => paths,
        Err(message) => {
            ctx.log.write("err", &message)?;
            return Ok(Some(1));
        }
    };
    let delete = ctx.param(COPY_DELETE_REMOVED);
    let ignore = ctx.param(COPY_IGNORE);
    let protected = data_dir(ctx);
    let changed_only = ctx.param(COPY_CHANGED_ONLY);
    let mut stats = Stats::default();
    let result = ssh::guard(ctx, ssh::deadline(ctx), async {
        let options = Options::read(
            &workdir,
            &source,
            &target,
            &delete,
            &ignore,
            protected.as_deref(),
        )
        .await?;
        let mut log = |stream: &str, text: &str| ctx.log.write(stream, text);
        let tracked = match changed_only.trim() {
            "" | "false" => false,
            "true" => true,
            _ => bail!("O parâmetro changed_only deve ser true ou false."),
        };
        if !tracked {
            options.sync(&mut stats, &mut log).await?;
            return Ok(None);
        }
        let key = options.key();
        let manifest = match ctx.runner.db.get_target(ctx.pipeline.id, &key)? {
            Some((target, previous)) => {
                log(
                    "sys",
                    &format!(
                        "Copiando só o que mudou desde a última cópia ({})",
                        targets::describe(&target)
                    ),
                )?;
                options.sync_tracked(previous, &mut stats, &mut log).await?
            }
            None => {
                log(
                    "sys",
                    "Primeira cópia para este destino: comparando todos os arquivos",
                )?;
                let files = options.sync(&mut stats, &mut log).await?;
                Options::snapshot(files).await?
            }
        };
        Ok(Some((key, display_path(&options.target), manifest)))
    })
    .await;
    if stats.omitted > 0 {
        ctx.log
            .write("sys", &format!("... e mais {}", stats.omitted))?;
    }
    ctx.log.write(
        "sys",
        &format!(
            "{} copiados, {} apagados, {} iguais",
            stats.copied, stats.deleted, stats.equal
        ),
    )?;
    match result {
        Err(stop) => ssh::stopped(ctx, stop),
        Ok(Ok(None)) => Ok(Some(0)),
        Ok(Ok(Some((key, label, manifest)))) => {
            let commit = changeset::head(Path::new(&workdir)).await;
            ctx.runner.db.save_target(&targets::TargetRecord {
                pipeline_id: ctx.pipeline.id,
                key: &key,
                kind: "copy",
                action_name: &ctx.action.name,
                target: &label,
                commit_sha: commit.as_deref(),
                run_id: ctx.run_id,
                manifest: &manifest,
            })?;
            Ok(Some(0))
        }
        Ok(Err(error)) => {
            ctx.log.write("err", &format!("{error:#}"))?;
            Ok(Some(1))
        }
    }
}

#[derive(Default)]
struct Stats {
    copied: usize,
    deleted: usize,
    equal: usize,
    lines: usize,
    omitted: usize,
}

type Log<'a> = dyn FnMut(&str, &str) -> Result<()> + Send + 'a;

impl Stats {
    fn line(&mut self, log: &mut Log<'_>, stream: &str, message: String) -> Result<()> {
        if self.lines == LOG_LIMIT {
            self.omitted += 1;
            return Ok(());
        }
        self.lines += 1;
        log(stream, &message)
    }
}

struct Options {
    source: PathBuf,
    target: PathBuf,
    delete: bool,
    ignore: Ignore,
}

impl Options {
    /// `protected` = pasta de dados do Deployer (canonica): o destino nao pode cair nela nem
    /// conte-la.
    async fn read(
        workdir: &str,
        source: &str,
        target: &str,
        delete: &str,
        ignore: &str,
        protected: Option<&Path>,
    ) -> Result<Self> {
        let target = Path::new(target.trim());
        if !target.is_absolute() {
            bail!("Informe um caminho absoluto para a pasta de destino (target).");
        }
        if target
            .components()
            .any(|part| matches!(part, Component::ParentDir))
        {
            bail!(
                "Recusado: o destino {} tem \"..\" (subir de pasta); use o caminho completo da pasta.",
                target.display()
            );
        }
        let source = Path::new(source.trim());
        if source.has_root() || matches!(source.components().next(), Some(Component::Prefix(_))) {
            bail!("A origem deve ficar dentro da pasta de trabalho e usar um caminho relativo.");
        }
        let workdir = if workdir.trim().is_empty() {
            "."
        } else {
            workdir.trim()
        };
        let root = fs::canonicalize(workdir)
            .await
            .with_context(|| format!("Falha ao resolver a pasta de trabalho {workdir}"))?;
        let source = resolve_source(&root, source)
            .await
            .context("Origem inválida")?;
        let target = resolve_target(target).await.context("Destino inválido")?;
        if paths_overlap(&source, &target) {
            bail!("Origem e destino devem ser pastas distintas e uma não pode conter a outra.");
        }
        if let Some(data) = protected
            && paths_overlap(data, &target)
        {
            bail!(
                "Recusado: o destino {} fica dentro da pasta de dados do Deployer ({}) ou a contém.",
                display_path(&target),
                display_path(data)
            );
        }
        let delete = match delete.trim() {
            "" | "false" => false,
            "true" => true,
            _ => bail!("O parâmetro delete_removed deve ser true ou false."),
        };
        if delete {
            check_delete_target(&target)?;
        }
        Ok(Self {
            source,
            target,
            delete,
            ignore: Ignore::new(ignore).map_err(anyhow::Error::msg)?,
        })
    }

    async fn sync(
        &self,
        stats: &mut Stats,
        mut log: impl FnMut(&str, &str) -> Result<()> + Send,
    ) -> Result<Vec<(String, PathBuf)>> {
        fs::create_dir_all(&self.target)
            .await
            .with_context(|| format!("Falha ao criar o destino {}", self.target.display()))?;
        let mut files = Vec::new();
        let mut pending = vec![PathBuf::new()];
        while let Some(dir) = pending.pop() {
            let mut entries = fs::read_dir(self.source.join(&dir)).await?;
            while let Some(entry) = entries.next_entry().await? {
                let rel = dir.join(entry.file_name());
                if self.ignore.matches(&shown(&rel)) {
                    continue;
                }
                if self
                    .sync_entry(&rel, &mut pending, stats, &mut log)
                    .await
                    .with_context(|| format!("Falha ao sincronizar {}", shown(&rel)))?
                {
                    files.push((shown(&rel), self.source.join(&rel)));
                }
            }
        }
        if self.delete {
            self.prune(stats, &mut log).await?;
        }
        Ok(files)
    }

    /// Chave do destino no registro de copias (ver runs/targets.rs).
    fn key(&self) -> String {
        format!("copy|{}|{}", self.source.display(), self.target.display())
    }

    /// Arquivos da origem (relativo com "/", caminho) e as pastas, sem ignorados nem links.
    async fn source_files(
        &self,
        stats: &mut Stats,
        log: &mut Log<'_>,
    ) -> Result<(Vec<(String, PathBuf)>, HashSet<String>)> {
        let mut files = Vec::new();
        let mut dirs = HashSet::new();
        let mut pending = vec![PathBuf::new()];
        while let Some(dir) = pending.pop() {
            let mut entries = fs::read_dir(self.source.join(&dir)).await?;
            while let Some(entry) = entries.next_entry().await? {
                let rel = dir.join(entry.file_name());
                if self.ignore.matches(&shown(&rel)) {
                    continue;
                }
                let meta = fs::symlink_metadata(entry.path()).await?;
                if is_link(&meta) {
                    stats.line(log, "sys", format!("Link ignorado: {}", shown(&rel)))?;
                } else if meta.is_dir() {
                    dirs.insert(shown(&rel));
                    pending.push(rel);
                } else if meta.is_file() {
                    files.push((shown(&rel), entry.path()));
                } else {
                    stats.line(
                        log,
                        "sys",
                        format!("Tipo de arquivo ignorado: {}", shown(&rel)),
                    )?;
                }
            }
        }
        files.sort();
        Ok((files, dirs))
    }

    /// Registro dos arquivos copiados ou iguais na primeira copia.
    async fn snapshot(files: Vec<(String, PathBuf)>) -> Result<targets::Manifest> {
        let compared =
            tokio::task::spawn_blocking(move || targets::compare(&files, None, |_| false))
                .await??;
        Ok(compared.next)
    }

    /// Copia so o que mudou desde `previous` e apaga no destino o que saiu da origem, sem listar o
    /// destino. Devolve o registro novo.
    async fn sync_tracked(
        &self,
        previous: targets::Manifest,
        stats: &mut Stats,
        log: &mut Log<'_>,
    ) -> Result<targets::Manifest> {
        let (files, dirs) = self.source_files(stats, log).await?;
        let source = self.source.clone();
        let ignore = self.ignore.clone();
        let compared = tokio::task::spawn_blocking(move || {
            targets::compare(&files, Some(&previous), |rel| {
                // Ignorados e o que ainda existe na origem (ex.: virou pasta) nao sao apagados.
                !ignore.matches(rel)
                    && matches!(
                        std::fs::symlink_metadata(source.join(rel)),
                        Err(error) if error.kind() == ErrorKind::NotFound
                    )
            })
        })
        .await??;
        stats.equal = compared.unchanged;
        self.checked_target(Path::new("")).await?;
        fs::create_dir_all(&self.target)
            .await
            .with_context(|| format!("Falha ao criar o destino {}", self.target.display()))?;
        for rel in &compared.changed {
            let source = self.source.join(rel);
            let target = self.target.join(rel);
            async {
                let existing = self.checked_target(Path::new(rel)).await?;
                if let Some(parent) = target.parent() {
                    fs::create_dir_all(parent).await?;
                }
                if existing.is_some_and(|meta| !meta.is_file()) {
                    bail!("O destino não é um arquivo regular.");
                }
                let modified = fs::metadata(&source).await?.modified().ok();
                copy_file(&source, &target, modified).await
            }
            .await
            .with_context(|| format!("Falha ao sincronizar {rel}"))?;
            stats.copied += 1;
            stats.line(log, "out", format!("Copiado: {rel}"))?;
        }
        for rel in &compared.removed {
            let target = self.target.join(rel);
            if self
                .checked_target(Path::new(rel))
                .await?
                .is_some_and(|meta| meta.is_file())
            {
                fs::remove_file(&target)
                    .await
                    .with_context(|| format!("Falha ao apagar {}", target.display()))?;
                stats.deleted += 1;
                stats.line(log, "out", format!("Apagado: {rel}"))?;
            }
        }
        // Pastas que sairam da origem junto com os apagados: das mais fundas para cima; se sobrou
        // algo no destino, a pasta fica.
        for rel in targets::emptied_dirs(&compared.removed, &dirs) {
            self.checked_target(Path::new(rel)).await?;
            let dir = self.target.join(rel);
            match fs::remove_dir(&dir).await {
                Ok(()) => {}
                Err(error)
                    if matches!(
                        error.kind(),
                        ErrorKind::NotFound | ErrorKind::DirectoryNotEmpty
                    ) || (cfg!(windows) && error.raw_os_error() == Some(145)) => {}
                Err(error) => {
                    let _ = log(
                        "sys",
                        &format!("Aviso: falha ao apagar {}: {error}", dir.display()),
                    );
                }
            }
        }
        Ok(compared.next)
    }

    /// Confere o destino da raiz para a folha antes de usar o caminho.
    async fn checked_target(&self, rel: &Path) -> Result<Option<Metadata>> {
        let mut path = self.target.clone();
        let mut components = rel.components();
        loop {
            let meta = metadata(&path)
                .await
                .with_context(|| format!("Falha ao acessar {}", path.display()))?;
            if meta.as_ref().is_some_and(is_link) {
                bail!(
                    "Destino recusado: {} é um link ou junction.",
                    path.display()
                );
            }
            let Some(component) = components.next() else {
                return Ok(meta);
            };
            if meta.is_none() {
                return Ok(None);
            }
            path.push(component);
        }
    }

    async fn sync_entry(
        &self,
        rel: &Path,
        pending: &mut Vec<PathBuf>,
        stats: &mut Stats,
        log: &mut Log<'_>,
    ) -> Result<bool> {
        let source = self.source.join(rel);
        let target = self.target.join(rel);
        let source_meta = fs::symlink_metadata(&source).await?;
        let target_meta = metadata(&target).await?;
        if is_link(&source_meta) || target_meta.as_ref().is_some_and(is_link) {
            stats.line(log, "sys", format!("Link ignorado: {}", shown(rel)))?;
            return Ok(false);
        }
        if source_meta.is_dir() {
            if !target_meta.as_ref().is_some_and(Metadata::is_dir) {
                fs::create_dir(&target).await?;
            }
            pending.push(rel.to_owned());
        } else if source_meta.is_file() {
            let modified = source_meta.modified().ok();
            if let Some(existing) = target_meta {
                if !existing.is_file() {
                    bail!("O destino não é um arquivo regular.");
                }
                if existing.len() == source_meta.len() && existing.modified().ok() == modified {
                    stats.equal += 1;
                    return Ok(true);
                }
            }
            copy_file(&source, &target, modified).await?;
            stats.copied += 1;
            stats.line(log, "out", format!("Copiado: {}", shown(rel)))?;
            return Ok(true);
        } else {
            stats.line(
                log,
                "sys",
                format!("Tipo de arquivo ignorado: {}", shown(rel)),
            )?;
        }
        Ok(false)
    }

    async fn prune(&self, stats: &mut Stats, log: &mut Log<'_>) -> Result<()> {
        let mut pending = vec![PathBuf::new()];
        let mut removed_dirs = Vec::new();
        while let Some(dir) = pending.pop() {
            let mut entries = fs::read_dir(self.target.join(&dir)).await?;
            while let Some(entry) = entries.next_entry().await? {
                let rel = dir.join(entry.file_name());
                if self.ignore.matches(&shown(&rel)) {
                    continue;
                }
                let target = entry.path();
                let meta = fs::symlink_metadata(&target).await?;
                if is_link(&meta) {
                    // A fase de copia ja avisou sobre links com correspondente na origem.
                    if metadata(&self.source.join(&rel)).await?.is_none() {
                        stats.line(log, "sys", format!("Link ignorado: {}", shown(&rel)))?;
                    }
                    continue;
                }
                let source = metadata(&self.source.join(&rel)).await?;
                if meta.is_dir() {
                    if source.as_ref().is_some_and(|m| is_link(m) || !m.is_dir()) {
                        continue;
                    }
                    if source.is_none() {
                        removed_dirs.push(target);
                    }
                    pending.push(rel);
                } else if meta.is_file() && source.is_none() {
                    fs::remove_file(&target)
                        .await
                        .with_context(|| format!("Falha ao apagar {}", target.display()))?;
                    stats.deleted += 1;
                    stats.line(log, "out", format!("Apagado: {}", shown(&rel)))?;
                }
            }
        }
        for dir in removed_dirs.into_iter().rev() {
            match fs::remove_dir(&dir).await {
                Ok(()) => {}
                Err(error) if error.kind() == ErrorKind::DirectoryNotEmpty => {}
                Err(error) => {
                    return Err(error)
                        .with_context(|| format!("Falha ao apagar {}", dir.display()));
                }
            }
        }
        Ok(())
    }
}

async fn metadata(path: &Path) -> std::io::Result<Option<Metadata>> {
    match fs::symlink_metadata(path).await {
        Ok(meta) => Ok(Some(meta)),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn is_link(meta: &Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        // Inclui junctions e outros reparse points.
        meta.file_attributes() & 0x400 != 0
    }
    #[cfg(not(windows))]
    meta.file_type().is_symlink()
}

/// `delete_removed` apaga do destino tudo o que nao esta na origem: nunca na raiz de uma unidade
/// ("/", "C:\", "\\servidor\compartilhamento\") nem na pasta pessoal do usuario do servico.
fn check_delete_target(target: &Path) -> Result<()> {
    let home = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
        .filter(|home| !home.is_empty())
        .and_then(|home| std::fs::canonicalize(home).ok());
    let is_home = home.is_some_and(|home| same_path(&home, target));
    if target.parent().is_none() || is_home {
        bail!(
            "Recusado: \"Apagar removidos\" com o destino {} apagaria a raiz da unidade ou a pasta \
             pessoal do usuário. Use a pasta do site (ex.: /var/www/app).",
            display_path(target)
        );
    }
    Ok(())
}

fn same_path(a: &Path, b: &Path) -> bool {
    #[cfg(windows)]
    {
        windows_components(a) == windows_components(b)
    }
    #[cfg(not(windows))]
    {
        a == b
    }
}

fn paths_overlap(source: &Path, target: &Path) -> bool {
    #[cfg(windows)]
    {
        let source = windows_components(source);
        let target = windows_components(target);
        components_start_with(&source, &target) || components_start_with(&target, &source)
    }
    #[cfg(not(windows))]
    {
        source.starts_with(target) || target.starts_with(source)
    }
}

#[cfg(windows)]
fn components_start_with(path: &[String], base: &[String]) -> bool {
    path.len() >= base.len() && path.iter().zip(base).all(|(path, base)| path == base)
}

#[cfg(windows)]
fn windows_components(path: &Path) -> Vec<String> {
    path.components()
        .filter_map(|component| match component {
            Component::Prefix(prefix) => {
                let raw = prefix.as_os_str().to_string_lossy();
                let normalized = raw
                    .strip_prefix(r"\\?\")
                    .or_else(|| raw.strip_prefix(r"\\.\"))
                    .unwrap_or(&raw);
                let normalized = if normalized
                    .get(..4)
                    .is_some_and(|head| head.eq_ignore_ascii_case("UNC\\"))
                {
                    format!(r"\\{}", &normalized[4..])
                } else {
                    normalized.to_owned()
                };
                Some(normalized.to_lowercase())
            }
            Component::RootDir => Some("\\".into()),
            Component::CurDir => None,
            Component::ParentDir => Some("..".into()),
            Component::Normal(part) => Some(part.to_string_lossy().to_lowercase()),
        })
        .collect()
}

async fn resolve_source(base: &Path, path: &Path) -> Result<PathBuf> {
    check_directory(base, &fs::symlink_metadata(base).await?)?;
    let mut resolved = base.to_owned();
    for part in path.components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir => {
                if resolved == base {
                    bail!("A origem está fora da pasta de trabalho.");
                }
                resolved.pop();
            }
            Component::Prefix(_) | Component::RootDir => {
                bail!("Use um caminho relativo na origem.")
            }
            Component::Normal(name) => {
                resolved.push(name);
                let meta = fs::symlink_metadata(&resolved)
                    .await
                    .with_context(|| format!("Falha ao acessar {}", resolved.display()))?;
                check_directory(&resolved, &meta)?;
                resolved = fs::canonicalize(&resolved).await?;
                if !resolved.starts_with(base) {
                    bail!("A origem está fora da pasta de trabalho.");
                }
            }
        }
    }
    Ok(resolved)
}

async fn resolve_target(path: &Path) -> Result<PathBuf> {
    let mut normalized = PathBuf::new();
    for part in path.components() {
        match part {
            Component::CurDir => {}
            // Resolver ".." pelo texto ignoraria links no caminho: o chamador ja recusou.
            Component::ParentDir => bail!("Use o caminho completo do destino, sem \"..\"."),
            _ => normalized.push(part.as_os_str()),
        }
    }
    let mut resolved = None;
    for ancestor in normalized.ancestors().filter(|p| p.has_root()) {
        match metadata(ancestor).await {
            Ok(Some(meta)) => {
                check_directory(ancestor, &meta)?;
                if resolved.is_none() {
                    let mut physical = fs::canonicalize(ancestor)
                        .await
                        .with_context(|| format!("Falha ao resolver {}", ancestor.display()))?;
                    let suffix = normalized.strip_prefix(ancestor)?;
                    if !suffix.as_os_str().is_empty() {
                        physical.push(suffix);
                    }
                    resolved = Some(physical);
                }
            }
            Ok(None) => {}
            // Windows pode permitir atravessar um ancestral sem permitir consultar seus atributos.
            Err(error)
                if cfg!(windows)
                    && resolved.is_some()
                    && error.kind() == ErrorKind::PermissionDenied => {}
            Err(error) => {
                return Err(error)
                    .with_context(|| format!("Falha ao acessar {}", ancestor.display()));
            }
        }
    }
    resolved.context("Não foi possível localizar a raiz da pasta de destino.")
}

fn check_directory(path: &Path, meta: &Metadata) -> Result<()> {
    if is_link(meta) || !meta.is_dir() {
        bail!(
            "{} deve ser uma pasta sem links simbólicos no caminho.",
            path.display()
        );
    }
    Ok(())
}

struct StagedFile(PathBuf);

impl Drop for StagedFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

async fn copy_file(
    source: &Path,
    target: &Path,
    modified: Option<std::time::SystemTime>,
) -> Result<()> {
    // Publica por rename para que cancelamento ou falha durante a escrita preserve o arquivo anterior.
    let mut input = fs::File::open(source).await?;
    let mut random = [0; 16];
    getrandom::fill(&mut random)
        .map_err(|error| anyhow::anyhow!("Falha ao gerar nome temporário: {error}"))?;
    let staged = target.with_file_name(format!(".deployer-copy-{}.tmp", hex::encode(random)));
    let file = std::fs::File::create_new(&staged)?;
    let staged = StagedFile(staged);
    let mut output = fs::File::from_std(file);
    tokio::io::copy(&mut input, &mut output).await?;
    output.flush().await?;
    let file = output.into_std().await;
    if let Some(modified) = modified {
        let _ = file.set_times(FileTimes::new().set_modified(modified));
    }
    drop(file);
    std::fs::rename(&staged.0, target)?;
    Ok(())
}

/// Caminho para a interface, sem o prefixo "\\?\" que o canonicalize poe no Windows.
fn display_path(path: &Path) -> String {
    let text = path.display().to_string();
    if let Some(unc) = text.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{unc}")
    } else if let Some(local) = text.strip_prefix(r"\\?\") {
        local.to_owned()
    } else {
        text
    }
}

/// Caminho relativo para o log, sempre com "/" (no Windows o separador seria a barra invertida).
fn shown(rel: &Path) -> String {
    rel.to_string_lossy().replace('\\', "/")
}

#[cfg(test)]
mod tests {
    use super::super::ssh_tests::test_symlink;
    use super::*;
    use crate::infra::{db::Db, events::Events};
    use crate::pipelines::{Action, ActionKind, PipelineInput};
    use crate::runs::runner::Runner;
    use std::collections::HashMap;
    use tempfile::TempDir;
    use tokio::sync::Notify;

    struct Fixture {
        root: TempDir,
        target: PathBuf,
        /// Pasta de dados (banco) separada: o destino nao pode cair nela.
        data: TempDir,
    }

    impl Fixture {
        fn new() -> Self {
            let root = tempfile::tempdir().unwrap();
            let target = root.path().join("public");
            std::fs::create_dir_all(root.path().join("build/assets")).unwrap();
            std::fs::write(root.path().join("build/assets/a.txt"), "um").unwrap();
            Self {
                root,
                target,
                data: tempfile::tempdir().unwrap(),
            }
        }

        fn db(&self) -> Db {
            Db::open(&self.data.path().join("test.sqlite")).unwrap()
        }

        async fn options(
            &self,
            source: &str,
            target: &Path,
            delete: &str,
            ignore: &str,
        ) -> Result<Options> {
            Options::read(
                self.root.path().to_str().unwrap(),
                source,
                target.to_str().unwrap(),
                delete,
                ignore,
                None,
            )
            .await
        }

        async fn sync(&self, delete: &str, ignore: &str) -> Stats {
            let options = self
                .options("build", &self.target, delete, ignore)
                .await
                .unwrap();
            let mut stats = Stats::default();
            options.sync(&mut stats, |_, _| Ok(())).await.unwrap();
            stats
        }
    }

    #[tokio::test]
    async fn copia_rastreada_recusa_link_ancestral_ao_gravar_e_apagar() {
        let f = Fixture::new();
        let options = f.options("build", &f.target, "", "").await.unwrap();
        let mut stats = Stats::default();
        let mut log = |_: &str, _: &str| Ok(());
        let files = options.sync(&mut stats, &mut log).await.unwrap();
        let previous = Options::snapshot(files).await.unwrap();
        let outside = f.root.path().join("outside");
        let link = f.target.join("assets");
        std::fs::rename(&link, &outside).unwrap();
        if !test_symlink(&outside, &link, true) {
            return;
        }

        let source = options.source.join("assets/a.txt");
        std::fs::write(&source, "alterado").unwrap();
        let error = options
            .sync_tracked(previous.clone(), &mut stats, &mut log)
            .await
            .unwrap_err();
        assert!(format!("{error:#}").contains(&*options.target.join("assets").to_string_lossy()));

        std::fs::remove_file(source).unwrap();
        let error = options
            .sync_tracked(previous, &mut stats, &mut log)
            .await
            .unwrap_err();
        assert!(format!("{error:#}").contains(&*options.target.join("assets").to_string_lossy()));
        assert_eq!(
            std::fs::read_to_string(outside.join("a.txt")).unwrap(),
            "um"
        );
    }

    #[tokio::test]
    async fn primeira_copia_rastreada_exclui_do_manifesto_arquivo_com_destino_link() {
        let f = Fixture::new();
        let options = f.options("build", &f.target, "", "").await.unwrap();
        let mut stats = Stats::default();
        let mut log = |_: &str, _: &str| Ok(());
        options.sync(&mut stats, &mut log).await.unwrap();
        let outside = f.root.path().join("outside.txt");
        std::fs::write(&outside, "fora").unwrap();
        std::fs::write(options.source.join("assets/b.txt"), "dois").unwrap();
        let link = options.target.join("assets/b.txt");
        if !test_symlink(&outside, &link, false) {
            return;
        }

        let mut logs = Vec::new();
        let files = options
            .sync(&mut stats, |_, line| {
                logs.push(line.to_owned());
                Ok(())
            })
            .await
            .unwrap();
        let manifest = Options::snapshot(files).await.unwrap();
        assert!(
            logs.iter()
                .any(|line| line == "Link ignorado: assets/b.txt")
        );
        assert_eq!(
            manifest.keys().map(String::as_str).collect::<Vec<_>>(),
            ["assets/a.txt"]
        );

        std::fs::remove_file(&link).unwrap();
        options
            .sync_tracked(manifest, &mut stats, &mut log)
            .await
            .unwrap();
        assert_eq!(std::fs::read_to_string(link).unwrap(), "dois");
        assert_eq!(std::fs::read_to_string(outside).unwrap(), "fora");
    }

    #[tokio::test]
    async fn copia_inicial_preserva_mtime() {
        let f = Fixture::new();
        let stats = f.sync("false", ".git").await;
        let target = f.target.join("assets/a.txt");
        assert_eq!(stats.copied, 1);
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "um");
        assert_eq!(
            std::fs::metadata(target).unwrap().modified().unwrap(),
            std::fs::metadata(f.root.path().join("build/assets/a.txt"))
                .unwrap()
                .modified()
                .unwrap()
        );
    }

    #[tokio::test]
    async fn segunda_copia_transfere_so_alterados() {
        let f = Fixture::new();
        let other = f.root.path().join("build/outro.txt");
        std::fs::write(&other, "um").unwrap();
        f.sync("false", ".git").await;
        // Mesmo tamanho, mtime diferente.
        std::fs::write(&other, "ok").unwrap();
        std::fs::OpenOptions::new()
            .write(true)
            .open(&other)
            .unwrap()
            .set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_600_000_000))
            .unwrap();
        let stats = f.sync("false", ".git").await;
        assert_eq!((stats.copied, stats.equal), (1, 1));
        assert_eq!(
            std::fs::read_to_string(f.target.join("outro.txt")).unwrap(),
            "ok"
        );
    }

    #[tokio::test]
    async fn apaga_removidos_quando_habilitado() {
        let f = Fixture::new();
        f.sync("", ".git").await;
        std::fs::remove_dir_all(f.root.path().join("build/assets")).unwrap();
        assert_eq!(f.sync("", ".git").await.deleted, 0);
        assert_eq!(f.sync("true", ".git").await.deleted, 1);
        assert!(!f.target.join("assets").exists());
    }

    #[tokio::test]
    async fn ignora_na_copia_e_na_exclusao() {
        let f = Fixture::new();
        std::fs::create_dir(f.root.path().join("build/.git")).unwrap();
        std::fs::write(f.root.path().join("build/.git/config"), "privado").unwrap();
        std::fs::create_dir_all(f.target.join("antigo")).unwrap();
        std::fs::write(f.target.join("antigo/keep.log"), "preservar").unwrap();
        std::fs::write(f.target.join("antigo/trash.txt"), "apagar").unwrap();
        let stats = f.sync("true", ".git\n*.log").await;
        assert_eq!((stats.copied, stats.deleted), (1, 1));
        assert!(!f.target.join(".git").exists());
        assert!(f.target.join("antigo/keep.log").is_file());
    }

    #[tokio::test]
    async fn recusa_origem_fora_do_workdir() {
        let f = Fixture::new();
        let error = f
            .options("../outro", &f.target, "", "")
            .await
            .err()
            .unwrap();
        assert!(format!("{error:#}").contains("fora da pasta de trabalho"));
    }

    #[tokio::test]
    async fn recusa_destinos_sobrepostos() {
        let f = Fixture::new();
        for target in ["build/sub", "build", "."] {
            let error = f
                .options("build", &f.root.path().join(target), "", "")
                .await
                .err()
                .unwrap();
            assert!(error.to_string().contains("uma não pode conter a outra"));
        }
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn recusa_destino_sobreposto_com_caixa_e_barras() {
        let f = Fixture::new();
        let target = format!("{}\\BUILD/./nested", f.root.path().to_string_lossy());
        let error = f
            .options("build", Path::new(&target), "", "")
            .await
            .err()
            .unwrap();
        assert!(error.to_string().contains("uma não pode conter a outra"));
    }

    #[tokio::test]
    async fn recusa_destino_com_parent_dir_em_vez_de_resolver_pelo_texto() {
        let f = Fixture::new();
        std::fs::create_dir_all(f.root.path().join("x")).unwrap();
        for target in ["x/../public", "public/.."] {
            let error = f
                .options("build", &f.root.path().join(target), "true", "")
                .await
                .err()
                .unwrap();
            assert!(format!("{error:#}").contains("tem \"..\""), "{error:#}");
        }
        assert!(!f.target.exists());
    }

    #[tokio::test]
    async fn recusa_destino_dentro_da_pasta_de_dados_ou_que_a_contem() {
        let f = Fixture::new();
        let data = std::fs::canonicalize(f.root.path().join("build/assets")).unwrap();
        let outside = tempfile::tempdir().unwrap();
        let data_parent = std::fs::canonicalize(outside.path()).unwrap();
        let protected = data_parent.join("dados");
        std::fs::create_dir(&protected).unwrap();
        async fn read(f: &Fixture, target: &Path, protected: &Path) -> Result<Options> {
            Options::read(
                f.root.path().to_str().unwrap(),
                "build",
                target.to_str().unwrap(),
                "",
                "",
                Some(protected),
            )
            .await
        }
        for target in [
            protected.join("sites"),
            protected.clone(),
            data_parent.clone(),
        ] {
            let error = read(&f, &target, &protected).await.err().unwrap();
            assert!(
                format!("{error:#}").contains("pasta de dados do Deployer"),
                "{}: {error:#}",
                target.display()
            );
        }
        assert!(read(&f, &f.target, &protected).await.is_ok());
        // A origem pode ficar na pasta de dados (repositorios do pipeline), o destino nao.
        assert!(read(&f, &f.target, &data).await.is_ok());
    }

    #[test]
    fn apagar_removidos_recusa_raiz_e_pasta_pessoal() {
        let root = if cfg!(windows) { r"C:\" } else { "/" };
        let error = check_delete_target(Path::new(root)).unwrap_err();
        assert!(error.to_string().contains("raiz da unidade"), "{error}");
        let home = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
            .and_then(|home| std::fs::canonicalize(home).ok());
        if let Some(home) = home {
            assert!(check_delete_target(&home).is_err(), "{}", home.display());
            assert!(check_delete_target(&home.join("site")).is_ok());
        }
    }

    #[tokio::test]
    async fn ignore_como_no_sftp_preserva_pasta_e_arquivo_da_raiz_e_sempre_ignora_git() {
        let f = Fixture::new();
        std::fs::create_dir(f.root.path().join("build/.git")).unwrap();
        std::fs::write(f.root.path().join("build/.git/config"), "privado").unwrap();
        for (rel, content) in [
            ("storage/uploads/foto.jpg", "upload do usuario"),
            ("config.php", "segredo do servidor"),
            ("sub/config.php", "sobra"),
            ("app/storage/cache.txt", "cache"),
        ] {
            let path = f.target.join(rel);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, content).unwrap();
        }
        // Sem ".git" na lista: continua ignorado (antes, qualquer ignore tirava o padrao).
        let stats = f.sync("true", "storage/\n/config.php").await;
        assert_eq!(stats.copied, 1);
        assert!(!f.target.join(".git").exists());
        assert!(f.target.join("storage/uploads/foto.jpg").is_file());
        assert!(f.target.join("config.php").is_file());
        assert!(f.target.join("app/storage/cache.txt").is_file());
        assert!(!f.target.join("sub/config.php").exists());
    }

    #[cfg(windows)]
    #[test]
    fn normaliza_prefixo_verbatim_ao_comparar_caminhos() {
        assert_eq!(
            windows_components(Path::new(r"\\?\C:\work\Build")),
            windows_components(Path::new(r"c:\WORK\BUILD"))
        );
    }

    /// Roda a acao Copy num run novo; devolve o codigo e as linhas do log.
    async fn run_copy(
        runner: &Runner,
        db: &Db,
        pipeline: &crate::pipelines::Pipeline,
        action: &Action,
        env: &HashMap<String, String>,
    ) -> (Option<i32>, Vec<String>) {
        let run_id = db
            .create_run(pipeline, "manual", None, None, None)
            .unwrap()
            .id;
        let log = runner.step_log(run_id, 0, &[]);
        let signal = Notify::new();
        let ctx = ActionCtx {
            runner,
            run_id,
            pipeline,
            action,
            env,
            log: &log,
            signal: &signal,
            integration: None,
        };
        let code = runner.run_connector(&ctx).await.unwrap();
        let lines = db
            .get_logs(run_id, 0, 0)
            .unwrap()
            .into_iter()
            .map(|line| line.text)
            .collect();
        (code, lines)
    }

    #[test]
    fn caminho_mostrado_sem_prefixo_verbatim() {
        assert_eq!(
            display_path(Path::new(r"\\?\C:\sites\app")),
            r"C:\sites\app"
        );
        assert_eq!(
            display_path(Path::new(r"\\?\UNC\srv\share\app")),
            r"\\srv\share\app"
        );
        assert_eq!(display_path(Path::new("/var/www")), "/var/www");
    }

    #[tokio::test]
    async fn copia_rastreada_so_copia_o_que_mudou_e_apaga_removidos() {
        let f = Fixture::new();
        let build = f.root.path().join("build");
        std::fs::write(build.join("b.txt"), "b").unwrap();
        std::fs::create_dir_all(build.join("velha")).unwrap();
        std::fs::write(build.join("velha/x.txt"), "x").unwrap();
        let db = f.db();
        let pipeline = db
            .create_pipeline(&PipelineInput {
                project_id: 1,
                name: "Site".into(),
                branch: "main".into(),
                workdir: f.root.path().to_str().unwrap().into(),
                actions: vec![Action::default()],
                ..Default::default()
            })
            .unwrap();
        let runner = Runner::new(db.clone(), Events::new());
        let action = Action {
            name: "Copia".into(),
            kind: ActionKind::Copy,
            params: [
                (COPY_SOURCE.into(), "build".into()),
                (COPY_TARGET.into(), f.target.to_str().unwrap().into()),
                (COPY_CHANGED_ONLY.into(), "true".into()),
            ]
            .into(),
            ..Default::default()
        };
        let has = |lines: &[String], needle: &str| lines.iter().any(|l| l.contains(needle));

        let (code, lines) = run_copy(&runner, &db, &pipeline, &action, &HashMap::new()).await;
        assert_eq!(code, Some(0), "{lines:?}");
        assert!(has(&lines, "Primeira cópia para este destino"), "{lines:?}");
        assert_eq!(
            std::fs::read_to_string(f.target.join("velha/x.txt")).unwrap(),
            "x"
        );

        // Arquivo posto no destino a mao: a copia rastreada nao lista o destino e nao mexe nele.
        std::fs::write(f.target.join("manual.txt"), "m").unwrap();
        std::fs::write(build.join("b.txt"), "bb").unwrap();
        std::fs::remove_dir_all(build.join("velha")).unwrap();
        let (code, lines) = run_copy(&runner, &db, &pipeline, &action, &HashMap::new()).await;
        assert_eq!(code, Some(0), "{lines:?}");
        assert!(
            has(
                &lines,
                "Copiando só o que mudou desde a última cópia (há pouco, execução #1)"
            ),
            "{lines:?}"
        );
        assert!(has(&lines, "Copiado: b.txt"));
        assert!(!has(&lines, "Copiado: assets/a.txt"));
        assert!(has(&lines, "Apagado: velha/x.txt"));
        assert!(has(&lines, "1 copiados, 1 apagados, 1 iguais"), "{lines:?}");
        assert_eq!(
            std::fs::read_to_string(f.target.join("b.txt")).unwrap(),
            "bb"
        );
        assert!(!f.target.join("velha").exists());
        assert!(f.target.join("manual.txt").is_file());
        let targets = db.list_targets(pipeline.id).unwrap();
        assert_eq!(targets.len(), 1);
        assert_eq!(targets[0].kind, "copy");
        assert_eq!(targets[0].files, 2);
    }

    #[tokio::test]
    async fn variavel_vazia_ou_inexistente_e_pasta_de_dados_falham_antes_de_copiar() {
        let f = Fixture::new();
        let pipeline_of = |db: &Db| {
            db.create_pipeline(&PipelineInput {
                project_id: 1,
                name: "Site".into(),
                branch: "main".into(),
                workdir: f.root.path().to_str().unwrap().into(),
                actions: vec![Action::default()],
                ..Default::default()
            })
            .unwrap()
        };
        let action = |source: &str, target: &str| Action {
            kind: ActionKind::Copy,
            params: [
                (COPY_SOURCE.into(), source.into()),
                (COPY_TARGET.into(), target.into()),
                (COPY_DELETE_REMOVED.into(), "true".into()),
            ]
            .into(),
            ..Default::default()
        };
        let db = f.db();
        let pipeline = pipeline_of(&db);
        let runner = Runner::new(db.clone(), Events::new());
        let env = HashMap::from([("VAZIA".to_owned(), String::new())]);
        let target = f.target.to_str().unwrap().to_owned();
        let with_empty = format!("{target}/${{VAZIA}}");
        for (source, target, needle) in [
            (
                "${BUILD}",
                target.as_str(),
                "Em source, a variável ${BUILD}",
            ),
            ("build", "${DESTINO}", "Em target, a variável ${DESTINO}"),
            (
                "build",
                with_empty.as_str(),
                "Em target, a variável ${VAZIA} não existe ou está vazia",
            ),
        ] {
            let (code, lines) =
                run_copy(&runner, &db, &pipeline, &action(source, target), &env).await;
            assert_eq!(code, Some(1), "{lines:?}");
            assert!(lines.iter().any(|l| l.contains(needle)), "{lines:?}");
        }
        assert!(!f.target.exists());

        // Banco na pasta do projeto: o destino dentro dela e recusado.
        let db = Db::open(&f.root.path().join("test.sqlite")).unwrap();
        let pipeline = pipeline_of(&db);
        let runner = Runner::new(db.clone(), Events::new());
        let (code, lines) = run_copy(
            &runner,
            &db,
            &pipeline,
            &action("build", &target),
            &HashMap::new(),
        )
        .await;
        assert_eq!(code, Some(1), "{lines:?}");
        assert!(
            lines
                .iter()
                .any(|l| l.contains("pasta de dados do Deployer")),
            "{lines:?}"
        );
        assert!(!f.target.exists());
    }

    #[tokio::test]
    async fn cancelamento_interrompe_o_conector() {
        let f = Fixture::new();
        let db = f.db();
        let pipeline = db
            .create_pipeline(&PipelineInput {
                project_id: 1,
                name: "Site".into(),
                branch: "main".into(),
                workdir: f.root.path().to_str().unwrap().into(),
                actions: vec![Action::default()],
                ..Default::default()
            })
            .unwrap();
        let run_id = db
            .create_run(&pipeline, "manual", None, None, None)
            .unwrap()
            .id;
        let runner = Runner::new(db, Events::new());
        let action = Action {
            kind: ActionKind::Copy,
            params: [
                (COPY_SOURCE.into(), "build".into()),
                (COPY_TARGET.into(), f.target.to_str().unwrap().into()),
            ]
            .into(),
            ..Default::default()
        };
        let log = runner.step_log(run_id, 0, &[]);
        let signal = Notify::new();
        signal.notify_one();
        let ctx = ActionCtx {
            runner: &runner,
            run_id,
            pipeline: &pipeline,
            action: &action,
            env: &HashMap::new(),
            log: &log,
            signal: &signal,
            integration: None,
        };
        assert_eq!(runner.run_connector(&ctx).await.unwrap(), None);
        assert!(!f.target.exists());
    }
}
