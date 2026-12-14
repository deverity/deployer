//! Envio de arquivos para servidor remoto: o que SFTP (sftp.rs) e FTP compartilham.
//!
//! params (todos aceitam ${VAR}; em source e target, variavel inexistente ou vazia falha o passo):
//! - source: pasta local, relativa ao workdir do pipeline (padrao "." so quando o campo esta
//!   vazio de fato).
//! - target: pasta remota (obrigatoria, sem componente ".."). Pastas que faltam sao criadas.
//! - changed_only ("true" padrao): como o Buddy, cada destino guarda o que ja recebeu
//!   (runs/targets.rs). So sobem os arquivos novos ou alterados desde o ultimo envio com sucesso;
//!   os que sairam da origem sao apagados no servidor (e as pastas que ficaram vazias). Nao
//!   depende de git: vale tambem para arquivos gerados no build. Sem registro (primeiro envio,
//!   destino/origem/servidor trocados ou "Enviar tudo na proxima") = envio completo.
//! - delete_removed ("true"; padrao false; so no envio completo): apaga no servidor os arquivos sob
//!   `target` que nao existem mais em `source` (os ignorados ficam). Recusado com destino na raiz
//!   ("/", ".", "C:") ou na pasta pessoal ("~").
//! - ignore: globs (um por linha, relativos a `source`, `#` comenta). Sem "/" casa em qualquer
//!   nivel (ex.: "*.log"); "/x" so na raiz; "pasta/" ou "pasta" ignora tudo dentro. `.git` sempre.
//!
//! Log: "+ caminho" enviado, "- caminho" apagado e o resumo "N enviados, N apagados, N ignorados
//! em X s". Falha num arquivo = Some(1) com o caminho. Tempo limite e cancelamento como em ssh.rs.
//! Caminho relativo com "\" ou ".." (ex.: arquivo "..\..\web.config" criado no Linux) falha o
//! passo antes de enviar qualquer coisa (`check_rel`).
//! O planejamento (o que enviar e apagar) e comum; cada protocolo decide como publicar
//! o arquivo. O SFTP sempre usa um temporario .deployer-<hex>.tmp e rename; no FTP,
//! o temporario e opcional.

use super::ssh::{self, Stop};
use super::{ActionCtx, Integration, StepLog};
use crate::runs::{changeset, targets};
use anyhow::Result;
use globset::{GlobBuilder, GlobSet, GlobSetBuilder};
use std::collections::{BTreeSet, HashSet};
use std::future::Future;
use std::path::{Path, PathBuf};
use tokio::time::Instant;

/// Tamanho dos blocos lidos do disco e enviados.
pub(super) const CHUNK: usize = 64 * 1024;

/// Parametros comuns do envio (ja expandidos e validados).
pub(super) struct Options {
    /// Pasta local de origem (ja juntada ao workdir do pipeline).
    pub(super) source: PathBuf,
    /// Pasta remota sem "/" no final (exceto a raiz "/").
    pub(super) target: String,
    pub(super) changed_only: bool,
    pub(super) delete_removed: bool,
    pub(super) ignore: Ignore,
}

impl Options {
    pub(super) fn read(ctx: &ActionCtx<'_>) -> Result<Options, String> {
        // Origem e destino nao aceitam ${VAR} inexistente ou vazia: "${BUILD}" vazio viraria a
        // pasta de trabalho inteira (e o .env junto) e o destino perderia a subpasta.
        let source = ctx.param_required("source")?;
        let source = match source.trim() {
            "" => ".",
            source => source,
        };
        let source = resolve_source(Path::new(&ctx.pipeline.workdir), source)?;
        let target = normalize_target(&ctx.param_required("target")?)?;
        let delete_removed = flag(&ctx.param("delete_removed"), false, "delete_removed")?;
        if delete_removed {
            check_delete_target(&target)?;
        }
        Ok(Options {
            source,
            target,
            changed_only: flag(&ctx.param("changed_only"), true, "changed_only")?,
            delete_removed,
            ignore: Ignore::new(&ctx.param("ignore"))?,
        })
    }

    pub(super) fn remote(&self, rel: &str) -> String {
        join_remote(&self.target, rel)
    }
}

/// Pasta remota com "/" (sem "/" no fim, exceto a raiz). Recusa vazio e componente "..": o
/// destino ja expandido nao pode subir de pasta.
pub(super) fn normalize_target(target: &str) -> Result<String, String> {
    let target = target.trim().replace('\\', "/");
    if target.is_empty() {
        return Err("Informe a pasta de destino no servidor (target).".into());
    }
    if target.split('/').any(|part| part == "..") {
        return Err(format!(
            "Recusado: o destino {target} tem \"..\" (subir de pasta); use o caminho completo da pasta."
        ));
    }
    Ok(match target.trim_end_matches('/') {
        "" => "/".to_owned(),
        trimmed => trimmed.to_owned(),
    })
}

