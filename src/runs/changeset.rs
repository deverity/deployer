//! Changeset do run: commits e arquivos alterados entre o ultimo deploy com sucesso e o HEAD atual
//! da pasta do pipeline, calculados com o `git` instalado no servidor.
//!
//! Contrato:
//! - `head` devolve o sha do HEAD, ou None se a pasta nao for um repositorio git (ou nao houver git).
//! - `compute` compara `base..head`. Sem base (primeiro deploy) ou com base que nao existe mais no
//!   repositorio, compara com o pai do HEAD (ou com a arvore vazia, se o HEAD for o primeiro commit).
//! - `diff` devolve o diff de um arquivo do changeset, limitado a `MAX_DIFF_BYTES`.
//! - Nada aqui altera o repositorio: so comandos de leitura (rev-parse, log, diff-tree, cat-file).

use crate::runs::{ChangeCommit, ChangeFile, Changeset};
use anyhow::{Result, bail};
use std::collections::HashMap;
use std::path::Path;
use std::process::Stdio;
use std::time::Duration;
use tokio::io::AsyncReadExt;
use tokio::process::Command;

pub const MAX_DIFF_BYTES: usize = 512 * 1024;
const GIT_TIMEOUT: Duration = Duration::from_secs(30);

fn git_command(dir: &Path, args: &[&str]) -> Command {
    let mut command = Command::new("git");
    command
        .arg("-C")
        .arg(dir)
        .args(["-c", "core.quotepath=false", "--no-pager"])
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_OPTIONAL_LOCKS", "0")
        // Caminhos vem do repositorio: um arquivo chamado ":(top)" ou ":(glob)*" nao pode virar
        // "pathspec magic" e trocar o que o diff mostra.
        .env("GIT_LITERAL_PATHSPECS", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(windows)]
    command.creation_flags(0x08000000);
    command
}

