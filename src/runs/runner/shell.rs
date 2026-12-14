//! Acoes shell: monta o processo (bash/sh/pwsh/cmd), le a saida, timeout e encerra a arvore de processos.

use super::*;
use crate::pipelines::{Action, Pipeline};
use anyhow::{Result, bail};
use std::collections::HashMap;
use std::future::pending;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;
use tokio::process::Command;
use tokio::sync::Notify;

impl Runner {
    pub(super) async fn run_shell(
        &self,
        pipeline: &Pipeline,
        action: &Action,
        env: &HashMap<String, String>,
        log: &StepLog<'_>,
        signal: &Notify,
    ) -> Result<Option<i32>> {
        log.write(
            "sys",
            &format!("$ {}", action.script.lines().next().unwrap_or("")),
        )?;
        let (mut command, _script) = match prepare_command(pipeline, action, env) {
            Ok(prepared) => prepared,
            Err(error) => {
                log.write("sys", &error.to_string())?;
                return Ok(None);
            }
        };
        let mut child = {
            let mut state = self.state.lock().unwrap();
            let active = state.runs.get_mut(&log.run_id).unwrap();
            if active.cancelled {
                return Ok(None);
            }
            match command.spawn() {
                Ok(child) => {
                    active.pid = child.id();
                    child
                }
                Err(error) => {
                    log.write("sys", &format!("Falha ao iniciar o processo: {error}"))?;
                    return Ok(None);
                }
            }
        };
        #[cfg(windows)]
        let job = windows_job::attach(&child);
        let mut stdout = child.stdout.take().unwrap();
        let mut stderr = child.stderr.take().unwrap();
        // Resultado: (codigo de saida, algum processo ainda segura a saida).
        let completed = async {
            let streams = async {
                tokio::try_join!(log.read(&mut stdout, "out"), log.read(&mut stderr, "err"))
                    .map(|_| ())
            };
            tokio::pin!(streams);
            let (exit, drained) = tokio::select! {
                exit = child.wait() => (exit?, false),
                result = &mut streams => {
                    result?;
                    (child.wait().await?, true)
                }
            };
            // O shell terminou, mas um processo em segundo plano (`app &`, `nohup`, `start /b`) pode
            // ter herdado a saida e nunca fechar o pipe: espera o fim da saida so por um tempo.
            let held = !drained
                && match tokio::time::timeout(PIPE_GRACE, &mut streams).await {
                    Ok(result) => {
                        result?;
                        false
                    }
                    Err(_) => true,
                };
            Ok::<_, anyhow::Error>((exit.code(), held))
        };
        let timeout = async {
            match action.timeout_secs {
                Some(seconds) => {
                    tokio::time::sleep(Duration::from_secs(seconds)).await;
                    seconds
                }
                None => pending().await,
            }
        };
        let (result, timed_out) = tokio::select! {
            biased;
            _ = signal.notified() => (None, None),
            seconds = timeout => (None, Some(seconds)),
            result = completed => (Some(result), None),
        };

        let pid = self
            .state
            .lock()
            .unwrap()
            .runs
            .get_mut(&log.run_id)
            .unwrap()
            .pid
            .take();
        match result {
            Some(Ok((code, held))) => {
                // Termino normal: processos em segundo plano continuam vivos, como no Linux (o job
                // com KILL_ON_JOB_CLOSE os mataria quando o handle fosse fechado).
                #[cfg(windows)]
                if let Some(job) = &job {
                    windows_job::release(job);
                }
                if held {
                    // Sem fechar a leitura: o processo levaria SIGPIPE (ou erro de escrita) e morreria.
                    drain(stdout);
                    drain(stderr);
                    log.write(
                        "sys",
                        &format!(
                            "Aviso: um processo em segundo plano ainda usa a saída deste passo (esperou {}s). O passo terminou com o código do shell e o restante da saída desse processo não vai para o log; redirecione a saída dele ao iniciá-lo (ex.: > app.log 2>&1).",
                            PIPE_GRACE.as_secs()
                        ),
                    )?;
                }
                log.flush()?;
                Ok(code)
            }
            result => {
                kill_tree(pid).await;
                #[cfg(windows)]
                if let Some(job) = job {
                    windows_job::terminate(&job);
                }
                let _ = child.kill().await;
                // Linhas lidas antes da interrupcao ainda na fila do log (o erro original vem antes).
                let flushed = log.flush();
                let code = result.map_or(Ok(None), |result| result.map(|(code, _)| code))?;
                flushed?;
                if let Some(seconds) = timed_out {
                    log.write("sys", &format!("Timeout de {seconds}s"))?;
                }
                Ok(code)
            }
        }
    }
}

