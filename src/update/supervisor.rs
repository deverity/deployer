//! Supervisor: o processo que o servico (ou o console) inicia. Roda o servidor, o mesmo executavel
//! com `DEPLOYER_WORKER`, como processo filho; sobe de novo quando o filho sai com `RESTART_CODE`
//! (depois de trocar o binario) e faz a volta automatica quando uma atualizacao em teste cai.
//!
//! O filho le a entrada padrao, um pipe aberto pelo supervisor. Se o supervisor morrer (parar a
//! tarefa agendada do Windows mata so ele), o pipe fecha e o filho sai junto, liberando a porta.
//! `DEPLOYER_NO_SUPERVISOR=1` roda o servidor direto, sem supervisor (sem atualizar pelo app).
//!
//! Este codigo pode ficar rodando por muitas versoes (so muda quando o servico reinicia): mantenha
//! simples e compativel com o state.json das versoes seguintes.

use super::install::{self, Layout};
use anyhow::{Context, Result, bail, ensure};
use std::collections::VecDeque;
use std::ffi::OsString;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

/// Codigo de saida do servidor que pede ao supervisor para subi-lo de novo.
pub(crate) const RESTART_CODE: i32 = 75;
const WORKER_ENV: &str = "DEPLOYER_WORKER";
const DISABLE_ENV: &str = "DEPLOYER_NO_SUPERVISOR";
const RESTART_WINDOW: Duration = Duration::from_secs(300);
const MAX_RESTARTS: usize = 10;
const PROBE_TIMEOUT: Duration = Duration::from_secs(20);

/// No servidor (filho): o executavel que o supervisor roda, ou None sem supervisor. Tira a
/// variavel do ambiente para os comandos das acoes nao a herdarem.
///
/// # Safety
/// Altera o ambiente do processo: chame no inicio do `main`, ainda com uma thread so.
pub(crate) unsafe fn take_worker_env() -> Option<PathBuf> {
    let exe = std::env::var_os(WORKER_ENV)?;
    // SAFETY: garantido por quem chama (inicio do main, uma thread so).
    unsafe { std::env::remove_var(WORKER_ENV) };
    Some(PathBuf::from(exe))
}

pub(crate) fn disabled() -> bool {
    std::env::var_os(DISABLE_ENV).is_some_and(|value| !value.is_empty() && value != "0")
}

/// No servidor (filho): sai quando o supervisor sumir (a entrada padrao fecha).
pub(crate) fn exit_with_parent() {
    let watch = std::thread::Builder::new()
        .name("supervisor".into())
        .spawn(|| {
            let mut stdin = std::io::stdin();
            let mut buffer = [0; 64];
            loop {
                match stdin.read(&mut buffer) {
                    Ok(0) => break,
                    Ok(_) => {}
                    Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
                    Err(_) => break,
                }
            }
            tracing::warn!("O supervisor foi encerrado; encerrando o servidor");
            std::process::exit(0);
        });
    if let Err(error) = watch {
        tracing::warn!("Sem vigia do supervisor: {error}");
    }
}

/// Loop do supervisor. Devolve o codigo de saida do servidor quando ele para de vez.
pub(crate) fn run(data: &Path, args: &[OsString]) -> Result<i32> {
    let exe = std::env::current_exe().context("localizando o executável")?;
    let layout = Layout::new(data, &exe);
    layout.cleanup();
    tracing::info!(
        "Supervisor iniciado (pid {}); o servidor roda num processo filho",
        std::process::id()
    );
    let mut restarts = VecDeque::new();
    loop {
        if let Err(error) = install::before_start(&layout) {
            tracing::error!("Falha ao restaurar o banco antes de subir: {error:#}");
        }
        let status = match spawn(&exe, args) {
            Ok(status) => status,
            Err(error) => {
                if rollback(&layout, &format!("não iniciou: {error:#}")) {
                    continue;
                }
                return Err(error);
            }
        };
        if status.code() == Some(RESTART_CODE) {
            let now = Instant::now();
            restarts.retain(|at| now.duration_since(*at) < RESTART_WINDOW);
            restarts.push_back(now);
            ensure!(
                restarts.len() <= MAX_RESTARTS,
                "o servidor pediu reinício {MAX_RESTARTS} vezes em 5 minutos; parando"
            );
            tracing::info!("Subindo o servidor de novo");
            continue;
        }
        let reason = match status.code() {
            Some(code) => format!("código {code}"),
            None => "encerrado por sinal".to_owned(),
        };
        if rollback(&layout, &reason) {
            continue;
        }
        tracing::warn!("Servidor encerrado ({reason})");
        return Ok(status.code().unwrap_or(1));
    }
}

fn spawn(exe: &Path, args: &[OsString]) -> Result<ExitStatus> {
    let mut child = Command::new(exe)
        .args(args)
        .env(WORKER_ENV, exe)
        .stdin(Stdio::piped())
        .spawn()
        .with_context(|| format!("iniciando {}", exe.display()))?;
    // `wait` fecharia a entrada padrao do filho, que e o sinal de que o supervisor morreu.
    let _pipe = child.stdin.take();
    child.wait().context("esperando o servidor")
}

fn rollback(layout: &Layout, reason: &str) -> bool {
    match install::auto_rollback(layout, reason) {
        Ok(true) => {
            tracing::error!(
                "A versão nova parou antes de confirmar ({reason}); a anterior voltou para o lugar"
            );
            true
        }
        Ok(false) => false,
        Err(error) => {
            tracing::error!("Volta automática falhou: {error:#}");
            false
        }
    }
}

/// Versao informada por `<binario> --version`. Confere que o binario baixado roda nesta maquina
/// antes da troca.
pub(crate) fn probe_version(binary: &Path) -> Result<String> {
    let mut command = Command::new(binary);
    command
        .arg("--version")
        .env_remove(WORKER_ENV)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x08000000);
    }
    let mut child = command
        .spawn()
        .with_context(|| format!("executando {}", binary.display()))?;
    let deadline = Instant::now() + PROBE_TIMEOUT;
    loop {
        if let Some(status) = child.try_wait()? {
            let mut out = String::new();
            if let Some(mut stdout) = child.stdout.take() {
                stdout.read_to_string(&mut out)?;
            }
            ensure!(status.success(), "`--version` terminou com {status}");
            return Ok(out.trim().to_owned());
        }
        if Instant::now() > deadline {
            let _ = child.kill();
            let _ = child.wait();
            bail!("`--version` não respondeu em {} s", PROBE_TIMEOUT.as_secs());
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}