/// `delete_removed` apagaria tudo o que nao esta na origem: nunca na raiz ("/", ".", "C:"),
/// nem na pasta pessoal do usuario remoto ("~", ou "." que e a pasta inicial no SFTP/FTP).
pub(super) fn check_delete_target(target: &str) -> Result<(), String> {
    let parts: Vec<&str> = target
        .split('/')
        .filter(|part| !part.is_empty() && *part != ".")
        .collect();
    let drive = |part: &str| {
        let bytes = part.as_bytes();
        bytes.len() == 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':'
    };
    let dangerous = match parts.as_slice() {
        [] => true,
        [only] => *only == "~" || drive(only),
        _ => false,
    };
    if dangerous {
        return Err(format!(
            "Recusado: \"Apagar no destino o que não existe na origem\" com o destino {target} \
             apagaria a raiz ou a pasta pessoal do usuário no servidor. Use a pasta do site (ex.: /var/www/app)."
        ));
    }
    Ok(())
}

/// Caminho relativo enviado ou apagado no servidor: "/" como separador, sem "\" (separador no
/// Windows: IIS FTP e OpenSSH para Windows sairiam do destino com "..\..\web.config") e sem
/// componente "..", "." ou vazio.
pub(super) fn check_rel(rel: &str) -> Result<(), String> {
    if rel.contains('\\') || rel.split('/').any(|part| matches!(part, "" | "." | "..")) {
        return Err(format!(
            "Recusado: o caminho {rel:?} tem \"\\\" ou \"..\" e poderia sair da pasta de destino \
             (num servidor Windows a barra invertida separa pastas). Renomeie o arquivo ou ponha-o \
             em ignore."
        ));
    }
    Ok(())
}

pub(super) fn resolve_source(workdir: &Path, source: &str) -> Result<PathBuf, String> {
    let current_dir;
    let workdir = if workdir.as_os_str().is_empty() {
        current_dir = std::env::current_dir()
            .map_err(|error| format!("Falha ao obter a pasta atual: {error}"))?;
        current_dir.as_path()
    } else {
        workdir
    };
    let root = std::fs::canonicalize(workdir).map_err(|error| {
        format!(
            "Falha ao resolver a pasta de trabalho {}: {error}",
            workdir.display()
        )
    })?;
    let requested = workdir.join(source);
    let resolved = std::fs::canonicalize(&requested).map_err(|error| {
        format!(
            "Falha ao resolver a origem {}: {error}",
            requested.display()
        )
    })?;
    if !resolved.starts_with(&root) {
        return Err(format!(
            "Recusado: a origem {} está fora da pasta de trabalho do pipeline",
            requested.display()
        ));
    }
    if !resolved.is_dir() {
        return Err(format!("A origem {} não é uma pasta", requested.display()));
    }
    Ok(resolved)
}

pub(super) fn flag(value: &str, default: bool, name: &str) -> Result<bool, String> {
    match value.trim().to_ascii_lowercase().as_str() {
        "" => Ok(default),
        "true" | "1" | "sim" | "yes" | "on" => Ok(true),
        "false" | "0" | "nao" | "no" | "off" => Ok(false),
        other => Err(format!(
            "Valor invalido em {name}: {other} (use true ou false)."
        )),
    }
}

pub(super) fn mode(value: &str, name: &str) -> Result<Option<u32>, String> {
    let value = value.trim();
    if value.is_empty() {
        return Ok(None);
    }
    match u32::from_str_radix(value, 8) {
        Ok(mode) if mode <= 0o7777 => Ok(Some(mode)),
        _ => Err(format!(
            "Permissao invalida em {name}: {value} (use octal, ex.: 644 ou 755)."
        )),
    }
}

pub(super) fn join_remote(base: &str, rel: &str) -> String {
    match (base, rel) {
        (base, "") => base.to_owned(),
        ("/", rel) => format!("/{rel}"),
        (base, rel) => format!("{base}/{rel}"),
    }
}

/// Pasta pai de um caminho remoto (None na raiz ou num nome simples).
pub(super) fn remote_parent(path: &str) -> Option<&str> {
    match path.rfind('/') {
        Some(0) if path == "/" => None,
        Some(0) => Some("/"),
        Some(index) => Some(&path[..index]),
        None => None,
    }
}

/// Globs de `ignore` (relativos a source, com "/").
#[derive(Clone)]
pub(super) struct Ignore(GlobSet);

impl Ignore {
    pub(super) fn new(lines: &str) -> Result<Ignore, String> {
        let mut builder = GlobSetBuilder::new();
        for raw in lines.lines() {
            let line = raw.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let line = line.replace('\\', "/");
            let anchored = line.starts_with('/');
            let pattern = line.trim_matches('/');
            if pattern.is_empty() {
                continue;
            }
            let mut patterns = vec![pattern.to_owned(), format!("{pattern}/**")];
            if !anchored && !pattern.contains('/') {
                patterns.push(format!("**/{pattern}"));
                patterns.push(format!("**/{pattern}/**"));
            }
            for pattern in patterns {
                let glob = GlobBuilder::new(&pattern)
                    .literal_separator(true)
                    .build()
                    .map_err(|error| format!("Padrao invalido em ignore ({line}): {error}"))?;
                builder.add(glob);
            }
        }
        builder
            .build()
            .map(Ignore)
            .map_err(|error| format!("Padroes invalidos em ignore: {error}"))
    }

