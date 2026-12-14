//! Testes dos conectores SSH e SFTP contra um servidor SSH em processo (russh::server em
//! 127.0.0.1, chave de host gerada no teste). O servidor nao roda comandos de verdade: um
//! interpretador minimo le o script do STDIN (echo, echoerr, chunk, sleep, exit) para testar o
//! cliente sem depender de bash. So `real_shell` passa o comando e o STDIN a um bash local, para
//! provar o que o shell faz com o script. O SFTP usa russh_sftp::server sobre uma pasta
//! temporaria, sem posix-rename e com o rename do SFTP v3 (nao substitui arquivo existente).

use super::*;
use crate::infra::db::Db;
use crate::infra::events::Events;
use crate::integrations::IntegrationInput;
use crate::pipelines::{PipelineInput, TriggerMode};
use crate::runs::runner::TriggerInfo;
use crate::runs::{Changeset, LogLine, Run, Status};
use russh::keys::ssh_key::LineEnding;
use russh::keys::ssh_key::private::Ed25519Keypair;
use russh::keys::{PrivateKey, PublicKey};
use russh::server::{self as ssh_server, Auth, ChannelOpenHandle, Msg, VerifiedPublicKey};
use russh::{Channel, ChannelId};
use russh_sftp::protocol::{
    Attrs, File as SftpFile, FileAttributes, Handle, Name, OpenFlags, SftpHandle, SftpString,
    Status as SftpStatus, StatusCode,
};
use std::collections::{BTreeMap, HashMap};
use std::io::{Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use tokio::net::TcpListener;
use tokio::sync::Notify;

const USER: &str = "deploy";
const PASSWORD: &str = "senha-falsa-de-teste";

fn random_key() -> PrivateKey {
    let mut seed = [0u8; 32];
    getrandom::fill(&mut seed).unwrap();
    PrivateKey::from(Ed25519Keypair::from_seed(&seed))
}

// ---------------------------------------------------------------------------------------------
// Servidor SSH de teste

#[derive(Default)]
struct Shared {
    /// (comando do exec, stdin recebido).
    execs: Mutex<Vec<(String, String)>>,
    signals: Mutex<Vec<russh::Sig>>,
    stop_on_term: AtomicBool,
    /// chmod pedidos pelo cliente: (caminho relativo a raiz, modo).
    chmods: Mutex<Vec<(String, u32)>>,
    /// Metodos de autenticacao tentados pelo cliente ("password", "publickey").
    auths: Mutex<Vec<String>>,
    /// Roda o exec num bash local de verdade em vez do interpretador minimo.
    real_shell: AtomicBool,
    /// Proximo rename para este caminho (relativo a raiz) falha uma vez.
    fail_rename_to: Mutex<Option<String>>,
}

struct TestServer {
    port: u16,
    fingerprint: String,
    host_public: PublicKey,
    client_key: PrivateKey,
    shared: Arc<Shared>,
    root: tempfile::TempDir,
}

impl TestServer {
    async fn start() -> TestServer {
        let host_key = random_key();
        let client_key = random_key();
        let host_public = host_key.public_key().clone();
        let config = Arc::new(ssh_server::Config {
            keys: vec![host_key],
            auth_rejection_time: Duration::from_millis(10),
            auth_rejection_time_initial: Some(Duration::ZERO),
            ..Default::default()
        });
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let shared = Arc::new(Shared::default());
        let root = tempfile::tempdir().unwrap();
        let authorized = client_key.public_key().clone();
        let (accept_shared, accept_root) = (shared.clone(), root.path().to_path_buf());
        tokio::spawn(async move {
            while let Ok((socket, _)) = listener.accept().await {
                let handler = Conn {
                    shared: accept_shared.clone(),
                    authorized: authorized.clone(),
                    root: accept_root.clone(),
                    channels: HashMap::new(),
                    commands: HashMap::new(),
                    stdin: HashMap::new(),
                };
                let _ = ssh_server::run_stream(config.clone(), socket, handler).await;
            }
        });
        TestServer {
            port,
            fingerprint: ssh::fingerprint(&host_public),
            host_public,
            client_key,
            shared,
            root,
        }
    }

    fn execs(&self) -> Vec<(String, String)> {
        self.shared.execs.lock().unwrap().clone()
    }

    fn path(&self, rel: &str) -> PathBuf {
        self.root.path().join(rel)
    }

    fn write(&self, rel: &str, content: &str) {
        let path = self.path(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, content).unwrap();
    }

    fn read(&self, rel: &str) -> Option<String> {
        std::fs::read_to_string(self.path(rel)).ok()
    }
}

struct Conn {
    shared: Arc<Shared>,
    authorized: PublicKey,
    root: PathBuf,
    channels: HashMap<ChannelId, Channel<Msg>>,
    commands: HashMap<ChannelId, String>,
    stdin: HashMap<ChannelId, Vec<u8>>,
}

impl ssh_server::Handler for Conn {
    type Error = russh::Error;

    async fn auth_password(&mut self, user: &str, password: &str) -> Result<Auth, Self::Error> {
        self.shared.auths.lock().unwrap().push("password".into());
        Ok(if user == USER && password == PASSWORD {
            Auth::Accept
        } else {
            Auth::reject()
        })
    }

    async fn auth_publickey(
        &mut self,
        user: &str,
        key: VerifiedPublicKey<'_>,
    ) -> Result<Auth, Self::Error> {
        self.shared.auths.lock().unwrap().push("publickey".into());
        Ok(
            if user == USER && key.public_key.key_data() == self.authorized.key_data() {
                Auth::Accept
            } else {
                Auth::reject()
            },
        )
    }

    async fn channel_open_session(
        &mut self,
        channel: Channel<Msg>,
        reply: ChannelOpenHandle,
        _session: &mut ssh_server::Session,
    ) -> Result<(), Self::Error> {
        self.channels.insert(channel.id(), channel);
        reply.accept().await;
        Ok(())
    }

    async fn exec_request(
        &mut self,
        channel: ChannelId,
        data: &[u8],
        session: &mut ssh_server::Session,
    ) -> Result<(), Self::Error> {
        // Canal de exec: a entrada chega por `data`; o objeto Channel nao e usado.
        self.channels.remove(&channel);
        self.commands
            .insert(channel, String::from_utf8_lossy(data).into_owned());
        session.channel_success(channel)?;
        Ok(())
    }

    async fn data(
        &mut self,
        channel: ChannelId,
        data: &[u8],
        _session: &mut ssh_server::Session,
    ) -> Result<(), Self::Error> {
        self.stdin
            .entry(channel)
            .or_default()
            .extend_from_slice(data);
        Ok(())
    }

    async fn channel_eof(
        &mut self,
        channel: ChannelId,
        session: &mut ssh_server::Session,
    ) -> Result<(), Self::Error> {
        let Some(command) = self.commands.remove(&channel) else {
            return Ok(());
        };
        let stdin =
            String::from_utf8_lossy(&self.stdin.remove(&channel).unwrap_or_default()).into_owned();
        self.shared
            .execs
            .lock()
            .unwrap()
            .push((command.clone(), stdin.clone()));
        if self.shared.real_shell.load(Ordering::Relaxed) {
            tokio::spawn(real_shell(session.handle(), channel, command, stdin));
            return Ok(());
        }
        tokio::spawn(interpret(
            session.handle(),
            channel,
            command,
            stdin,
            self.root.clone(),
        ));
        Ok(())
    }

    async fn signal(
        &mut self,
        channel: ChannelId,
        signal: russh::Sig,
        session: &mut ssh_server::Session,
    ) -> Result<(), Self::Error> {
        let stop = matches!(signal, russh::Sig::KILL)
            || (matches!(signal, russh::Sig::TERM)
                && self.shared.stop_on_term.load(Ordering::Relaxed));
        self.shared.signals.lock().unwrap().push(signal);
        if stop {
            session.close(channel)?;
        }
        Ok(())
    }

    async fn subsystem_request(
        &mut self,
        channel: ChannelId,
        name: &str,
        session: &mut ssh_server::Session,
    ) -> Result<(), Self::Error> {
        match self.channels.remove(&channel) {
            Some(open) if name == "sftp" => {
                session.channel_success(channel)?;
                let fs = Fs {
                    root: self.root.clone(),
                    shared: self.shared.clone(),
                    handles: HashMap::new(),
                    next: 0,
                };
                russh_sftp::server::run(open.into_stream(), fs).await;
            }
            _ => session.channel_failure(channel)?,
        }
        Ok(())
    }
}

/// Interpretador minimo: `echo X` (stdout), `echoerr X` (stderr), `chunk X` (stdout sem quebra
/// no fim; "\n" literal vira quebra), `sleep N`, `exit N`. O resto (set -e, export, cd) e ignorado.
async fn interpret(
    handle: ssh_server::Handle,
    channel: ChannelId,
    command: String,
    stdin: String,
    root: PathBuf,
) {
    let env_path = |path: &str| {
        path.strip_prefix("/tmp/deployer-env-")
            .filter(|name| name.chars().all(|c| c.is_ascii_hexdigit() || c == '-'))
            .map(|name| root.join(format!("deployer-env-{name}")))
    };
    if let Some(path) = command
        .strip_prefix("cat '")
        .and_then(|rest| rest.split('\'').next())
        && let Some(path) = env_path(path)
    {
        let code = match std::fs::read(&path) {
            Ok(data) => {
                let _ = handle.data(channel, data).await;
                u32::from(std::fs::remove_file(path).is_err())
            }
            Err(_) => 1,
        };
        let _ = handle.exit_status_request(channel, code).await;
        let _ = handle.eof(channel).await;
        let _ = handle.close(channel).await;
        return;
    }
    let script = if command.starts_with("uname") {
        "echo TesteOS 1.0 x86_64".to_owned()
    } else {
        stdin
    };
    let remote_env = script.lines().find_map(|line| {
        env_path(
            line.strip_prefix("export DEPLOYER_ENV_FILE='")?
                .strip_suffix('\'')?,
        )
    });
    if let Some(path) = &remote_env {
        std::fs::File::create_new(path).unwrap();
    }
    let mut code = 0;
    for line in script.lines() {
        let (word, rest) = line.split_once(' ').unwrap_or((line, ""));
        match word {
            "echo" => {
                let _ = handle.data(channel, format!("{rest}\n").into_bytes()).await;
            }
            "echoerr" => {
                let _ = handle
                    .extended_data(channel, 1, format!("{rest}\n").into_bytes())
                    .await;
            }
            "chunk" => {
                let _ = handle
                    .data(channel, rest.replace("\\n", "\n").into_bytes())
                    .await;
            }
            "env_append" => {
                use std::io::Write;
                let mut file = std::fs::OpenOptions::new()
                    .append(true)
                    .open(remote_env.as_ref().unwrap())
                    .unwrap();
                writeln!(file, "{rest}").unwrap();
            }
            "sleep" => tokio::time::sleep(Duration::from_secs(rest.parse().unwrap())).await,
            "exit" => {
                code = rest.parse().unwrap();
                break;
            }
            _ => {}
        }
    }
    let _ = handle.exit_status_request(channel, code).await;
    let _ = handle.eof(channel).await;
    let _ = handle.close(channel).await;
}

/// Bash local para o modo `real_shell`: no Windows, o do Git/MSYS (nunca o do WSL).
fn local_bash() -> Option<PathBuf> {
    if cfg!(windows) {
        super::super::shell::resolve_program("bash")
    } else {
        Some(PathBuf::from("bash"))
    }
}

/// Modo `real_shell`: roda o comando do exec ("bash -s") num bash local com o STDIN recebido e
/// devolve saida, erros e codigo de saida pelo canal.
async fn real_shell(
    handle: ssh_server::Handle,
    channel: ChannelId,
    command: String,
    stdin: String,
) {
    use tokio::io::AsyncWriteExt;
    let mut words = command.split_whitespace();
    let shell = words.next().unwrap_or("bash");
    assert!(
        matches!(shell, "bash" | "sh"),
        "comando inesperado: {command}"
    );
    let mut child = tokio::process::Command::new(local_bash().unwrap())
        .args(words)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    // O bash le o script aos poucos: escreve em paralelo e fecha (EOF) no fim.
    let writer = tokio::spawn(async move {
        let _ = input.write_all(stdin.as_bytes()).await;
    });
    let output = tokio::time::timeout(Duration::from_secs(30), child.wait_with_output())
        .await
        .expect("bash local nao terminou")
        .unwrap();
    let _ = writer.await;
    if !output.stdout.is_empty() {
        let _ = handle.data(channel, output.stdout).await;
    }
    if !output.stderr.is_empty() {
        let _ = handle.extended_data(channel, 1, output.stderr).await;
    }
    let code = output.status.code().unwrap_or(255);
    let _ = handle.exit_status_request(channel, code as u32).await;
    let _ = handle.eof(channel).await;
    let _ = handle.close(channel).await;
}

/// SFTP sobre uma pasta local ("/x" e "x" = raiz/x).
struct Fs {
    root: PathBuf,
    shared: Arc<Shared>,
    handles: HashMap<Vec<u8>, Open>,
    next: u64,
}

enum Open {
    File(std::fs::File),
    Dir(Option<Vec<SftpFile>>),
}

fn ok_status(id: u32) -> SftpStatus {
    SftpStatus {
        id,
        status_code: StatusCode::Ok,
        error_message: "Ok".into(),
        language_tag: "en-US".into(),
    }
}

fn io_status(error: std::io::Error) -> StatusCode {
    match error.kind() {
        std::io::ErrorKind::NotFound => StatusCode::NoSuchFile,
        _ => StatusCode::Failure,
    }
}

impl Fs {
    fn rel(path: &SftpString) -> String {
        path.to_string().trim_start_matches('/').to_owned()
    }

    fn local(&self, path: &SftpString) -> Result<PathBuf, StatusCode> {
        let rel = Self::rel(path);
        if rel.split('/').any(|part| part == "..") {
            return Err(StatusCode::PermissionDenied);
        }
        Ok(self.root.join(rel))
    }

    fn handle(&mut self, open: Open) -> SftpHandle {
        self.next += 1;
        let key = format!("h{}", self.next);
        self.handles.insert(key.clone().into_bytes(), open);
        SftpHandle::from(key)
    }
}

impl russh_sftp::server::Handler for Fs {
    type Error = StatusCode;

    fn unimplemented(&self) -> Self::Error {
        StatusCode::OpUnsupported
    }

    async fn realpath(&mut self, id: u32, path: SftpString) -> Result<Name, Self::Error> {
        Ok(Name {
            id,
            files: vec![SftpFile::dummy(path)],
        })
    }

    async fn stat(&mut self, id: u32, path: SftpString) -> Result<Attrs, Self::Error> {
        let metadata = std::fs::metadata(self.local(&path)?).map_err(io_status)?;
        Ok(Attrs {
            id,
            attrs: FileAttributes::from(&metadata),
        })
    }

    async fn lstat(&mut self, id: u32, path: SftpString) -> Result<Attrs, Self::Error> {
        let metadata = std::fs::symlink_metadata(self.local(&path)?).map_err(io_status)?;
        Ok(Attrs {
            id,
            attrs: FileAttributes::from(&metadata),
        })
    }

    async fn mkdir(
        &mut self,
        id: u32,
        path: SftpString,
        _attrs: FileAttributes,
    ) -> Result<SftpStatus, Self::Error> {
        std::fs::create_dir(self.local(&path)?).map_err(io_status)?;
        Ok(ok_status(id))
    }

    async fn rmdir(&mut self, id: u32, path: SftpString) -> Result<SftpStatus, Self::Error> {
        std::fs::remove_dir(self.local(&path)?).map_err(io_status)?;
        Ok(ok_status(id))
    }

    async fn remove(&mut self, id: u32, filename: SftpString) -> Result<SftpStatus, Self::Error> {
        std::fs::remove_file(self.local(&filename)?).map_err(io_status)?;
        Ok(ok_status(id))
    }

    async fn rename(
        &mut self,
        id: u32,
        oldpath: SftpString,
        newpath: SftpString,
    ) -> Result<SftpStatus, Self::Error> {
        let (from, to) = (self.local(&oldpath)?, self.local(&newpath)?);
        {
            let mut fail = self.shared.fail_rename_to.lock().unwrap();
            if fail.as_deref() == Some(Self::rel(&newpath).as_str()) {
                *fail = None;
                return Err(StatusCode::Failure);
            }
        }
        // SFTP v3 (OpenSSH sem posix-rename): o destino nao pode existir.
        if std::fs::symlink_metadata(&to).is_ok() {
            return Err(StatusCode::Failure);
        }
        std::fs::rename(from, to).map_err(io_status)?;
        Ok(ok_status(id))
    }

    async fn setstat(
        &mut self,
        id: u32,
        path: SftpString,
        attrs: FileAttributes,
    ) -> Result<SftpStatus, Self::Error> {
        let local = self.local(&path)?;
        if !local.exists() {
            return Err(StatusCode::NoSuchFile);
        }
        if let Some(mode) = attrs.permissions {
            self.shared
                .chmods
                .lock()
                .unwrap()
                .push((Self::rel(&path), mode));
        }
        Ok(ok_status(id))
    }

    async fn open(
        &mut self,
        id: u32,
        filename: SftpString,
        pflags: OpenFlags,
        _attrs: FileAttributes,
    ) -> Result<Handle, Self::Error> {
        let local = self.local(&filename)?;
        let file = std::fs::OpenOptions::new()
            .read(pflags.contains(OpenFlags::READ))
            .write(pflags.contains(OpenFlags::WRITE))
            .create(pflags.contains(OpenFlags::CREATE))
            .truncate(pflags.contains(OpenFlags::TRUNCATE))
            .open(local)
            .map_err(io_status)?;
        Ok(Handle {
            id,
            handle: self.handle(Open::File(file)),
        })
    }

    async fn write(
        &mut self,
        id: u32,
        handle: SftpHandle,
        offset: u64,
        data: Vec<u8>,
    ) -> Result<SftpStatus, Self::Error> {
        let Some(Open::File(file)) = self.handles.get_mut(handle.as_bytes()) else {
            return Err(StatusCode::Failure);
        };
        file.seek(SeekFrom::Start(offset)).map_err(io_status)?;
        file.write_all(&data).map_err(io_status)?;
        Ok(ok_status(id))
    }

    async fn fsetstat(
        &mut self,
        id: u32,
        _handle: SftpHandle,
        _attrs: FileAttributes,
    ) -> Result<SftpStatus, Self::Error> {
        Ok(ok_status(id))
    }

    async fn close(&mut self, id: u32, handle: SftpHandle) -> Result<SftpStatus, Self::Error> {
        self.handles.remove(handle.as_bytes());
        Ok(ok_status(id))
    }

    async fn opendir(&mut self, id: u32, path: SftpString) -> Result<Handle, Self::Error> {
        let mut files = Vec::new();
        for entry in std::fs::read_dir(self.local(&path)?).map_err(io_status)? {
            let entry = entry.map_err(io_status)?;
            let metadata = entry.metadata().map_err(io_status)?;
            files.push(SftpFile::new(
                entry.file_name().to_string_lossy().into_owned(),
                FileAttributes::from(&metadata),
            ));
        }
        Ok(Handle {
            id,
            handle: self.handle(Open::Dir(Some(files))),
        })
    }

    async fn readdir(&mut self, id: u32, handle: SftpHandle) -> Result<Name, Self::Error> {
        match self.handles.get_mut(handle.as_bytes()) {
            Some(Open::Dir(files)) => match files.take() {
                Some(files) if !files.is_empty() => Ok(Name { id, files }),
                _ => Err(StatusCode::Eof),
            },
            _ => Err(StatusCode::Failure),
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Pipeline, run e ActionCtx de teste

struct Fixture {
    db: Db,
    runner: Runner,
    pipeline: Pipeline,
    integration_id: Id,
    workdir: PathBuf,
    env: HashMap<String, String>,
    _dir: tempfile::TempDir,
}

fn ssh_action(script: &str) -> Action {
    Action {
        name: "Deploy remoto".into(),
        kind: ActionKind::Ssh,
        script: script.into(),
        ..Default::default()
    }
}

fn sftp_action(params: &[(&str, &str)]) -> Action {
    Action {
        name: "Envio".into(),
        kind: ActionKind::Sftp,
        params: params
            .iter()
            .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
            .collect(),
        ..Default::default()
    }
}

fn settings(server: &TestServer, host_key: &str) -> BTreeMap<String, String> {
    [
        ("host", "127.0.0.1".to_owned()),
        ("port", server.port.to_string()),
        ("username", USER.to_owned()),
        ("host_key", host_key.to_owned()),
    ]
    .into_iter()
    .map(|(key, value)| (key.to_owned(), value))
    .collect()
}

fn password() -> BTreeMap<String, String> {
    BTreeMap::from([("password".to_owned(), PASSWORD.to_owned())])
}

fn integration_of(
    settings: BTreeMap<String, String>,
    secrets: BTreeMap<String, String>,
) -> Integration {
    Integration {
        id: 0,
        project_id: None,
        kind: IntegrationKind::Ssh,
        name: "Servidor".into(),
        settings,
        secrets,
        created_at: String::new(),
        updated_at: String::new(),
    }
}

impl Fixture {
    fn new(
        action: Action,
        settings: BTreeMap<String, String>,
        secrets: BTreeMap<String, String>,
    ) -> Fixture {
        let dir = tempfile::tempdir().unwrap();
        let workdir = dir.path().join("repo");
        std::fs::create_dir(&workdir).unwrap();
        let db = Db::open(&dir.path().join("test.sqlite")).unwrap();
        let integration = db
            .create_integration(&IntegrationInput {
                project_id: None,
                kind: IntegrationKind::Ssh,
                name: "Servidor".into(),
                settings,
                secrets,
            })
            .unwrap();
        let mut action = action;
        action.integration_id = Some(integration.id);
        let pipeline = db
            .create_pipeline(&PipelineInput {
                project_id: 1,
                name: "Teste".into(),
                branch: "main".into(),
                trigger: TriggerMode::Manual,
                workdir: workdir.to_str().unwrap().into(),
                env: vec![],
                actions: vec![action],
                on_failure: vec![],
                on_success: vec![],
                on_recovery: vec![],
                on_cancel: vec![],
                ..Default::default()
            })
            .unwrap();
        let env = HashMap::from([
            ("APP".to_owned(), "app".to_owned()),
            ("MSG".to_owned(), "it's".to_owned()),
            ("DEPLOYER_PIPELINE".to_owned(), "Teste".to_owned()),
            ("NAO-VALIDA".to_owned(), "x".to_owned()),
        ]);
        Fixture {
            runner: Runner::new(db.clone(), Events::new()),
            db,
            pipeline,
            integration_id: integration.id,
            workdir,
            env,
            _dir: dir,
        }
    }

    fn integration(&self) -> Integration {
        self.db
            .get_integration(self.integration_id)
            .unwrap()
            .unwrap()
    }

    fn new_run(&self, changes: Option<&Changeset>) -> Run {
        let run = self
            .db
            .create_run(&self.pipeline, "manual", None, None, None)
            .unwrap();
        if let Some(changes) = changes {
            self.db.set_run_changes(run.id, changes, None).unwrap();
        }
        run
    }

    async fn execute(&self, run: &Run, signal: &Notify) -> Option<i32> {
        let integration = self.integration();
        let log = self.runner.step_log(run.id, 0, &[]);
        let ctx = ActionCtx {
            runner: &self.runner,
            run_id: run.id,
            pipeline: &self.pipeline,
            action: &self.pipeline.actions[0],
            env: &self.env,
            log: &log,
            signal,
            integration: Some(&integration),
        };
        self.runner.run_connector(&ctx).await.unwrap()
    }

    /// Roda a acao num run novo e devolve o codigo e o log.
    async fn run(&self, changes: Option<&Changeset>) -> (Option<i32>, Vec<LogLine>) {
        let run = self.new_run(changes);
        let code = self.execute(&run, &Notify::new()).await;
        (code, self.logs(run.id))
    }

    fn logs(&self, run_id: Id) -> Vec<LogLine> {
        self.db.get_logs(run_id, 0, 0).unwrap()
    }

    fn write(&self, rel: &str, content: &[u8]) {
        let path = self.workdir.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, content).unwrap();
    }
}

fn lines<'a>(logs: &'a [LogLine], stream: &str) -> Vec<&'a str> {
    logs.iter()
        .filter(|line| line.stream == stream)
        .map(|line| line.text.as_str())
        .collect()
}

fn has(logs: &[LogLine], stream: &str, needle: &str) -> bool {
    logs.iter()
        .any(|line| line.stream == stream && line.text.contains(needle))
}

fn dump(logs: &[LogLine]) -> String {
    logs.iter()
        .map(|line| format!("[{}] {}", line.stream, line.text))
        .collect::<Vec<_>>()
        .join("\n")
}

// ---------------------------------------------------------------------------------------------
// SSH

#[tokio::test(flavor = "multi_thread")]
async fn ssh_roda_script_pelo_stdin_com_saida_linha_a_linha_e_exit_code() {
    let server = TestServer::start().await;
    let mut action = ssh_action(
        "echo ola\r\nechoerr cuidado\nchunk linha1\\nlin\nchunk ha2\\nsem quebra\nexit 3\necho nunca",
    );
    action.workdir = Some("/srv/${APP}".into());
    let fixture = Fixture::new(action, settings(&server, ""), password());
    let (code, logs) = fixture.run(None).await;
    assert_eq!(code, Some(3), "{}", dump(&logs));
    assert_eq!(
        lines(&logs, "out"),
        ["ola", "linha1", "linha2", "sem quebra"]
    );
    assert_eq!(lines(&logs, "err"), ["cuidado"]);
    assert!(has(
        &logs,
        "sys",
        &format!("Conectando em deploy@127.0.0.1:{}", server.port)
    ));

    let execs = server.execs();
    assert_eq!(execs.len(), 1);
    let (command, stdin) = &execs[0];
    assert_eq!(command, "bash -s");
    assert!(stdin.starts_with("set -e\n"), "{stdin}");
    assert!(stdin.contains("export APP='app'\n"), "{stdin}");
    assert!(stdin.contains("export MSG='it'\\''s'\n"), "{stdin}");
    assert!(
        stdin.contains("export DEPLOYER_PIPELINE='Teste'\n"),
        "{stdin}"
    );
    assert!(!stdin.contains("NAO-VALIDA"), "{stdin}");
    assert!(stdin.contains("cd -- '/srv/app'\n"), "{stdin}");
    assert!(stdin.contains("echo ola\nechoerr cuidado\n"), "{stdin}");
    assert!(!stdin.contains('\r'), "{stdin}");
    assert!(stdin.contains("{ :\necho ola\n"), "{stdin}");
    assert!(stdin.ends_with("echo nunca\n\n} </dev/null\n"), "{stdin}");
}

#[tokio::test(flavor = "multi_thread")]
async fn ssh_comandos_do_script_nao_leem_o_resto_do_script_no_bash_real() {
    if local_bash().is_none() {
        eprintln!("bash local indisponivel: teste pulado");
        return;
    }
    let server = TestServer::start().await;
    server.shared.real_shell.store(true, Ordering::Relaxed);

    // `cat` e `read` sem redirecionamento leem /dev/null, nao as linhas seguintes do script;
    // heredoc continua valendo e `exit` sai do shell com o codigo.
    let script = "cat\necho depois do cat\nread linha || echo sem entrada\n\
                  cat <<FIM\nheredoc $APP\nFIM\nexit 3\necho nunca";
    let fixture = Fixture::new(ssh_action(script), settings(&server, ""), password());
    let (code, logs) = fixture.run(None).await;
    assert_eq!(code, Some(3), "{}", dump(&logs));
    assert_eq!(
        lines(&logs, "out"),
        ["depois do cat", "sem entrada", "heredoc app"],
        "{}",
        dump(&logs)
    );

    // Script so com comentario e script que termina em barra invertida continuam validos.
    for script in ["# nada a fazer", "echo fim \\"] {
        let fixture = Fixture::new(ssh_action(script), settings(&server, ""), password());
        let (code, logs) = fixture.run(None).await;
        assert_eq!(code, Some(0), "{script}: {}", dump(&logs));
        assert!(lines(&logs, "err").is_empty(), "{script}: {}", dump(&logs));
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn ssh_variavel_vazia_ou_inexistente_na_pasta_remota_falha_antes_de_conectar() {
    let server = TestServer::start().await;
    for workdir in ["/srv/${NAO_EXISTE}", "/srv/${VAZIA}/app"] {
        let mut action = ssh_action("echo ok");
        action.workdir = Some(workdir.into());
        let mut fixture = Fixture::new(action, settings(&server, ""), password());
        fixture.env.insert("VAZIA".into(), String::new());
        let (code, logs) = fixture.run(None).await;
        assert_eq!(code, Some(1), "{}", dump(&logs));
        assert!(
            has(&logs, "err", "Em workdir, a variável $"),
            "{}",
            dump(&logs)
        );
    }
    assert!(server.execs().is_empty());
    assert!(server.shared.auths.lock().unwrap().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn ssh_aprende_a_chave_do_servidor_no_primeiro_acesso() {
    let server = TestServer::start().await;
    let fixture = Fixture::new(ssh_action("echo ok"), settings(&server, ""), password());
    let (code, logs) = fixture.run(None).await;
    assert_eq!(code, Some(0), "{}", dump(&logs));
    assert!(server.fingerprint.starts_with("SHA256:"));
    assert_eq!(
        fixture.integration().setting("host_key"),
        server.fingerprint
    );
    assert!(has(
        &logs,
        "sys",
        &format!(
            "Chave do servidor {} gravada na integracao",
            server.fingerprint
        )
    ));

    // Segundo acesso: confere com a gravada e nao grava de novo.
    let (code, logs) = fixture.run(None).await;
    assert_eq!(code, Some(0), "{}", dump(&logs));
    assert!(!has(&logs, "sys", "gravada"));
}

#[tokio::test(flavor = "multi_thread")]
async fn ssh_recusa_chave_do_servidor_diferente() {
    let server = TestServer::start().await;
    let other = ssh::fingerprint(random_key().public_key());
    let fixture = Fixture::new(ssh_action("echo ok"), settings(&server, &other), password());
    let (code, logs) = fixture.run(None).await;
    assert_eq!(code, Some(1));
    assert!(has(&logs, "err", "nao confere"), "{}", dump(&logs));
    assert!(has(&logs, "err", &server.fingerprint), "{}", dump(&logs));
    assert!(server.execs().is_empty());
    assert_eq!(fixture.integration().setting("host_key"), other);
}

#[tokio::test(flavor = "multi_thread")]
async fn ssh_aceita_host_key_como_linha_de_chave_publica() {
    let server = TestServer::start().await;
    let line = format!("127.0.0.1 {}", server.host_public.to_openssh().unwrap());
    let fixture = Fixture::new(ssh_action("echo ok"), settings(&server, &line), password());
    let (code, logs) = fixture.run(None).await;
    assert_eq!(code, Some(0), "{}", dump(&logs));
}

#[tokio::test(flavor = "multi_thread")]
async fn ssh_senha_errada_falha_com_mensagem() {
    let server = TestServer::start().await;
    let fixture = Fixture::new(
        ssh_action("echo ok"),
        settings(&server, ""),
        BTreeMap::from([("password".to_owned(), "senha-errada".to_owned())]),
    );
    let (code, logs) = fixture.run(None).await;
    assert_eq!(code, Some(1));
    assert!(
        has(&logs, "err", "Autenticacao recusada"),
        "{}",
        dump(&logs)
    );
    assert!(server.execs().is_empty());
    // A chave so e gravada depois de autenticar: login recusado nao fixa nada.
    assert_eq!(fixture.integration().setting("host_key"), "");
    assert!(!has(&logs, "sys", "gravada"));
}

#[tokio::test(flavor = "multi_thread")]
async fn ssh_autentica_com_chave_privada() {
    let server = TestServer::start().await;
    // Quebras de linha do Windows (textarea do navegador) tambem servem.
    let pem = server.client_key.to_openssh(LineEnding::CRLF).unwrap();
    let mut action = ssh_action("echo com chave");
    action.shell = Some("sh".into());
    let fixture = Fixture::new(
        action,
        settings(&server, ""),
        BTreeMap::from([("private_key".to_owned(), pem.to_string())]),
    );
    let (code, logs) = fixture.run(None).await;
    assert_eq!(code, Some(0), "{}", dump(&logs));
    assert_eq!(lines(&logs, "out"), ["com chave"]);
    assert_eq!(server.execs()[0].0, "sh -s");
}

#[tokio::test(flavor = "multi_thread")]
async fn ssh_chave_privada_recusada_tenta_a_senha() {
    let server = TestServer::start().await;
    let pem = random_key().to_openssh(LineEnding::LF).unwrap();
    let fixture = Fixture::new(
        ssh_action("echo ok"),
        settings(&server, ""),
        BTreeMap::from([
            ("private_key".to_owned(), pem.to_string()),
            ("password".to_owned(), PASSWORD.to_owned()),
        ]),
    );
    let (code, logs) = fixture.run(None).await;
    assert_eq!(code, Some(0), "{}", dump(&logs));
}

#[tokio::test(flavor = "multi_thread")]
async fn ssh_chave_privada_invalida_explica() {
    let server = TestServer::start().await;
    let fixture = Fixture::new(
        ssh_action("echo ok"),
        settings(&server, ""),
        BTreeMap::from([("private_key".to_owned(), "isto nao e uma chave".to_owned())]),
    );
    let (code, logs) = fixture.run(None).await;
    assert_eq!(code, Some(1));
    assert!(has(&logs, "err", "Chave privada da integracao invalida"));
}

#[tokio::test(flavor = "multi_thread")]
async fn ssh_shell_nao_suportado() {
    let server = TestServer::start().await;
    let mut action = ssh_action("echo ok");
    action.shell = Some("pwsh".into());
    let fixture = Fixture::new(action, settings(&server, ""), password());
    let (code, logs) = fixture.run(None).await;
    assert_eq!(code, Some(1));
    assert!(has(&logs, "err", "use bash ou sh"));
    assert!(server.execs().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn ssh_tempo_limite_fora_do_intervalo_executa_sem_panic() {
    let server = TestServer::start().await;
    let mut action = ssh_action("echo ok");
    action.timeout_secs = Some(u64::MAX);
    let fixture = Fixture::new(action, settings(&server, ""), password());
    let (code, logs) = fixture.run(None).await;
    assert_eq!(code, Some(0), "{}", dump(&logs));
    assert_eq!(lines(&logs, "out"), ["ok"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn ssh_tempo_limite_devolve_124() {
    let server = TestServer::start().await;
    server.shared.stop_on_term.store(true, Ordering::Relaxed);
    let mut action = ssh_action("echo antes\nsleep 30\necho depois");
    action.timeout_secs = Some(1);
    let fixture = Fixture::new(action, settings(&server, ""), password());
    let started = std::time::Instant::now();
    let (code, logs) = fixture.run(None).await;
    assert!(started.elapsed() < Duration::from_secs(10));
    assert_eq!(code, Some(124), "{}", dump(&logs));
    assert_eq!(lines(&logs, "out"), ["antes"]);
    assert!(has(&logs, "sys", "Tempo limite de 1 s atingido"));
    assert!(matches!(
        server.shared.signals.lock().unwrap().as_slice(),
        [russh::Sig::TERM]
    ));
}

#[tokio::test(flavor = "multi_thread")]
async fn ssh_cancelamento_fecha_e_devolve_none() {
    let server = TestServer::start().await;
    let fixture = Fixture::new(
        ssh_action("echo iniciou\nsleep 30\necho nunca"),
        settings(&server, ""),
        password(),
    );
    let run = fixture.new_run(None);
    let signal = Notify::new();
    let started = std::time::Instant::now();
    let cancel = async {
        while !has(&fixture.logs(run.id), "out", "iniciou") {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        signal.notify_one();
    };
    let (code, ()) = tokio::time::timeout(Duration::from_secs(20), async {
        tokio::join!(fixture.execute(&run, &signal), cancel)
    })
    .await
    .unwrap();
    assert_eq!(code, None);
    assert!(started.elapsed() >= Duration::from_secs(5));
    assert!(started.elapsed() < Duration::from_secs(10));
    assert!(matches!(
        server.shared.signals.lock().unwrap().as_slice(),
        [russh::Sig::TERM, russh::Sig::KILL]
    ));
    let logs = fixture.logs(run.id);
    assert!(!has(&logs, "out", "nunca"));
    assert!(!has(&logs, "sys", "Cancelado"));
}

#[tokio::test(flavor = "multi_thread")]
async fn ssh_sem_integracao_falha() {
    let fixture = Fixture::new(ssh_action("echo ok"), BTreeMap::new(), BTreeMap::new());
    let run = fixture.new_run(None);
    let log = fixture.runner.step_log(run.id, 0, &[]);
    let signal = Notify::new();
    let ctx = ActionCtx {
        runner: &fixture.runner,
        run_id: run.id,
        pipeline: &fixture.pipeline,
        action: &fixture.pipeline.actions[0],
        env: &fixture.env,
        log: &log,
        signal: &signal,
        integration: None,
    };
    assert_eq!(fixture.runner.run_connector(&ctx).await.unwrap(), Some(1));
    assert!(has(&fixture.logs(run.id), "err", "Escolha uma integracao"));
}

#[tokio::test(flavor = "multi_thread")]
async fn ssh_pelo_runner_do_inicio_ao_fim() {
    let server = TestServer::start().await;
    let fixture = Fixture::new(ssh_action("echo pronto"), settings(&server, ""), password());
    let run = fixture
        .runner
        .start(
            fixture.pipeline.clone(),
            TriggerInfo {
                trigger: "manual".into(),
                ..TriggerInfo::default()
            },
        )
        .await
        .unwrap();
    let run = tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            let run = fixture.db.get_run(run.id).unwrap().unwrap();
            if run.status.is_final() {
                break run;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .unwrap();
    let logs = fixture.logs(run.id);
    assert_eq!(run.status, Status::Success, "{}", dump(&logs));
    assert_eq!(run.steps[0].exit_code, Some(0));
    assert!(has(&logs, "out", "pronto"));
    assert!(logs.iter().all(|line| !line.text.contains(PASSWORD)));
}

#[tokio::test(flavor = "multi_thread")]
async fn ssh_testar_conexao() {
    let server = TestServer::start().await;
    // Sem chave confiada: so o handshake. Nenhuma credencial vai ao servidor (nem errada).
    for secrets in [
        password(),
        BTreeMap::from([("password".to_owned(), "senha-errada".to_owned())]),
    ] {
        let result = ssh::test(&integration_of(settings(&server, ""), secrets))
            .await
            .unwrap();
        assert!(!result.ok);
        assert!(
            result.message.contains("Nenhuma credencial foi enviada"),
            "{}",
            result.message
        );
        assert!(result.message.contains(&server.fingerprint));
        assert_eq!(
            result.host_key.as_deref(),
            Some(server.fingerprint.as_str())
        );
    }
    assert!(server.shared.auths.lock().unwrap().is_empty());
    assert!(server.execs().is_empty());

    // Confiada a chave ("Confiar nesta chave"), o teste autentica e roda o uname.
    let result = ssh::test(&integration_of(
        settings(&server, &server.fingerprint),
        password(),
    ))
    .await
    .unwrap();
    assert!(result.ok, "{}", result.message);
    assert_eq!(
        result.message,
        "Conectado em 127.0.0.1 como deploy (TesteOS 1.0 x86_64)"
    );
    assert_eq!(
        result.host_key.as_deref(),
        Some(server.fingerprint.as_str())
    );
    assert_eq!(server.execs()[0].0, "uname -srm 2>/dev/null || ver");

    let other = ssh::fingerprint(random_key().public_key());
    let result = ssh::test(&integration_of(settings(&server, &other), password()))
        .await
        .unwrap();
    assert!(!result.ok);
    assert!(result.message.contains("nao confere"), "{}", result.message);
    assert_eq!(
        result.host_key.as_deref(),
        Some(server.fingerprint.as_str())
    );

    let result = ssh::test(&integration_of(
        settings(&server, &server.fingerprint),
        BTreeMap::from([("password".to_owned(), "senha-errada".to_owned())]),
    ))
    .await
    .unwrap();
    assert!(!result.ok);
    assert!(
        result.message.contains("Autenticacao recusada"),
        "{}",
        result.message
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn ssh_testar_conexao_sem_servidor() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    drop(listener);
    let mut settings = BTreeMap::from([
        ("host".to_owned(), "127.0.0.1".to_owned()),
        ("username".to_owned(), USER.to_owned()),
    ]);
    settings.insert("port".into(), port.to_string());
    let result = ssh::test(&integration_of(settings, password()))
        .await
        .unwrap();
    assert!(!result.ok);
    assert!(
        result.message.contains("Falha ao conectar"),
        "{}",
        result.message
    );
    assert_eq!(result.host_key, None);

    let result = ssh::test(&integration_of(BTreeMap::new(), password()))
        .await
        .unwrap();
    assert!(!result.ok);
    assert!(result.message.contains("host"), "{}", result.message);
}

// ---------------------------------------------------------------------------------------------
// SFTP

fn sample_tree(fixture: &Fixture) -> Vec<u8> {
    let big: Vec<u8> = (0..200_000u32).map(|i| (i % 251) as u8).collect();
    fixture.write("index.php", b"<?php echo 1;");
    fixture.write("src/app.js", b"console.log(1)");
    fixture.write("src/deep/x/y.txt", b"fundo");
    fixture.write("logs/debug.log", b"ignorado");
    fixture.write("a.log", b"ignorado");
    fixture.write(".git/config", b"[core]");
    fixture.write("big.bin", &big);
    big
}

#[tokio::test(flavor = "multi_thread")]
async fn sftp_envio_completo_cria_pastas_ignora_e_aplica_chmod() {
    let server = TestServer::start().await;
    let fixture = Fixture::new(
        sftp_action(&[
            ("target", "/var/www/${APP}/"),
            ("changed_only", "false"),
            ("ignore", "*.log\nlogs/\n"),
            ("chmod_files", "644"),
            ("chmod_dirs", "0755"),
        ]),
        settings(&server, ""),
        password(),
    );
    let big = sample_tree(&fixture);
    let (code, logs) = fixture.run(None).await;
    assert_eq!(code, Some(0), "{}", dump(&logs));
    assert_eq!(
        server.read("var/www/app/index.php").as_deref(),
        Some("<?php echo 1;")
    );
    assert_eq!(
        server.read("var/www/app/src/deep/x/y.txt").as_deref(),
        Some("fundo")
    );
    assert_eq!(
        std::fs::read(server.path("var/www/app/big.bin")).unwrap(),
        big
    );
    assert!(!server.path("var/www/app/logs").exists());
    assert!(!server.path("var/www/app/a.log").exists());
    assert!(!server.path("var/www/app/.git").exists());
    assert!(has(&logs, "out", "+ src/deep/x/y.txt"));
    assert!(
        has(&logs, "sys", "4 enviados, 0 apagados, 2 ignorados em "),
        "{}",
        dump(&logs)
    );
    let chmods = server.shared.chmods.lock().unwrap().clone();
    assert!(chmods.iter().any(|(path, mode)| {
        path.starts_with("var/www/app/.deployer-") && path.ends_with(".tmp") && *mode == 0o644
    }));
    for dir in ["var/www/app", "var/www/app/src/deep/x"] {
        assert!(std::fs::read_dir(server.path(dir)).unwrap().all(|entry| {
            !entry
                .unwrap()
                .file_name()
                .to_string_lossy()
                .ends_with(".tmp")
        }));
    }
    assert!(chmods.contains(&("var/www/app/src/deep".into(), 0o755)));
    assert!(chmods.contains(&("var".into(), 0o755)));
}

#[tokio::test(flavor = "multi_thread")]
async fn sftp_so_mudancas_envia_alterados_e_apaga_removidos() {
    let server = TestServer::start().await;
    let fixture = Fixture::new(
        sftp_action(&[
            ("source", "public"),
            ("target", "site"),
            ("ignore", "*.log"),
        ]),
        settings(&server, ""),
        password(),
    );
    fixture.write("public/index.php", b"index antigo");
    fixture.write("public/removido.txt", b"velho");
    fixture.write("public/antigo/nome.txt", b"nome antigo");
    fixture.write("public/nao-mudou.txt", b"igual");
    // Gerado no build (fora do git): tambem entra na comparacao.
    fixture.write("public/vendor/lib.php", b"gerado");
    fixture.write("README.md", b"fora da origem");
    let (code, logs) = fixture.run(None).await;
    assert_eq!(code, Some(0), "{}", dump(&logs));
    assert!(has(&logs, "sys", "Primeiro envio para este destino"));
    assert!(
        has(&logs, "sys", "5 enviados, 0 apagados, 0 ignorados em "),
        "{}",
        dump(&logs)
    );

    fixture.write("public/index.php", b"novo index");
    fixture.write("public/novo.txt", b"novo");
    std::fs::remove_file(fixture.workdir.join("public/removido.txt")).unwrap();
    std::fs::remove_dir_all(fixture.workdir.join("public/antigo")).unwrap();
    fixture.write("public/sub/renomeado.txt", b"nome antigo");
    fixture.write("public/debug.log", b"log");
    // Regravado com o mesmo conteudo: nao reenvia.
    fixture.write("public/vendor/lib.php", b"gerado");
    // Arquivo que o deployer nunca enviou fica no servidor.
    server.write("site/manter.txt", "fica");

    let (code, logs) = fixture.run(None).await;
    assert_eq!(code, Some(0), "{}", dump(&logs));
    assert!(
        has(
            &logs,
            "sys",
            "Enviando só o que mudou desde o último envio (há pouco, execução #1)"
        ),
        "{}",
        dump(&logs)
    );
    assert_eq!(server.read("site/index.php").as_deref(), Some("novo index"));
    assert_eq!(server.read("site/novo.txt").as_deref(), Some("novo"));
    assert_eq!(
        server.read("site/sub/renomeado.txt").as_deref(),
        Some("nome antigo")
    );
    assert_eq!(server.read("site/removido.txt"), None);
    assert!(!server.path("site/antigo").exists());
    assert_eq!(server.read("site/manter.txt").as_deref(), Some("fica"));
    assert_eq!(server.read("site/nao-mudou.txt").as_deref(), Some("igual"));
    assert_eq!(server.read("site/debug.log"), None);
    assert_eq!(server.read("site/README.md"), None);
    assert!(has(&logs, "out", "- removido.txt"));
    assert!(has(&logs, "out", "- antigo/"));
    assert!(!has(&logs, "out", "+ nao-mudou.txt"));
    assert!(!has(&logs, "out", "+ vendor/lib.php"));
    assert!(has(&logs, "sys", "2 arquivo(s) iguais ao último envio"));
    assert!(
        has(&logs, "sys", "3 enviados, 2 apagados, 1 ignorados em "),
        "{}",
        dump(&logs)
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn sftp_destino_novo_ou_esquecido_envia_tudo() {
    let server = TestServer::start().await;
    let fixture = Fixture::new(
        sftp_action(&[("target", "/site")]),
        settings(&server, ""),
        password(),
    );
    fixture.write("a.txt", b"a");
    fixture.write("b/c.txt", b"c");

    let (code, logs) = fixture.run(None).await;
    assert_eq!(code, Some(0), "{}", dump(&logs));
    assert!(has(&logs, "sys", "Primeiro envio para este destino"));
    assert_eq!(server.read("site/b/c.txt").as_deref(), Some("c"));

    let (code, logs) = fixture.run(None).await;
    assert_eq!(code, Some(0), "{}", dump(&logs));
    assert!(
        has(&logs, "sys", "Nenhum arquivo para enviar"),
        "{}",
        dump(&logs)
    );

    let targets = fixture.db.list_targets(fixture.pipeline.id).unwrap();
    assert_eq!(targets.len(), 1);
    assert_eq!(targets[0].kind, "sftp");
    assert_eq!(targets[0].target, "Servidor:/site");
    assert_eq!(targets[0].files, 2);
    assert_eq!(targets[0].run_number, Some(2));

    // Alguem limpou o servidor: "Enviar tudo na proxima".
    std::fs::remove_dir_all(server.path("site")).unwrap();
    assert!(
        fixture
            .db
            .forget_target(fixture.pipeline.id, targets[0].id)
            .unwrap()
    );
    let (code, logs) = fixture.run(None).await;
    assert_eq!(code, Some(0), "{}", dump(&logs));
    assert!(has(&logs, "sys", "Primeiro envio para este destino"));
    assert_eq!(server.read("site/a.txt").as_deref(), Some("a"));
    assert_eq!(server.read("site/b/c.txt").as_deref(), Some("c"));
}

#[tokio::test(flavor = "multi_thread")]
async fn sftp_trocar_porta_da_integracao_envia_tudo_para_o_novo_servidor() {
    let first = TestServer::start().await;
    let second = TestServer::start().await;
    let fixture = Fixture::new(
        sftp_action(&[("target", "/site")]),
        settings(&first, ""),
        password(),
    );
    fixture.write("a.txt", b"a");
    let (code, logs) = fixture.run(None).await;
    assert_eq!(code, Some(0), "{}", dump(&logs));
    assert_eq!(first.read("site/a.txt").as_deref(), Some("a"));

    let integration = fixture.integration();
    fixture
        .db
        .update_integration(
            integration.id,
            &IntegrationInput {
                project_id: integration.project_id,
                kind: integration.kind,
                name: integration.name,
                settings: settings(&second, ""),
                secrets: integration.secrets,
            },
        )
        .unwrap()
        .unwrap();

    let (code, logs) = fixture.run(None).await;
    assert_eq!(code, Some(0), "{}", dump(&logs));
    assert!(has(&logs, "sys", "Primeiro envio para este destino"));
    assert_eq!(second.read("site/a.txt").as_deref(), Some("a"));
}

#[tokio::test(flavor = "multi_thread")]
async fn sftp_delete_removed_apaga_o_que_saiu_da_origem() {
    let server = TestServer::start().await;
    let fixture = Fixture::new(
        sftp_action(&[
            ("target", "/site"),
            ("changed_only", "false"),
            ("delete_removed", "true"),
            ("ignore", "storage/\n.env"),
        ]),
        settings(&server, ""),
        password(),
    );
    fixture.write("index.php", b"novo");
    fixture.write("src/app.js", b"app");
    server.write("site/index.php", "velho");
    server.write("site/velho.txt", "sai");
    server.write("site/pasta-velha/a.txt", "sai");
    server.write("site/pasta-velha/b/c.txt", "sai");
    server.write("site/src/removido.js", "sai");
    server.write("site/storage/upload.jpg", "fica");
    server.write("site/.env", "fica");

    let (code, logs) = fixture.run(None).await;
    assert_eq!(code, Some(0), "{}", dump(&logs));
    assert_eq!(server.read("site/index.php").as_deref(), Some("novo"));
    assert_eq!(server.read("site/src/app.js").as_deref(), Some("app"));
    assert_eq!(server.read("site/velho.txt"), None);
    assert_eq!(server.read("site/src/removido.js"), None);
    assert!(!server.path("site/pasta-velha").exists());
    assert_eq!(
        server.read("site/storage/upload.jpg").as_deref(),
        Some("fica")
    );
    assert_eq!(server.read("site/.env").as_deref(), Some("fica"));
    assert!(has(&logs, "out", "- pasta-velha/b/"));
    // velho.txt, removido.js, a.txt, c.txt, pasta-velha/b/ e pasta-velha/
    assert!(
        has(&logs, "sys", "2 enviados, 6 apagados, 0 ignorados em "),
        "{}",
        dump(&logs)
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn sftp_falha_num_arquivo_mostra_o_caminho() {
    let server = TestServer::start().await;
    let fixture = Fixture::new(
        sftp_action(&[("target", "site"), ("changed_only", "false")]),
        settings(&server, ""),
        password(),
    );
    fixture.write("a.txt", b"a");
    fixture.write("index.php", b"x");
    // No servidor, index.php e uma pasta: o envio desse arquivo falha.
    std::fs::create_dir_all(server.path("site/index.php")).unwrap();
    let (code, logs) = fixture.run(None).await;
    assert_eq!(code, Some(1), "{}", dump(&logs));
    assert!(has(&logs, "err", "Falha em index.php"), "{}", dump(&logs));
    assert!(has(&logs, "out", "+ a.txt"));
    assert!(
        std::fs::read_dir(server.path("site"))
            .unwrap()
            .all(|entry| {
                !entry
                    .unwrap()
                    .file_name()
                    .to_string_lossy()
                    .ends_with(".tmp")
            })
    );
    // Envio com falha nao grava o registro: o proximo repete tudo.
    assert!(
        fixture
            .db
            .list_targets(fixture.pipeline.id)
            .unwrap()
            .is_empty()
    );
}

fn no_temp_files(server: &TestServer, dir: &str) {
    let names: Vec<String> = std::fs::read_dir(server.path(dir))
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert!(
        names.iter().all(|name| !name.ends_with(".tmp")),
        "{names:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn sftp_sem_posix_rename_troca_o_arquivo_existente_e_devolve_o_antigo_se_falhar() {
    let server = TestServer::start().await;
    let fixture = Fixture::new(
        sftp_action(&[("target", "site"), ("changed_only", "false")]),
        settings(&server, ""),
        password(),
    );
    fixture.write("index.php", b"novo");
    server.write("site/index.php", "velho");

    // O temporario nao entra no lugar: a copia do antigo volta e o temporario e apagado.
    *server.shared.fail_rename_to.lock().unwrap() = Some("site/index.php".into());
    let (code, logs) = fixture.run(None).await;
    assert_eq!(code, Some(1), "{}", dump(&logs));
    assert!(has(&logs, "err", "Falha ao publicar"), "{}", dump(&logs));
    assert!(
        !has(&logs, "err", "o arquivo antigo ficou em"),
        "{}",
        dump(&logs)
    );
    assert_eq!(server.read("site/index.php").as_deref(), Some("velho"));
    no_temp_files(&server, "site");

    // Sem falha: o antigo vira copia, o novo entra no lugar e a copia some (o rename do SFTP v3
    // do servidor de teste recusa destino existente, como o OpenSSH sem posix-rename).
    let (code, logs) = fixture.run(None).await;
    assert_eq!(code, Some(0), "{}", dump(&logs));
    assert_eq!(server.read("site/index.php").as_deref(), Some("novo"));
    no_temp_files(&server, "site");
}

#[tokio::test(flavor = "multi_thread")]
async fn sftp_recusa_destino_com_parent_dir_variavel_vazia_e_apagar_na_raiz() {
    let server = TestServer::start().await;
    let delete = [("changed_only", "false"), ("delete_removed", "true")];
    let cases: Vec<(Vec<(&str, &str)>, &str)> = vec![
        (vec![("target", "/var/www/../../etc")], "tem \"..\""),
        (vec![("target", "site\\..\\..\\etc")], "tem \"..\""),
        (
            vec![("target", "/var/www/${NAO_EXISTE}")],
            "Em target, a variável ${NAO_EXISTE}",
        ),
        (
            vec![("source", "${NAO_EXISTE}"), ("target", "/site")],
            "Em source, a variável ${NAO_EXISTE}",
        ),
        (
            [vec![("target", "/")], delete.to_vec()].concat(),
            "apagaria a raiz",
        ),
        (
            [vec![("target", "${VAZIA}/.")], delete.to_vec()].concat(),
            "Em target, a variável ${VAZIA}",
        ),
        (
            [vec![("target", "./")], delete.to_vec()].concat(),
            "apagaria a raiz",
        ),
        (
            [vec![("target", "~")], delete.to_vec()].concat(),
            "apagaria a raiz",
        ),
    ];
    for (params, message) in cases {
        let mut fixture = Fixture::new(sftp_action(&params), settings(&server, ""), password());
        fixture.env.insert("VAZIA".into(), String::new());
        fixture.write("a.txt", b"a");
        let (code, logs) = fixture.run(None).await;
        assert_eq!(code, Some(1), "{params:?}: {}", dump(&logs));
        assert!(has(&logs, "err", message), "{params:?}: {}", dump(&logs));
    }
    assert!(server.shared.auths.lock().unwrap().is_empty());

    // Nome de arquivo com "\" (possivel fora do Windows) sairia da pasta num servidor Windows.
    #[cfg(unix)]
    {
        let fixture = Fixture::new(
            sftp_action(&[("target", "/site"), ("changed_only", "false")]),
            settings(&server, ""),
            password(),
        );
        fixture.write("ok.txt", b"ok");
        fixture.write("..\\..\\web.config", b"x");
        let (code, logs) = fixture.run(None).await;
        assert_eq!(code, Some(1), "{}", dump(&logs));
        assert!(has(&logs, "err", "Recusado: o caminho"), "{}", dump(&logs));
        assert_eq!(server.read("site/ok.txt"), None);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn sftp_valida_parametros_e_respeita_cancelamento() {
    let server = TestServer::start().await;
    let fixture = Fixture::new(sftp_action(&[]), settings(&server, ""), password());
    let (code, logs) = fixture.run(None).await;
    assert_eq!(code, Some(1));
    assert!(has(&logs, "err", "Informe a pasta de destino"));

    let fixture = Fixture::new(
        sftp_action(&[("target", "site"), ("chmod_files", "abc")]),
        settings(&server, ""),
        password(),
    );
    let (code, logs) = fixture.run(None).await;
    assert_eq!(code, Some(1));
    assert!(has(&logs, "err", "Permissao invalida em chmod_files"));

    let fixture = Fixture::new(
        sftp_action(&[("target", "site"), ("changed_only", "false")]),
        settings(&server, ""),
        password(),
    );
    fixture.write("a.txt", b"a");
    let run = fixture.new_run(None);
    let signal = Notify::new();
    signal.notify_one();
    assert_eq!(fixture.execute(&run, &signal).await, None);
    assert_eq!(server.read("site/a.txt"), None);
}

#[tokio::test(flavor = "multi_thread")]
async fn ssh_coleta_env_remoto_depois_de_exit_nao_zero() {
    let server = TestServer::start().await;
    let mut fixture = Fixture::new(
        ssh_action("env_append VERSAO=1.2.3\nexit 7"),
        settings(&server, ""),
        password(),
    );
    let path = fixture.workdir.join("env");
    std::fs::write(&path, "LOCAL=1\n").unwrap();
    fixture
        .env
        .insert("DEPLOYER_ENV_FILE".into(), path.to_str().unwrap().into());

    let (code, logs) = fixture.run(None).await;
    assert_eq!(code, Some(7), "{}", dump(&logs));
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        "LOCAL=1\nVERSAO=1.2.3\n"
    );
    let execs = server.execs();
    assert_eq!(execs.len(), 2);
    assert!(
        execs[0]
            .1
            .contains("(umask 077; set -C; : > '/tmp/deployer-env-")
    );
    assert!(execs[1].0.contains("; rm -f '/tmp/deployer-env-"));
    assert!(std::fs::read_dir(server.path("")).unwrap().next().is_none());
}

#[tokio::test(flavor = "multi_thread")]
async fn ssh_tofu_nao_substitui_chave_gravada_por_outro_run() {
    let server = TestServer::start().await;
    let fixture = Fixture::new(ssh_action("echo ok"), settings(&server, " "), password());
    let first = ssh::fingerprint(random_key().public_key());
    let stale = fixture.integration();
    assert_eq!(
        fixture
            .db
            .pin_integration_host_key(stale.id, &first)
            .unwrap(),
        first
    );

    let run = fixture.new_run(None);
    let log = fixture.runner.step_log(run.id, 0, &[]);
    let ctx = ActionCtx {
        runner: &fixture.runner,
        run_id: run.id,
        pipeline: &fixture.pipeline,
        action: &fixture.pipeline.actions[0],
        env: &fixture.env,
        log: &log,
        signal: &Notify::new(),
        integration: Some(&stale),
    };
    assert_eq!(fixture.runner.run_connector(&ctx).await.unwrap(), Some(1));
    assert!(has(&fixture.logs(run.id), "err", "nao confere"));
    assert!(server.execs().is_empty());
    assert_eq!(fixture.integration().setting("host_key"), first);
}

pub(super) fn test_symlink(target: &Path, link: &Path, dir: bool) -> bool {
    #[cfg(unix)]
    let result = {
        let _ = dir;
        std::os::unix::fs::symlink(target, link)
    };
    #[cfg(windows)]
    let result = if dir {
        std::os::windows::fs::symlink_dir(target, link)
    } else {
        std::os::windows::fs::symlink_file(target, link)
    };
    if let Err(error) = result {
        #[cfg(windows)]
        {
            eprintln!("Teste pulado: nao foi possivel criar symlink: {error}");
            return false;
        }
        #[cfg(unix)]
        panic!("Falha ao criar symlink: {error}");
    }
    true
}

#[tokio::test(flavor = "multi_thread")]
async fn sftp_so_envia_links_locais_para_arquivos_da_origem() {
    let server = TestServer::start().await;
    let fixture = Fixture::new(
        sftp_action(&[("target", "site")]),
        settings(&server, ""),
        password(),
    );
    fixture.write("origem/arquivo.txt", b"dentro");
    let outside = fixture.workdir.parent().unwrap().join("fora.txt");
    std::fs::write(&outside, "fora").unwrap();
    if !test_symlink(&outside, &fixture.workdir.join("fora.txt"), false)
        || !test_symlink(
            &fixture.workdir.join("origem/arquivo.txt"),
            &fixture.workdir.join("dentro.txt"),
            false,
        )
        || !test_symlink(
            &fixture.workdir.join("origem"),
            &fixture.workdir.join("pasta"),
            true,
        )
    {
        return;
    }

    // Primeiro envio completo e depois o incremental: os links seguem a mesma regra.
    for _ in 0..2 {
        let (code, logs) = fixture.run(None).await;
        assert_eq!(code, Some(0), "{}", dump(&logs));
        assert!(has(
            &logs,
            "sys",
            "ignorado (link para fora da origem): fora.txt"
        ));
        assert!(has(&logs, "sys", "2 ignorados em "));
        assert_eq!(server.read("site/dentro.txt").as_deref(), Some("dentro"));
        assert_eq!(server.read("site/fora.txt"), None);
        assert!(!server.path("site/pasta").exists());
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn sftp_delete_removed_mantem_links_remotos_e_seus_destinos() {
    let server = TestServer::start().await;
    let fixture = Fixture::new(
        sftp_action(&[
            ("target", "/site"),
            ("changed_only", "false"),
            ("delete_removed", "true"),
        ]),
        settings(&server, ""),
        password(),
    );
    fixture.write("storage/novo.txt", b"novo");
    server.write("shared/upload.jpg", "fica");
    server.write("site/velho.txt", "sai");
    if !test_symlink(&server.path("shared"), &server.path("site/storage"), true)
        || !test_symlink(
            &server.path("shared/upload.jpg"),
            &server.path("site/upload.jpg"),
            false,
        )
    {
        return;
    }

    let (code, logs) = fixture.run(None).await;
    assert_eq!(code, Some(0), "{}", dump(&logs));
    assert!(has(&logs, "sys", "2 link(s) remoto(s) mantido(s)"));
    assert_eq!(server.read("shared/upload.jpg").as_deref(), Some("fica"));
    assert_eq!(server.read("shared/novo.txt").as_deref(), Some("novo"));
    assert_eq!(server.read("site/upload.jpg").as_deref(), Some("fica"));
    assert_eq!(server.read("site/velho.txt"), None);
}

#[tokio::test]
async fn ssh_testar_conexao_mascara_segredo_multilinha() {
    let secret = "linha-privada-com-mais-de-16-caracteres";
    let multiline = format!("curta\n{secret}");
    let fixture = Fixture::new(
        ssh_action("echo ok"),
        [
            ("host".into(), "localhost".into()),
            ("username".into(), USER.into()),
        ]
        .into(),
        [("password".into(), multiline.clone())].into(),
    );

    for presented in [multiline.as_str(), secret] {
        let mut integration = fixture.integration();
        integration
            .settings
            .insert("host_key".into(), presented.into());
        let result = fixture.runner.test_integration(&integration).await.unwrap();
        assert!(!result.ok);
        assert!(!result.message.contains(presented));
        assert!(result.message.contains("***"));
    }
}