async fn git(dir: &Path, args: &[&str]) -> Result<Vec<u8>> {
    let mut command = git_command(dir, args);
    let output = tokio::time::timeout(GIT_TIMEOUT, command.output()).await??;
    if !output.status.success() {
        bail!(
            "git {}: {}",
            args.first().unwrap_or(&""),
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(output.stdout)
}

async fn git_text(dir: &Path, args: &[&str]) -> Result<String> {
    Ok(String::from_utf8_lossy(&git(dir, args).await?)
        .trim()
        .to_owned())
}

/// Le a saida do git em streaming, parando em `max + 1` bytes (o byte extra mostra que
/// estourou). Ao passar do teto o processo e encerrado, em vez de acumular o diff inteiro.
/// stderr vai para o nulo: nao precisa ser lido e nao pode encher o buffer do processo.
async fn git_capped(dir: &Path, args: &[&str], max: usize) -> Result<(Vec<u8>, bool)> {
    let mut command = git_command(dir, args);
    command.stderr(Stdio::null());
    let mut child = command.spawn()?;
    let mut stdout = child
        .stdout
        .take()
        .ok_or_else(|| anyhow::anyhow!("git sem stdout"))?;

    let read = async {
        let mut out = Vec::with_capacity(max.min(64 * 1024));
        let mut chunk = [0u8; 16 * 1024];
        let mut truncated = false;
        loop {
            let n = stdout.read(&mut chunk).await?;
            if n == 0 {
                break;
            }
            let room = max.saturating_add(1).saturating_sub(out.len());
            if room > 0 {
                out.extend_from_slice(&chunk[..n.min(room)]);
            }
            if out.len() > max {
                truncated = true;
                break;
            }
        }
        if truncated {
            // O resto da saida nao interessa; encerra o git para ele parar de escrever.
            let _ = child.kill().await;
            let _ = child.wait().await;
        } else if !child.wait().await?.success() {
            bail!(
                "git {}: processo terminou com erro",
                args.first().unwrap_or(&"")
            );
        }
        Ok::<_, anyhow::Error>((out, truncated))
    };

    match tokio::time::timeout(GIT_TIMEOUT, read).await {
        Ok(result) => result,
        Err(_) => {
            let _ = child.kill().await;
            let _ = child.wait().await;
            bail!(
                "git {}: tempo limite de {}s excedido",
                args.first().unwrap_or(&""),
                GIT_TIMEOUT.as_secs()
            );
        }
    }
}

async fn commit_exists(dir: &Path, sha: &str) -> bool {
    git(dir, &["cat-file", "-e", &format!("{sha}^{{commit}}")])
        .await
        .is_ok()
}

/// Sha completo do HEAD da pasta, se ela for um repositorio git.
pub async fn head(dir: &Path) -> Option<String> {
    if !dir.is_dir() {
        return None;
    }
    git_text(dir, &["rev-parse", "--verify", "--quiet", "HEAD"])
        .await
        .ok()
        .filter(|sha| !sha.is_empty())
}

/// Assunto do commit (primeira linha da mensagem).
pub async fn subject(dir: &Path, sha: &str) -> Option<String> {
    git_text(dir, &["log", "-1", "--format=%s", sha]).await.ok()
}

/// Base efetiva da comparacao: a do run anterior, se ainda existir; senao o pai do HEAD.
/// Devolve (base, veio_do_run_anterior).
async fn resolve_base(dir: &Path, base: Option<&str>, head: &str) -> (Option<String>, bool) {
    if let Some(base) = base.filter(|base| !base.is_empty())
        && commit_exists(dir, base).await
    {
        return (Some(base.to_owned()), true);
    }
    let parent = git_text(
        dir,
        &["rev-parse", "--verify", "--quiet", &format!("{head}^")],
    )
    .await
    .ok()
    .filter(|sha| !sha.is_empty());
    (parent, false)
}

pub async fn compute(dir: &Path, base: Option<&str>, head: &str) -> Result<Changeset> {
    let (base, from_previous_run) = resolve_base(dir, base, head).await;
    let mut changes = Changeset {
        base: base.clone(),
        head: head.to_owned(),
        from_previous_run,
        ..Changeset::default()
    };
    if base.as_deref() == Some(head) {
        return Ok(changes);
    }

    // Commits: base..head, ou so o HEAD quando ele e o primeiro commit do repositorio.
    let range = match &base {
        Some(base) => format!("{base}..{head}"),
        None => head.to_owned(),
    };
    let max = (Changeset::MAX_COMMITS).to_string();
    let mut log_args = vec![
        "log",
        "--format=%H%x1f%h%x1f%an%x1f%aI%x1f%s%x1e",
        "-n",
        &max,
    ];
    if base.is_none() {
        log_args.extend(["-n", "1"]);
    }
    log_args.push(&range);
    let log = git(dir, &log_args).await?;
    changes.commits = parse_log(&String::from_utf8_lossy(&log));
    changes.total_commits = if base.is_some() {
        git_text(dir, &["rev-list", "--count", &range])
            .await?
            .parse()
            .unwrap_or(changes.commits.len())
    } else {
        changes.commits.len()
    };

    // Arquivos: diff-tree entre as duas arvores (com --root quando nao ha base).
    let trees: Vec<&str> = match &base {
        Some(base) => vec![base, head],
        None => vec!["--root", head],
    };
    let mut names = vec![
        "diff-tree",
        "-r",
        "-z",
        "-M",
        "--no-commit-id",
        "--name-status",
    ];
    names.extend(&trees);
    let mut numstat = vec!["diff-tree", "-r", "-z", "-M", "--no-commit-id", "--numstat"];
    numstat.extend(&trees);
    let (names, numstat) = tokio::try_join!(git(dir, &names), git(dir, &numstat))?;
    let stats = parse_numstat(&String::from_utf8_lossy(&numstat));
    let files = parse_name_status(&String::from_utf8_lossy(&names));

    changes.total_files = files.len();
    for mut file in files {
        match file.status.as_str() {
            "A" => changes.added += 1,
            "D" => changes.deleted += 1,
            _ => changes.changed += 1,
        }
        if let Some(&(additions, deletions)) = stats.get(&file.path) {
            file.additions = additions;
            file.deletions = deletions;
            changes.additions += additions.unwrap_or(0);
            changes.deletions += deletions.unwrap_or(0);
        }
        if changes.files.len() < Changeset::MAX_FILES {
            changes.files.push(file);
        }
    }
    Ok(changes)
}

/// Diff unificado de um arquivo do changeset (texto puro, sem cor). `old_path` cobre renomeados.
pub async fn diff(dir: &Path, changes: &Changeset, file: &ChangeFile) -> Result<String> {
    let mut args = vec![
        "diff-tree",
        "-p",
        "-M",
        "--no-color",
        "--no-ext-diff",
        "--no-commit-id",
    ];
    match &changes.base {
        Some(base) => args.extend([base.as_str(), changes.head.as_str()]),
        None => args.extend(["--root", changes.head.as_str()]),
    }
    args.push("--");
    if let Some(old) = &file.old_path {
        args.push(old);
    }
    args.push(&file.path);
    let (mut out, truncated) = git_capped(dir, &args, MAX_DIFF_BYTES).await?;
    out.truncate(MAX_DIFF_BYTES);
    let mut text = String::from_utf8_lossy(&out).into_owned();
    if truncated {
        text.push_str("\n... diff cortado (maior que 512 KB)\n");
    }
    Ok(text)
}

fn parse_log(raw: &str) -> Vec<ChangeCommit> {
    raw.split('\x1e')
        .filter_map(|record| {
            let mut parts = record.trim_start_matches('\n').split('\x1f');
            let sha = parts.next()?.trim();
            if sha.is_empty() {
                return None;
            }
            Some(ChangeCommit {
                sha: sha.to_owned(),
                short: parts.next()?.to_owned(),
                author: parts.next()?.to_owned(),
                date: parts.next()?.to_owned(),
                subject: parts.next().unwrap_or("").to_owned(),
            })
        })
        .collect()
}

/// Saida de `--name-status -z`: "M\0caminho\0" ou "R087\0antigo\0novo\0".
fn parse_name_status(raw: &str) -> Vec<ChangeFile> {
    let mut tokens = raw.split('\0').filter(|token| !token.is_empty());
    let mut files = Vec::new();
    while let Some(code) = tokens.next() {
        let status = code.chars().next().unwrap_or('M').to_string();
        let (old_path, path) = if status == "R" || status == "C" {
            let (Some(old), Some(new)) = (tokens.next(), tokens.next()) else {
                break;
            };
            (Some(old.to_owned()), new.to_owned())
        } else {
            let Some(path) = tokens.next() else { break };
            (None, path.to_owned())
        };
        files.push(ChangeFile {
            status,
            path,
            old_path,
            additions: None,
            deletions: None,
        });
    }
    files
}

type LineStats = (Option<u64>, Option<u64>);

/// Saida de `--numstat -z`: "a\tr\tcaminho\0" ou, em renomeados, "a\tr\t\0antigo\0novo\0".
/// Binarios vem como "-\t-". Chave = caminho novo.
fn parse_numstat(raw: &str) -> HashMap<String, LineStats> {
    let mut tokens = raw.split('\0');
    let mut stats = HashMap::new();
    while let Some(token) = tokens.next() {
        let mut parts = token.splitn(3, '\t');
        let (Some(added), Some(removed), Some(path)) = (parts.next(), parts.next(), parts.next())
        else {
            continue;
        };
        let path = if path.is_empty() {
            tokens.next();
            match tokens.next() {
                Some(new) => new,
                None => break,
            }
        } else {
            path
        };
        stats.insert(path.to_owned(), (added.parse().ok(), removed.parse().ok()));
    }
    stats
}

/// Variaveis DEPLOYER_* do changeset. Listas cortadas em ~4 KB cada (limite de ambiente no Windows).
pub fn env_vars(changes: &Changeset) -> Vec<(String, String)> {
    let commits = changes
        .commits
        .iter()
        .map(|c| format!("{} {} ({})", c.short, c.subject, c.author));
    let of = |filter: fn(&str) -> bool| {
        changes
            .files
            .iter()
            .filter(move |f| filter(&f.status))
            .map(|f| f.path.clone())
    };
    let all = changes
        .files
        .iter()
        .map(|f| format!("{} {}", f.status, f.path));
    vec![
        ("DEPLOYER_HEAD_COMMIT".into(), changes.head.clone()),
        (
            "DEPLOYER_CHANGELOG".into(),
            capped(commits, changes.total_commits),
        ),
        (
            "DEPLOYER_CHANGED_FILES".into(),
            capped(all, changes.total_files),
        ),
        (
            "DEPLOYER_FILES_ADDED".into(),
            capped(of(|s| s == "A"), changes.added),
        ),
        (
            "DEPLOYER_FILES_CHANGED".into(),
            capped(of(|s| s != "A" && s != "D"), changes.changed),
        ),
        (
            "DEPLOYER_FILES_DELETED".into(),
            capped(of(|s| s == "D"), changes.deleted),
        ),
        (
            "DEPLOYER_STATS_COMMITS".into(),
            changes.total_commits.to_string(),
        ),
        (
            "DEPLOYER_STATS_FILES".into(),
            changes.total_files.to_string(),
        ),
        ("DEPLOYER_STATS_ADDED".into(), changes.added.to_string()),
        ("DEPLOYER_STATS_CHANGED".into(), changes.changed.to_string()),
        ("DEPLOYER_STATS_DELETED".into(), changes.deleted.to_string()),
    ]
}

const MAX_VAR_BYTES: usize = 4000;

/// Junta as linhas ate ~4 KB; o que sobrar vira "... e mais N".
fn capped(lines: impl Iterator<Item = String>, total: usize) -> String {
    let mut out = String::new();
    let mut count = 0;
    for line in lines {
        if out.len() + line.len() + 1 > MAX_VAR_BYTES {
            break;
        }
        if !out.is_empty() {
            out.push('\n');
        }
        out.push_str(&line);
        count += 1;
    }
    if total > count {
        if !out.is_empty() {
            out.push('\n');
        }
        out.push_str(&format!("... e mais {}", total - count));
    }
    out
}

/// Resumo curto para a mensagem padrao do Teams/Telegram.
pub fn summary(changes: &Changeset) -> Vec<String> {
    if changes.total_commits == 0 && changes.total_files == 0 {
        return vec!["Sem mudancas desde o ultimo deploy".into()];
    }
    let plural =
        |n: usize, one: &str, many: &str| format!("{n} {}", if n == 1 { one } else { many });
    let mut lines = vec![format!(
        "Mudancas: {}, {} (+{} ~{} -{})",
        plural(changes.total_commits, "commit", "commits"),
        plural(changes.total_files, "arquivo", "arquivos"),
        changes.added,
        changes.changed,
        changes.deleted
    )];
    const SHOWN: usize = 5;
    for commit in changes.commits.iter().take(SHOWN) {
        lines.push(format!("- {} {}", commit.short, commit.subject));
    }
    if changes.total_commits > SHOWN {
        lines.push(format!("- ... e mais {}", changes.total_commits - SHOWN));
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command as StdCommand;

    fn run(dir: &Path, args: &[&str]) -> String {
        let out = StdCommand::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .output()
            .expect("git");
        assert!(
            out.status.success(),
            "{:?}: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_owned()
    }

    fn run_with_input(dir: &Path, args: &[&str], input: &str) -> String {
        use std::io::Write;
        let mut child = StdCommand::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("git");
        child
            .stdin
            .take()
            .unwrap()
            .write_all(input.as_bytes())
            .unwrap();
        let out = child.wait_with_output().unwrap();
        assert!(
            out.status.success(),
            "{:?}: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_owned()
    }

    fn commit(dir: &Path, message: &str) -> String {
        run(dir, &["add", "-A"]);
        run(dir, &["commit", "-q", "-m", message]);
        run(dir, &["rev-parse", "HEAD"])
    }

    pub(crate) fn repo() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        run(dir.path(), &["init", "-q", "-b", "main"]);
        run(dir.path(), &["config", "user.email", "dev@example.com"]);
        run(dir.path(), &["config", "user.name", "Dev"]);
        run(dir.path(), &["config", "commit.gpgsign", "false"]);
        dir
    }

    #[test]
    fn parsers() {
        let files = parse_name_status("M\0src/a.rs\0R087\0old.txt\0new dir/novo.txt\0A\0b\0");
        assert_eq!(files.len(), 3);
        assert_eq!(files[1].status, "R");
        assert_eq!(files[1].old_path.as_deref(), Some("old.txt"));
        assert_eq!(files[1].path, "new dir/novo.txt");
        let stats =
            parse_numstat("3\t1\tsrc/a.rs\0-\t-\timg.png\0\x30\t0\t\0old.txt\0new dir/novo.txt\0");
        assert_eq!(stats["src/a.rs"], (Some(3), Some(1)));
        assert_eq!(stats["img.png"], (None, None));
        assert_eq!(stats["new dir/novo.txt"], (Some(0), Some(0)));
        let commits = parse_log(
            "abc\x1fab\x1fDev\x1f2026-01-01T00:00:00Z\x1fPrimeiro\x1e\nfff\x1fff\x1fOutra\x1fd\x1fx\x1e",
        );
        assert_eq!(commits.len(), 2);
        assert_eq!(commits[1].author, "Outra");
        assert_eq!(
            capped((0..3).map(|i| i.to_string()), 5),
            "0\n1\n2\n... e mais 2"
        );
    }

    #[tokio::test]
    async fn computes_changes_between_deploys() {
        let dir = repo();
        let path = dir.path();
        std::fs::write(path.join("a.txt"), "um\n").unwrap();
        std::fs::write(
            path.join("velho.txt"),
            "conteudo que sera renomeado\nlinha 2\nlinha 3\n",
        )
        .unwrap();
        let first = commit(path, "Primeiro");

        // Primeiro deploy (sem base): so o commit raiz.
        let changes = compute(path, None, &first).await.unwrap();
        assert_eq!(changes.base, None);
        assert!(!changes.from_previous_run);
        assert_eq!(changes.total_commits, 1);
        assert_eq!(changes.added, 2);

        std::fs::write(path.join("a.txt"), "um\ndois\n").unwrap();
        std::fs::write(path.join("b.txt"), "novo\n").unwrap();
        commit(path, "Segundo");
        std::fs::rename(path.join("velho.txt"), path.join("novo.txt")).unwrap();
        std::fs::write(path.join("bin.dat"), [0u8, 159, 146, 150, 0, 1]).unwrap();
        let head = commit(path, "Terceiro");

        assert_eq!(super::head(path).await.as_deref(), Some(head.as_str()));
        let changes = compute(path, Some(&first), &head).await.unwrap();
        assert!(changes.from_previous_run);
        assert_eq!(changes.total_commits, 2);
        assert_eq!(changes.commits[0].subject, "Terceiro");
        assert_eq!(changes.total_files, 4);
        assert_eq!((changes.added, changes.changed, changes.deleted), (2, 2, 0));
        let renamed = changes.files.iter().find(|f| f.status == "R").unwrap();
        assert_eq!(renamed.old_path.as_deref(), Some("velho.txt"));
        let binary = changes.files.iter().find(|f| f.path == "bin.dat").unwrap();
        assert_eq!(binary.additions, None);
        let a = changes.files.iter().find(|f| f.path == "a.txt").unwrap();
        assert_eq!((a.additions, a.deletions), (Some(1), Some(0)));

        let text = diff(path, &changes, a).await.unwrap();
        assert!(text.contains("+dois"), "{text}");
        assert!(!text.contains("cortado"), "{text}");

        // Mesmo commit: sem mudancas. Base inexistente: compara com o pai.
        let same = compute(path, Some(&head), &head).await.unwrap();
        assert_eq!((same.total_commits, same.total_files), (0, 0));
        let lost = compute(
            path,
            Some("0123456789012345678901234567890123456789"),
            &head,
        )
        .await
        .unwrap();
        assert!(!lost.from_previous_run);
        assert_eq!(lost.total_commits, 1);

        let env: HashMap<_, _> = env_vars(&changes).into_iter().collect();
        assert_eq!(env["DEPLOYER_STATS_COMMITS"], "2");
        assert_eq!(env["DEPLOYER_FILES_ADDED"].lines().count(), 2);
        assert!(env["DEPLOYER_CHANGELOG"].contains("Terceiro (Dev)"));
        assert!(summary(&changes)[0].starts_with("Mudancas: 2 commits, 4 arquivos"));
    }

    #[tokio::test]
    async fn caminho_com_pathspec_magic_e_literal() {
        let dir = repo();
        let path = dir.path();
        std::fs::write(path.join("segredo.txt"), "um\n").unwrap();
        let first = commit(path, "Primeiro");
        std::fs::write(path.join("segredo.txt"), "um\nsenha-vazada\n").unwrap();
        commit(path, "Segundo");
        // Arquivo chamado ":(top)" montado pelo proprio git (o Windows nao aceita ':' no nome).
        let blob = run_with_input(path, &["hash-object", "-w", "--stdin"], "magico\n");
        let tree = run(path, &["ls-tree", "HEAD"]);
        let tree = run_with_input(
            path,
            &["mktree"],
            &format!("{tree}\n100644 blob {blob}\t:(top)\n"),
        );
        let head = run(
            path,
            &["commit-tree", &tree, "-p", "HEAD", "-m", "Terceiro"],
        );

        let changes = compute(path, Some(&first), &head).await.unwrap();
        let file = changes
            .files
            .iter()
            .find(|file| file.path == ":(top)")
            .unwrap();
        // Como pathspec, ":(top)" casaria com o repositorio inteiro (inclusive segredo.txt).
        let text = diff(path, &changes, file).await.unwrap();
        assert!(text.contains("+magico"), "{text}");
        assert!(!text.contains("senha-vazada"), "{text}");
    }

    #[tokio::test]
    async fn huge_diff_is_read_with_a_cap() {
        let dir = repo();
        let path = dir.path();
        // Arquivo bem maior que o teto: o diff precisa parar de ser lido e o git ser encerrado.
        std::fs::write(
            path.join("grande.txt"),
            "x".repeat(MAX_DIFF_BYTES + 128 * 1024),
        )
        .unwrap();
        let head = commit(path, "Arquivo grande");
        let changes = compute(path, None, &head).await.unwrap();
        let file = changes
            .files
            .iter()
            .find(|file| file.path == "grande.txt")
            .unwrap();

        let text = diff(path, &changes, file).await.unwrap();
        assert!(
            text.len() <= MAX_DIFF_BYTES + 64,
            "o diff deveria parar no teto: {} bytes",
            text.len()
        );
        assert!(
            text.ends_with("... diff cortado (maior que 512 KB)\n"),
            "faltou o aviso de corte"
        );
    }

    #[tokio::test]
    async fn not_a_repository() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(head(dir.path()).await, None);
        assert_eq!(head(&dir.path().join("nao-existe")).await, None);
    }
}