    pub(super) fn matches(&self, rel: &str) -> bool {
        rel.split('/').any(|part| part == ".git") || self.0.is_match(rel)
    }
}

pub(super) fn remote_ancestors(path: &str) -> Vec<&str> {
    let mut paths = Vec::new();
    let mut current = Some(path);
    while let Some(path) = current {
        if path.is_empty() || path == "/" || path == "." {
            break;
        }
        paths.push(path);
        current = remote_parent(path);
    }
    paths.reverse();
    paths
}

/// Destino do envio no registro (deploy_targets): tipo, chave e rotulo.
pub(super) struct Destination {
    pub(super) kind: &'static str,
    pub(super) key: String,
    pub(super) label: String,
}

impl Destination {
    /// O endpoint identifica o servidor; cada protocolo monta o seu.
    pub(super) fn new(
        kind: &'static str,
        integration: &Integration,
        endpoint: serde_json::Value,
        options: &Options,
    ) -> Destination {
        let key = format!(
            "{kind}|{}",
            serde_json::json!([
                integration.id,
                endpoint,
                options.source.to_string_lossy(),
                options.target
            ])
        );
        Destination {
            kind,
            key,
            label: format!("{}:{}", integration.name, options.target),
        }
    }
}

/// Arquivos e pastas sob target (relativos, com "/"), sem .git e sem os ignorados.
pub(super) struct Listing {
    pub(super) files: Vec<String>,
    pub(super) dirs: Vec<String>,
    /// Links remotos encontrados (nunca seguidos nem apagados).
    pub(super) kept: usize,
}

/// Lado remoto do envio (um por protocolo). Erros sao textos prontos para o log.
pub(super) trait RemoteDir: Send {
    /// Cria a pasta remota (caminho completo) e as que faltam acima dela.
    fn ensure_dir(&mut self, dir: &str) -> impl Future<Output = Result<(), String>> + Send;
    /// Envia o arquivo local para rel (relativo a target). Enquanto houver um temporario
    /// no servidor, pending guarda seu caminho para o chamador tentar limpa-lo na parada.
    fn upload(
        &mut self,
        rel: &str,
        local: &Path,
        pending: &mut Option<String>,
    ) -> impl Future<Output = Result<(), String>> + Send;
    /// Apaga um arquivo (rel); Ok(false) se ele ja nao existia.
    fn delete(&mut self, rel: &str) -> impl Future<Output = Result<bool, String>> + Send;
    /// Arvore remota sob target (para delete_removed no envio completo).
    fn list(&mut self) -> impl Future<Output = Result<Listing, String>> + Send;
    /// Remove a pasta rel se estiver vazia; false se nao conseguiu.
    fn remove_dir(&mut self, rel: &str) -> impl Future<Output = bool> + Send;
}

/// O que enviar e apagar (caminhos relativos a source/target, com "/").
#[derive(Default)]
pub(super) struct Plan {
    uploads: Vec<String>,
    deletes: Vec<String>,
    ignored: usize,
    /// Envio completo com delete_removed: arvore local para comparar com o servidor.
    mirror: Option<LocalTree>,
    /// Pastas da origem (sem mirror): pastas que ficaram vazias no servidor depois dos apagados
    /// e nao existem mais na origem sao removidas.
    local_dirs: HashSet<String>,
    /// Registro do destino a gravar se o envio terminar com sucesso.
    kind: &'static str,
    key: String,
    label: String,
    next: targets::Manifest,
}

#[derive(Default)]
struct LocalTree {
    files: BTreeSet<String>,
    dirs: HashSet<String>,
    ignored: usize,
    outside_links: Vec<String>,
}

/// Monta o plano (le changeset/arvore local) respeitando cancelamento e tempo limite.
pub(super) async fn guard_plan(
    ctx: &ActionCtx<'_>,
    deadline: Option<Instant>,
    options: &Options,
    dest: &Destination,
    stats: &mut Stats,
) -> Result<Result<Option<Plan>, Stop>> {
    match ssh::guard(ctx, deadline, plan(ctx, options, dest)).await {
        Err(stop) => Ok(Err(stop)),
        Ok(planned) => {
            let planned = planned?;
            if let Some(plan) = &planned {
                stats.ignored += plan.ignored;
            }
            Ok(Ok(planned))
        }
    }
}

