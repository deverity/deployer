use super::tools;
use crate::infra::http::{ApiError, ApiResult};
use crate::runs::runner::shell::kill_process_tree;
use axum::http::StatusCode;
use serde::Serialize;
use std::collections::VecDeque;
use std::io;
use std::process::{ExitStatus, Stdio};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncRead, BufReader};

pub(super) const TIMEOUT: Duration = Duration::from_secs(15 * 60);
const LOG_LINES: usize = 2000;
const LINE_CHARS: usize = 2000;

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "lowercase")]
enum Status {
    Running,
    Success,
    Failed,
}

#[derive(Clone, Serialize)]
pub(super) struct Job {
    id: String,
    tool: &'static str,
    status: Status,
    exit_code: Option<i32>,
    log: VecDeque<String>,
    hint: Option<String>,
    #[serde(skip)]
    sudo_error: bool,
}

impl Job {
    fn line(&mut self, line: &str) {
        let lower = line.to_ascii_lowercase();
        self.sudo_error |= lower.contains("a password is required") || lower.contains("sudo:");
        if self.log.len() == LOG_LINES {
            self.log.pop_front();
        }
        self.log.push_back(line.chars().take(LINE_CHARS).collect());
    }
}

#[derive(Default)]
struct History {
    next: u64,
    running: bool,
    jobs: VecDeque<Arc<Mutex<Job>>>,
}

#[derive(Clone, Default)]
pub(super) struct Jobs(Arc<Mutex<History>>);

struct Active {
    jobs: Jobs,
    job: Arc<Mutex<Job>>,
    completion: Option<(Completion, Vec<Vec<String>>)>,
}

type Completion = Result<io::Result<ExitStatus>, tokio::time::error::Elapsed>;

impl Drop for Active {
    fn drop(&mut self) {
        // Publica o resultado e libera a vaga juntos, na mesma ordem de locks de get().
        let mut history = self.jobs.0.lock().unwrap();
        let mut job = self.job.lock().unwrap();
        job.status = Status::Failed;
        if let Some((result, steps)) = self.completion.take() {
            match result {
                Ok(Ok(exit)) => {
                    job.exit_code = exit.code();
                    if exit.success() {
                        job.status = Status::Success;
                        if cfg!(windows) {
                            job.hint = Some("Se a ferramenta não aparecer como disponível, use Adicionar ao PATH e reinicie o deployer".into());
                        }
                    }
                }
                Ok(Err(error)) => job.line(&format!("Falha ao executar o instalador: {error}")),
                Err(_) => job.line("Tempo limite de 15 min"),
            }
            if matches!(job.status, Status::Failed) && job.sudo_error {
                job.hint = Some(format!(
                    "Rode no terminal do servidor: {}",
                    tools::display_steps(&steps)
                ));
            }
        } else {
            job.line("Instalacao interrompida");
        }
        history.running = false;
    }
}

impl Jobs {
    pub fn get(&self, id: &str) -> Option<Job> {
        self.0.lock().unwrap().jobs.iter().find_map(|job| {
            let job = job.lock().unwrap();
            (job.id == id).then(|| job.clone())
        })
    }

    pub fn start(
        &self,
        tool: &'static str,
        steps: Vec<Vec<String>>,
        apt: bool,
        timeout: Duration,
    ) -> ApiResult<String> {
        let mut active = {
            let mut history = self.0.lock().unwrap();
            if history.running {
                return Err(ApiError::new(
                    StatusCode::CONFLICT,
                    "ja existe uma instalacao em andamento".into(),
                ));
            }
            history.next += 1;
            let job = Arc::new(Mutex::new(Job {
                id: format!("j{}", history.next),
                tool,
                status: Status::Running,
                exit_code: None,
                log: VecDeque::new(),
                hint: None,
                sudo_error: false,
            }));
            if history.jobs.len() == 20 {
                history.jobs.pop_front();
            }
            history.jobs.push_back(job.clone());
            history.running = true;
            Active {
                jobs: self.clone(),
                job,
                completion: None,
            }
        };
        let id = active.job.lock().unwrap().id.clone();
        tokio::spawn(async move {
            let result = tokio::time::timeout(timeout, execute(&steps, apt, &active.job)).await;
            active.completion = Some((result, steps));
            drop(active);
        });
        Ok(id)
    }
}

async fn execute(steps: &[Vec<String>], apt: bool, job: &Mutex<Job>) -> io::Result<ExitStatus> {
    let mut last = None;
    for step in steps {
        let Some((program, args)) = step.split_first() else {
            return Err(io::Error::other("comando vazio"));
        };
        let mut command = tools::command(program);
        if apt {
            command.env("DEBIAN_FRONTEND", "noninteractive");
        }
        if apt
            && program == "sudo"
            && let Some(args) = args.strip_prefix(&["-n".into()])
        {
            // O sudo pode limpar o ambiente antes de executar apt-get.
            command
                .arg("-n")
                .arg("DEBIAN_FRONTEND=noninteractive")
                .args(args);
        } else {
            command.args(args);
        }
        #[cfg(unix)]
        command.process_group(0);
        let child = command
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        let mut installer = Installer::new(child);
        let stdout = installer.child.stdout.take().unwrap();
        let stderr = installer.child.stderr.take().unwrap();
        tokio::try_join!(read_log(stdout, job), read_log(stderr, job))?;
        let exit = installer.child.wait().await?;
        installer.pid = None;
        if !exit.success() {
            return Ok(exit);
        }
        last = Some(exit);
    }
    last.ok_or_else(|| io::Error::other("nenhum comando"))
}

struct Installer {
    child: tokio::process::Child,
    pid: Option<u32>,
    #[cfg(windows)]
    job: Option<std::os::windows::io::OwnedHandle>,
}

impl Installer {
    fn new(child: tokio::process::Child) -> Self {
        Self {
            pid: child.id(),
            #[cfg(windows)]
            job: crate::runs::runner::shell::windows_job::attach(&child),
            child,
        }
    }
}

impl Drop for Installer {
    fn drop(&mut self) {
        // O timeout e o cancelamento descartam este guard antes de liberar a vaga.
        if let Some(pid) = self.pid {
            kill_process_tree(pid);
            #[cfg(windows)]
            if let Some(job) = &self.job {
                crate::runs::runner::shell::windows_job::terminate(job);
            }
            let _ = self.child.start_kill();
            while matches!(self.child.try_wait(), Ok(None)) {
                std::thread::sleep(Duration::from_millis(10));
            }
        }
    }
}

async fn read_log(stream: impl AsyncRead + Unpin, job: &Mutex<Job>) -> io::Result<()> {
    let mut reader = BufReader::new(stream);
    let mut line = Vec::new();
    loop {
        let chunk = reader.fill_buf().await?;
        if chunk.is_empty() {
            if !line.is_empty() {
                job.lock().unwrap().line(&String::from_utf8_lossy(&line));
            }
            return Ok(());
        }
        let newline = chunk.iter().position(|byte| *byte == b'\n');
        let consumed = newline.map_or(chunk.len(), |index| index + 1);
        let count = newline.unwrap_or(consumed).min(4 * LINE_CHARS - line.len());
        line.extend_from_slice(&chunk[..count]);
        reader.consume(consumed);
        if newline.is_some() {
            let line_text = String::from_utf8_lossy(&line);
            job.lock()
                .unwrap()
                .line(line_text.strip_suffix('\r').unwrap_or(&line_text));
            line.clear();
        }
    }
}