/// Quanto o passo espera o fim da saida depois que o shell terminou.
const PIPE_GRACE: Duration = Duration::from_secs(5);

/// Le e descarta o resto da saida de um processo em segundo plano ate ele fechar o pipe.
fn drain(mut pipe: impl tokio::io::AsyncRead + Unpin + Send + 'static) {
    tokio::spawn(async move {
        let _ = tokio::io::copy(&mut pipe, &mut tokio::io::sink()).await;
    });
}

/// Caminho do programa do shell. No Windows o CreateProcess procura em System32 antes do PATH, e
/// System32\bash.exe (e o atalho de WindowsApps) e o bash do WSL, que nao herda as variaveis de
/// ambiente do processo: para bash/sh procuramos no PATH pulando esses dois (Git Bash, MSYS2...).
pub(crate) fn resolve_program(shell: &str) -> Option<PathBuf> {
    if cfg!(windows) && matches!(shell, "bash" | "sh") {
        crate::setup::tools::windows_shell(shell)
    } else {
        None
    }
}

fn program(shell: &str) -> PathBuf {
    resolve_program(shell).unwrap_or_else(|| PathBuf::from(shell))
}

pub(super) fn prepare_command(
    pipeline: &Pipeline,
    action: &Action,
    env: &HashMap<String, String>,
) -> Result<(Command, Option<CmdScript>)> {
    let shell = action
        .shell
        .as_deref()
        .unwrap_or(if cfg!(windows) { "pwsh" } else { "bash" });
    let workdir = action.workdir.as_deref().unwrap_or(&pipeline.workdir);
    if !workdir.is_empty() && !Path::new(workdir).is_dir() {
        bail!("Diretorio de trabalho inexistente: {workdir}");
    }

    let mut command = Command::new(program(shell));
    let mut script = None;
    match shell {
        "bash" | "sh" => {
            command.arg("-c").arg(&action.script);
        }
        "pwsh" => {
            command
                .args(["-NoProfile", "-NonInteractive", "-Command"])
                .arg(&action.script);
        }
        "cmd" => {
            let file = CmdScript::create(&action.script)?;
            #[cfg(windows)]
            {
                // /S remove as aspas externas, preservando as do caminho.
                let mut argument = std::ffi::OsString::from("\"\"");
                argument.push(&file.0);
                argument.push("\"\"");
                command.args(["/D", "/S", "/C"]).raw_arg(argument);
            }
            #[cfg(not(windows))]
            command.args(["/D", "/C"]).arg(&file.0);
            script = Some(file);
        }
        _ => bail!("Shell desconhecido: {shell}"),
    }

    if !workdir.is_empty() {
        command.current_dir(workdir);
    }
    command
        .env_remove("DEPLOYER_TOKEN")
        .envs(env)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(windows)]
    command.creation_flags(0x08000000);
    #[cfg(unix)]
    command.process_group(0);
    Ok((command, script))
}

pub(super) struct CmdScript(PathBuf);

impl CmdScript {
    fn create(script: &str) -> Result<Self> {
        use std::io::Write;
        use std::sync::atomic::{AtomicU64, Ordering};

        static NEXT: AtomicU64 = AtomicU64::new(0);
        loop {
            let serial = NEXT.fetch_add(1, Ordering::Relaxed);
            let path =
                std::env::temp_dir().join(format!("deployer-{}-{serial}.cmd", std::process::id()));
            match std::fs::File::create_new(&path) {
                Ok(mut file) => {
                    let script_file = Self(path);
                    let result = write!(
                        file,
                        "@echo off\r\n{}\r\n",
                        script.replace("\r\n", "\n").replace('\n', "\r\n")
                    );
                    drop(file);
                    result?;
                    return Ok(script_file);
                }
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(error) => return Err(error.into()),
            }
        }
    }
}