/// Monta o plano: arvore local comparada com o registro do destino (o que ja foi enviado).
/// Sem registro (primeiro envio, destino novo ou "Enviar tudo na proxima") ou com
/// changed_only=false, envia tudo. O registro novo vai em `plan.next`.
async fn plan(ctx: &ActionCtx<'_>, options: &Options, dest: &Destination) -> Result<Option<Plan>> {
    let source = options.source.clone();
    let ignore = options.ignore.clone();
    let tree = match tokio::task::spawn_blocking(move || walk(&source, &ignore)).await? {
        Ok(tree) => tree,
        Err(message) => {
            ctx.log.write("err", &message)?;
            return Ok(None);
        }
    };
    for rel in &tree.outside_links {
        log_outside_link(ctx, rel)?;
    }

    let previous = if options.changed_only {
        match ctx.runner.db.get_target(ctx.pipeline.id, &dest.key)? {
            Some((target, manifest)) => {
                ctx.log.write(
                    "sys",
                    &format!(
                        "Enviando só o que mudou desde o último envio ({})",
                        targets::describe(&target)
                    ),
                )?;
                Some(manifest)
            }
            None => {
                ctx.log.write(
                    "sys",
                    "Primeiro envio para este destino: enviando todos os arquivos",
                )?;
                None
            }
        }
    } else {
        ctx.log
            .write("sys", "Enviando todos os arquivos da origem")?;
        None
    };
    let incremental = previous.is_some();

    let files: Vec<(String, PathBuf)> = tree
        .files
        .iter()
        .map(|rel| (rel.clone(), options.source.join(rel)))
        .collect();
    let source = options.source.clone();
    let ignore = options.ignore.clone();
    let compared = tokio::task::spawn_blocking(move || {
        targets::compare(&files, previous.as_ref(), |rel| {
            // Ignorados e o que ainda existe na origem (ex.: virou pasta) nao sao apagados.
            !ignore.matches(rel)
                && matches!(
                    std::fs::symlink_metadata(source.join(rel)),
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound
                )
        })
    })
    .await?;
    let compared = match compared {
        Ok(compared) => compared,
        Err(error) => {
            ctx.log
                .write("err", &format!("Falha ao ler a origem: {error}"))?;
            return Ok(None);
        }
    };
    if incremental && compared.unchanged > 0 {
        ctx.log.write(
            "sys",
            &format!(
                "{} arquivo(s) iguais ao último envio (não reenviados)",
                compared.unchanged
            ),
        )?;
    }
    let mut plan = Plan {
        uploads: compared.changed,
        deletes: compared.removed,
        ignored: tree.ignored,
        next: compared.next,
        kind: dest.kind,
        key: dest.key.clone(),
        label: dest.label.clone(),
        ..Plan::default()
    };
    if options.delete_removed && !incremental {
        plan.mirror = Some(tree);
    } else {
        plan.local_dirs = tree.dirs;
    }
    Ok(Some(plan))
}

/// Grava o registro do destino depois de um envio com sucesso.
pub(super) async fn save_target(ctx: &ActionCtx<'_>, plan: &Plan) -> Result<()> {
    let commit = changeset::head(Path::new(&ctx.pipeline.workdir)).await;
    ctx.runner.db.save_target(&targets::TargetRecord {
        pipeline_id: ctx.pipeline.id,
        key: &plan.key,
        kind: plan.kind,
        action_name: &ctx.action.name,
        target: &plan.label,
        commit_sha: commit.as_deref(),
        run_id: ctx.run_id,
        manifest: &plan.next,
    })
}

enum LocalEntry {
    File(PathBuf),
    Dir(PathBuf),
    Outside,
    Ignored,
}

fn log_outside_link(ctx: &ActionCtx<'_>, rel: &str) -> Result<()> {
    ctx.log.write(
        "sys",
        &format!("ignorado (link para fora da origem): {rel}"),
    )
}

/// Verifica cada pasta do caminho para o incremental tambem nao seguir links de pasta.
fn local_entry(source: &Path, rel: &Path) -> LocalEntry {
    let mut path = source.to_path_buf();
    let mut components = rel.components().peekable();
    while let Some(component) = components.next() {
        let std::path::Component::Normal(name) = component else {
            return LocalEntry::Ignored;
        };
        path.push(name);
        let Ok(meta) = std::fs::symlink_metadata(&path) else {
            return LocalEntry::Ignored;
        };
        if meta.is_symlink() || components.peek().is_none() {
            let Ok(real) = std::fs::canonicalize(&path) else {
                return LocalEntry::Ignored;
            };
            if !real.starts_with(source) {
                return LocalEntry::Outside;
            }
            if components.peek().is_some() {
                return LocalEntry::Ignored;
            }
            if meta.is_dir() && !meta.is_symlink() {
                return LocalEntry::Dir(real);
            }
            if std::fs::symlink_metadata(&real).is_ok_and(|meta| meta.is_file()) {
                return LocalEntry::File(real);
            }
            return LocalEntry::Ignored;
        }
        if !meta.is_dir() {
            return LocalEntry::Ignored;
        }
    }
    LocalEntry::Ignored
}

/// Arvore local de `source` (sem .git e sem os ignorados; pasta ignorada conta 1).
fn walk(source: &Path, ignore: &Ignore) -> Result<LocalTree, String> {
    let mut tree = LocalTree::default();
    let mut visited = HashSet::from([source.to_path_buf()]);
    let mut stack = vec![String::new()];
    while let Some(rel_dir) = stack.pop() {
        let dir = source.join(&rel_dir);
        let entries = std::fs::read_dir(&dir)
            .map_err(|error| format!("Falha ao ler a pasta {}: {error}", dir.display()))?;
        for entry in entries {
            let entry = entry
                .map_err(|error| format!("Falha ao ler a pasta {}: {error}", dir.display()))?;
            let name = entry.file_name();
            let Some(name) = name.to_str() else {
                return Err(format!(
                    "Nome de arquivo invalido (nao e UTF-8) em {}",
                    dir.display()
                ));
            };
            if name == ".git" {
                continue;
            }
            let rel = if rel_dir.is_empty() {
                name.to_owned()
            } else {
                format!("{rel_dir}/{name}")
            };
            if ignore.matches(&rel) {
                tree.ignored += 1;
                continue;
            }
            match local_entry(source, Path::new(&rel)) {
                LocalEntry::Dir(real) if visited.insert(real.clone()) => {
                    tree.dirs.insert(rel.clone());
                    stack.push(rel);
                }
                LocalEntry::File(_) => {
                    tree.files.insert(rel);
                }
                LocalEntry::Outside => {
                    tree.outside_links.push(rel);
                    tree.ignored += 1;
                }
                LocalEntry::Dir(_) | LocalEntry::Ignored => tree.ignored += 1,
            }
        }
    }
    Ok(tree)
}

#[derive(Default)]
pub(super) struct Stats {
    sent: usize,
    deleted: usize,
    ignored: usize,
}

impl Stats {
    pub(super) fn summary(&self, log: &StepLog<'_>, started: Instant) -> Result<()> {
        let seconds = format!("{:.1}", started.elapsed().as_secs_f64()).replace('.', ",");
        log.write(
            "sys",
            &format!(
                "{} enviados, {} apagados, {} ignorados em {seconds} s",
                self.sent, self.deleted, self.ignored
            ),
        )
    }
}

/// Envia e apaga conforme o plano. Some(1) = falhou num arquivo (caminho no log).
pub(super) async fn run_plan(
    ctx: &ActionCtx<'_>,
    options: &Options,
    remote: &mut impl RemoteDir,
    plan: &Plan,
    stats: &mut Stats,
    pending: &mut Option<String>,
) -> Result<Option<i32>> {
    if plan.uploads.is_empty() && plan.deletes.is_empty() && plan.mirror.is_none() {
        ctx.log.write("sys", "Nenhum arquivo para enviar")?;
        return Ok(Some(0));
    }
    // Confere todos os caminhos antes de mexer no servidor: nada e enviado pela metade.
    for rel in plan.uploads.iter().chain(&plan.deletes) {
        if let Err(message) = check_rel(rel) {
            ctx.log.write("err", &message)?;
            return Ok(Some(1));
        }
    }
    let target = options.target.clone();
    if let Err(message) = remote.ensure_dir(&target).await {
        ctx.log.write("err", &message)?;
        return Ok(Some(1));
    }
    for rel in &plan.uploads {
        let local = match local_entry(&options.source, Path::new(rel)) {
            LocalEntry::File(local) => local,
            LocalEntry::Outside => {
                log_outside_link(ctx, rel)?;
                stats.ignored += 1;
                continue;
            }
            _ => {
                ctx.log
                    .write("err", &format!("Arquivo da origem indisponivel: {rel}"))?;
                return Ok(Some(1));
            }
        };
        if let Err(message) = remote.upload(rel, &local, pending).await {
            ctx.log
                .write("err", &format!("Falha em {rel}: {message}"))?;
            return Ok(Some(1));
        }
        ctx.log.write("out", &format!("+ {rel}"))?;
        stats.sent += 1;
        tokio::task::consume_budget().await;
    }
    for rel in &plan.deletes {
        match remote.delete(rel).await {
            Ok(true) => {
                ctx.log.write("out", &format!("- {rel}"))?;
                stats.deleted += 1;
            }
            Ok(false) => {
                ctx.log
                    .write("sys", &format!("- {rel} (ja nao existia no servidor)"))?;
            }
            Err(message) => {
                ctx.log
                    .write("err", &format!("Falha em {rel}: {message}"))?;
                return Ok(Some(1));
            }
        }
    }
    // Pastas que sairam da origem junto com os arquivos apagados: das mais fundas para cima; se
    // sobrou algo no servidor (ex.: arquivo que nunca foi enviado), a pasta fica.
    if plan.mirror.is_none() {
        for rel in targets::emptied_dirs(&plan.deletes, &plan.local_dirs) {
            if remote.remove_dir(rel).await {
                ctx.log.write("out", &format!("- {rel}/"))?;
            }
        }
    }
    if let Some(local) = &plan.mirror {
        let Listing {
            files,
            mut dirs,
            kept,
        } = match remote.list().await {
            Ok(listed) => listed,
            Err(message) => {
                ctx.log.write("err", &message)?;
                return Ok(Some(1));
            }
        };
        if kept > 0 {
            ctx.log
                .write("sys", &format!("{kept} link(s) remoto(s) mantido(s)"))?;
        }
        for rel in files.iter().filter(|rel| !local.files.contains(*rel)) {
            if check_rel(rel).is_err() {
                ctx.log
                    .write("sys", &format!("mantido (nome com \\ ou ..): {rel}"))?;
                continue;
            }
            match remote.delete(rel).await {
                Ok(removed) => {
                    if removed {
                        ctx.log.write("out", &format!("- {rel}"))?;
                        stats.deleted += 1;
                    }
                }
                Err(message) => {
                    ctx.log
                        .write("err", &format!("Falha em {rel}: {message}"))?;
                    return Ok(Some(1));
                }
            }
        }
        // Pastas que nao existem mais na origem: das mais fundas para cima; se sobrou algo
        // (ex.: arquivo ignorado), a pasta fica.
        dirs.retain(|rel| !local.dirs.contains(rel) && check_rel(rel).is_ok());
        dirs.sort_by_key(|rel| std::cmp::Reverse(rel.matches('/').count()));
        for rel in dirs {
            if remote.remove_dir(&rel).await {
                ctx.log.write("out", &format!("- {rel}/"))?;
                stats.deleted += 1;
            }
        }
    }
    Ok(Some(0))
}