impl Drop for CmdScript {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

async fn kill_tree(pid: Option<u32>) {
    if let Some(pid) = pid {
        let _ = tokio::task::spawn_blocking(move || kill_process_tree(pid)).await;
    }
}

pub(crate) fn kill_process_tree(pid: u32) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let _ = std::process::Command::new("taskkill")
            .args(["/T", "/F", "/PID", &pid.to_string()])
            .creation_flags(0x08000000)
            .output();
    }
    #[cfg(unix)]
    {
        let _ = std::process::Command::new("kill")
            .args(["-KILL", "--", &format!("-{pid}")])
            .output();
    }
}

#[cfg(windows)]
pub(crate) mod windows_job {
    use std::ffi::c_void;
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle, RawHandle};
    use std::ptr::null;

    const JOB_OBJECT_EXTENDED_LIMIT_INFORMATION: i32 = 9;
    const JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE: u32 = 0x2000;

    #[repr(C)]
    #[derive(Default)]
    struct BasicLimitInformation {
        per_process_user_time_limit: i64,
        per_job_user_time_limit: i64,
        limit_flags: u32,
        minimum_working_set_size: usize,
        maximum_working_set_size: usize,
        active_process_limit: u32,
        affinity: usize,
        priority_class: u32,
        scheduling_class: u32,
    }

    #[repr(C)]
    #[derive(Default)]
    struct ExtendedLimitInformation {
        basic_limit_information: BasicLimitInformation,
        io_counters: [u64; 6],
        process_memory_limit: usize,
        job_memory_limit: usize,
        peak_process_memory_used: usize,
        peak_job_memory_used: usize,
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn CreateJobObjectW(attributes: *const c_void, name: *const u16) -> RawHandle;
        fn SetInformationJobObject(
            job: RawHandle,
            class: i32,
            information: *const c_void,
            length: u32,
        ) -> i32;
        fn AssignProcessToJobObject(job: RawHandle, process: RawHandle) -> i32;
        fn TerminateJobObject(job: RawHandle, exit_code: u32) -> i32;
    }

    pub(crate) fn attach(child: &tokio::process::Child) -> Option<OwnedHandle> {
        let process = child.raw_handle()?;
        // O job anonimo e fechado pelo OwnedHandle, inclusive se a associacao falhar.
        unsafe {
            let handle = CreateJobObjectW(null(), null());
            if handle.is_null() {
                return None;
            }
            let job = OwnedHandle::from_raw_handle(handle);
            let limits = ExtendedLimitInformation {
                basic_limit_information: BasicLimitInformation {
                    limit_flags: JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
                    ..Default::default()
                },
                ..Default::default()
            };
            if SetInformationJobObject(
                job.as_raw_handle(),
                JOB_OBJECT_EXTENDED_LIMIT_INFORMATION,
                std::ptr::from_ref(&limits).cast(),
                std::mem::size_of_val(&limits) as u32,
            ) == 0
            {
                return None;
            }
            (AssignProcessToJobObject(job.as_raw_handle(), process) != 0).then_some(job)
        }
    }

    /// Tira o KILL_ON_JOB_CLOSE: fechar o handle depois disso nao mata quem ficou no job (processos
    /// iniciados em segundo plano pelo passo, como `Start-Process app.exe`).
    pub(crate) fn release(job: &OwnedHandle) {
        let limits = ExtendedLimitInformation::default();
        // O handle pertence ao job enquanto a referencia estiver valida.
        unsafe {
            SetInformationJobObject(
                job.as_raw_handle(),
                JOB_OBJECT_EXTENDED_LIMIT_INFORMATION,
                std::ptr::from_ref(&limits).cast(),
                std::mem::size_of_val(&limits) as u32,
            );
        }
    }

    pub(crate) fn terminate(job: &OwnedHandle) {
        // O handle pertence ao job enquanto a referencia estiver valida.
        unsafe {
            TerminateJobObject(job.as_raw_handle(), 1);
        }
    }
}

#[cfg(all(test, windows))]
mod program_tests {
    #[test]
    fn bash_no_windows_nao_e_o_do_wsl() {
        let found = super::program("bash")
            .to_string_lossy()
            .to_ascii_lowercase();
        assert!(!found.contains("system32"), "{found}");
        assert!(!found.contains("windowsapps"), "{found}");
        assert_eq!(super::program("pwsh"), std::path::PathBuf::from("pwsh"));
    }
}