/// Fecha a acao: resumo, registro do destino no sucesso e codigo final.
pub(super) async fn finish(
    ctx: &ActionCtx<'_>,
    result: Result<Result<Option<i32>>, Stop>,
    stats: &Stats,
    started: Instant,
    plan: &Plan,
) -> Result<Option<i32>> {
    match result {
        Err(Stop::Cancelled) => Ok(None),
        Err(stop) => {
            stats.summary(ctx.log, started)?;
            ssh::stopped(ctx, stop)
        }
        Ok(result) => {
            let code = result?;
            stats.summary(ctx.log, started)?;
            if code == Some(0) {
                save_target(ctx, plan).await?;
            }
            Ok(code)
        }
    }
}

/// Nome temporario na mesma pasta de remote: "<pasta>/.deployer-<32 hex>.tmp".
pub(super) fn temp_name(remote: &str) -> Result<String, String> {
    let mut nonce = [0; 16];
    getrandom::fill(&mut nonce)
        .map_err(|error| format!("Falha ao gerar nome temporário para {remote}: {error}"))?;
    let prefix = remote.rfind('/').map_or("", |index| &remote[..=index]);
    Ok(format!("{prefix}.deployer-{}.tmp", hex::encode(nonce)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::infra::{db::Db, events::Events};
    use crate::integrations::IntegrationKind;
    use crate::pipelines::{Action, PipelineInput};
    use crate::runs::runner::Runner;
    use tokio::sync::Notify;

    #[test]
    fn resolve_source_usa_pasta_atual_quando_workdir_vazio() {
        let current_dir = std::env::current_dir().unwrap().canonicalize().unwrap();
        assert_eq!(resolve_source(Path::new(""), ".").unwrap(), current_dir);
    }

    #[test]
    fn ignore_casa_como_o_gitignore() {
        let ignore =
            Ignore::new("# comentario\n*.log\nlogs/\n/config.php\nvendor/**\r\nsrc/*.tmp\n")
                .unwrap();
        for path in [
            "a.log",
            "sub/b.log",
            "logs",
            "logs/x/y.txt",
            "app/logs/z.txt",
            "config.php",
            "vendor/pkg/a.php",
            "src/a.tmp",
            ".git",
            "sub/.git/config",
        ] {
            assert!(ignore.matches(path), "{path}");
        }
        for path in [
            "index.php",
            "sub/config.php",
            "src/sub/a.tmp",
            "catalog.txt",
            "vendorx/a.php",
            ".gitignore",
        ] {
            assert!(!ignore.matches(path), "{path}");
        }
        assert!(Ignore::new("[z-a]").is_err());
    }

    #[test]
    fn opcoes_booleanas_e_octais() {
        assert_eq!(flag("", true, "x"), Ok(true));
        assert_eq!(flag(" FALSE ", true, "x"), Ok(false));
        assert_eq!(flag("sim", false, "x"), Ok(true));
        assert!(flag("talvez", false, "x").is_err());
        assert_eq!(mode("", "x"), Ok(None));
        assert_eq!(mode("644", "x"), Ok(Some(0o644)));
        assert_eq!(mode("0755", "x"), Ok(Some(0o755)));
        assert!(mode("789", "x").is_err());
        assert!(mode("77777", "x").is_err());
    }

    #[test]
    fn caminhos_remotos() {
        assert_eq!(join_remote("/var/www", "a/b.txt"), "/var/www/a/b.txt");
        assert_eq!(join_remote("/", "a.txt"), "/a.txt");
        assert_eq!(join_remote("site", ""), "site");
        assert_eq!(remote_parent("/var/www/a.txt"), Some("/var/www"));
        assert_eq!(remote_parent("/a.txt"), Some("/"));
        assert_eq!(remote_parent("site/a.txt"), Some("site"));
        assert_eq!(remote_parent("site"), None);
    }

    #[test]
    fn destino_sem_parent_dir_e_apagar_removidos_fora_da_raiz() {
        assert_eq!(
            normalize_target(" /var/www/app/ "),
            Ok("/var/www/app".into())
        );
        assert_eq!(
            normalize_target("C:\\sites\\app"),
            Ok("C:/sites/app".into())
        );
        assert_eq!(normalize_target("///"), Ok("/".into()));
        assert!(normalize_target("  ").is_err());
        for target in ["/var/www/../../etc", "..", "site/..", "site\\..\\..\\etc"] {
            let error = normalize_target(target).unwrap_err();
            assert!(error.contains("tem \"..\""), "{target}: {error}");
        }
        assert!(normalize_target("/var/www/..app/a..b").is_ok());

        for target in ["/", ".", "./", "/./", "~", "~/", "C:", "C:/", "/C:"] {
            let target = normalize_target(target).unwrap();
            let error = check_delete_target(&target).unwrap_err();
            assert!(error.contains("apagaria a raiz"), "{target}: {error}");
        }
        for target in ["/var/www/app", "site", "~/app", "C:/sites", "/home/deploy"] {
            assert_eq!(check_delete_target(target), Ok(()), "{target}");
        }
    }

    #[test]
    fn caminho_relativo_sem_barra_invertida_nem_parent_dir() {
        for rel in ["index.php", "a/b.txt", ".env", "..config", "a..b/c"] {
            assert_eq!(check_rel(rel), Ok(()), "{rel}");
        }
        for rel in [
            "..\\..\\web.config",
            "a\\b",
            "../x",
            "a/../b",
            "a//b",
            "./a",
            "a/.",
            "",
        ] {
            assert!(check_rel(rel).is_err(), "{rel}");
        }
    }

    #[test]
    fn envio_recusa_origem_fora_da_pasta_de_trabalho() {
        let temp = tempfile::tempdir().unwrap();
        let workdir = temp.path().join("pipeline");
        let outside = temp.path().join("fora");
        std::fs::create_dir_all(workdir.join("dist")).unwrap();
        std::fs::create_dir(&outside).unwrap();
        for source in ["../fora", outside.to_str().unwrap()] {
            let error = resolve_source(&workdir, source).unwrap_err();
            assert!(error.contains("está fora da pasta de trabalho"), "{error}");
        }
        assert!(resolve_source(&workdir, "dist").is_ok());
    }

    fn servidor() -> Integration {
        Integration {
            id: 7,
            project_id: None,
            kind: IntegrationKind::Ssh,
            name: "Servidor".into(),
            settings: Default::default(),
            secrets: Default::default(),
            created_at: String::new(),
            updated_at: String::new(),
        }
    }

    #[test]
    fn destino_usa_o_tipo_e_o_endpoint() {
        let options = Options {
            source: PathBuf::from("/repo/public"),
            target: "/site".into(),
            changed_only: true,
            delete_removed: false,
            ignore: Ignore::new("").unwrap(),
        };
        let dest = Destination::new(
            "ftp",
            &servidor(),
            serde_json::json!(["srv01", "21", "deploy"]),
            &options,
        );
        assert!(dest.key.starts_with(r#"ftp|[7,["srv01","21","deploy"],"#));
    }

    #[test]
    fn nome_temporario_na_mesma_pasta() {
        let nome = temp_name("/var/www/a.txt").unwrap();
        let nonce = nome
            .strip_prefix("/var/www/.deployer-")
            .unwrap()
            .strip_suffix(".tmp")
            .unwrap();
        assert_eq!(nonce.len(), 32);
        assert!(nonce.bytes().all(|byte| byte.is_ascii_hexdigit()));
        assert!(temp_name("a.txt").unwrap().starts_with(".deployer-"));
        assert_ne!(nome, temp_name("/var/www/a.txt").unwrap());
    }

    enum SegundoUpload<'a> {
        Falhar,
        Cancelar(&'a Notify),
        Concluir,
    }

    struct FakeRemote<'a> {
        chamadas: Vec<String>,
        segundo: SegundoUpload<'a>,
    }

    impl RemoteDir for FakeRemote<'_> {
        async fn ensure_dir(&mut self, dir: &str) -> Result<(), String> {
            self.chamadas.push(format!("mkdir {dir}"));
            Ok(())
        }

        async fn upload(
            &mut self,
            rel: &str,
            _local: &Path,
            pending: &mut Option<String>,
        ) -> Result<(), String> {
            self.chamadas.push(format!("upload {rel}"));
            if rel == "b.txt" {
                match self.segundo {
                    SegundoUpload::Falhar => return Err("disco cheio".into()),
                    SegundoUpload::Cancelar(signal) => {
                        *pending = Some("/site/.deployer-teste.tmp".into());
                        signal.notify_one();
                        std::future::pending::<()>().await;
                    }
                    SegundoUpload::Concluir => {}
                }
            }
            Ok(())
        }

        async fn delete(&mut self, rel: &str) -> Result<bool, String> {
            self.chamadas.push(format!("delete {rel}"));
            Ok(true)
        }

        async fn list(&mut self) -> Result<Listing, String> {
            self.chamadas.push("list".into());
            Ok(Listing {
                files: vec!["velha/x.txt".into()],
                dirs: vec!["velha".into()],
                kept: 1,
            })
        }

        async fn remove_dir(&mut self, rel: &str) -> bool {
            self.chamadas.push(format!("rmdir {rel}"));
            false
        }
    }

    #[tokio::test]
    async fn run_plan_para_no_primeiro_erro_e_nao_grava_registro() {
        let temp = tempfile::tempdir().unwrap();
        let source = temp.path().join("public");
        std::fs::create_dir(&source).unwrap();
        for file in ["a.txt", "b.txt", "c.txt"] {
            std::fs::write(source.join(file), file).unwrap();
        }
        let db = Db::open(&temp.path().join("test.sqlite")).unwrap();
        let action = Action {
            name: "Publicar".into(),
            params: [
                ("source".into(), "public".into()),
                ("target".into(), "/site".into()),
                ("delete_removed".into(), "true".into()),
            ]
            .into(),
            ..Default::default()
        };
        let pipeline = db
            .create_pipeline(&PipelineInput {
                project_id: 1,
                name: "Loja".into(),
                workdir: temp.path().to_str().unwrap().into(),
                actions: vec![action.clone()],
                ..Default::default()
            })
            .unwrap();
        let runner = Runner::new(db.clone(), Events::new());
        let signal = Notify::new();

        for (segundo, expected) in [
            (SegundoUpload::Falhar, Some(1)),
            (SegundoUpload::Cancelar(&signal), None),
            (SegundoUpload::Concluir, Some(0)),
        ] {
            let run_id = db
                .create_run(&pipeline, "manual", None, None, None)
                .unwrap()
                .id;
            let log = runner.step_log(run_id, 0, &[]);
            let ctx = ActionCtx {
                runner: &runner,
                run_id,
                pipeline: &pipeline,
                action: &action,
                env: &Default::default(),
                log: &log,
                signal: &signal,
                integration: None,
            };
            let started = Instant::now();
            let options = Options::read(&ctx).unwrap();
            let dest = Destination::new(
                "ftp",
                &servidor(),
                serde_json::json!(["srv01", 21, "deploy"]),
                &options,
            );
            let mut stats = Stats::default();
            let Ok(Some(plan)) = guard_plan(&ctx, None, &options, &dest, &mut stats)
                .await
                .unwrap()
            else {
                panic!("Falha ao montar o plano");
            };
            let mut remote = FakeRemote {
                chamadas: Vec::new(),
                segundo,
            };
            let mut pending = None;
            let result = ssh::guard(
                &ctx,
                None,
                run_plan(&ctx, &options, &mut remote, &plan, &mut stats, &mut pending),
            )
            .await;
            assert_eq!(
                finish(&ctx, result, &stats, started, &plan).await.unwrap(),
                expected
            );
            let logs = db.get_logs(run_id, 0, 0).unwrap();
            let targets = db.list_targets(pipeline.id).unwrap();
            if expected == Some(0) {
                assert_eq!(
                    remote.chamadas,
                    [
                        "mkdir /site",
                        "upload a.txt",
                        "upload b.txt",
                        "upload c.txt",
                        "list",
                        "delete velha/x.txt",
                        "rmdir velha",
                    ]
                );
                assert_eq!(stats.deleted, 1);
                assert_eq!(targets.len(), 1);
                assert_eq!(targets[0].kind, dest.kind);
                assert_eq!(targets[0].target, dest.label);
            } else {
                assert_eq!(
                    remote.chamadas,
                    ["mkdir /site", "upload a.txt", "upload b.txt"]
                );
                assert!(targets.is_empty());
                if expected.is_none() {
                    assert_eq!(pending.as_deref(), Some("/site/.deployer-teste.tmp"));
                    assert!(!logs.iter().any(|line| line.text.contains(" enviados,")));
                } else {
                    assert!(logs.iter().any(|line| {
                        line.stream == "err" && line.text == "Falha em b.txt: disco cheio"
                    }));
                }
            }
        }
    }
}
