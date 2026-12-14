//! Testes do FTP contra um servidor em processo (libunftp + unftp-sbe-fs numa pasta
//! temporaria, 127.0.0.1, usuario e senha de teste; FTPS explicito com certificado autoassinado do rcgen).
//! Integracao (Testar conexao) e a acao ftp de ponta a ponta (pipeline, run e log de verdade).

use super::{ActionCtx, ftp};
use crate::infra::Id;
use crate::infra::db::Db;
use crate::infra::events::Events;
use crate::integrations::{Integration, IntegrationInput, IntegrationKind, TestResult};
use crate::pipelines::{Action, ActionKind, Pipeline, PipelineInput, TriggerMode};
use crate::runs::runner::Runner;
use crate::runs::{LogLine, Run};
use libunftp::notification::{DataEvent, DataListener, EventMeta};
use libunftp::options::{ActivePassiveMode, FtpsRequired};
use rcgen::{CertifiedKey, KeyPair, generate_simple_self_signed};
use rustls::pki_types::PrivatePkcs8KeyDer;
use std::collections::{BTreeMap, HashMap};
use std::future::pending;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;
use tokio::sync::Notify;
use tokio::task::JoinHandle;
use unftp_core::auth::{AuthenticationError, Authenticator, Credentials, Principal};

const USER: &str = "deploy";
pub(super) const PASSWORD: &str = "senha-falsa-de-teste-ftp";

#[derive(Debug)]
struct TestAuth(Arc<Mutex<Vec<String>>>);

#[async_trait::async_trait]
impl Authenticator for TestAuth {
    async fn authenticate(
        &self,
        username: &str,
        creds: &Credentials,
    ) -> Result<Principal, AuthenticationError> {
        self.0.lock().unwrap().push(username.into());
        if username == USER && creds.password.as_deref() == Some(PASSWORD) {
            Ok(Principal {
                username: username.into(),
            })
        } else {
            Err(AuthenticationError::BadPassword)
        }
    }
}

/// Eventos de dados do servidor: "put {caminho}" (STOR) e "rename {de} -> {para}".
#[derive(Debug)]
struct EventLog(Arc<Mutex<Vec<String>>>);

#[async_trait::async_trait]
impl DataListener for EventLog {
    async fn receive_data_event(&self, event: DataEvent, _meta: EventMeta) {
        let text = match event {
            DataEvent::Put { path, .. } => format!("put {path}"),
            DataEvent::Renamed { from, to } => format!("rename {from} -> {to}"),
            _ => return,
        };
        self.0.lock().unwrap().push(text);
    }
}

struct FtpServer {
    port: u16,
    root: TempDir,
    logins: Arc<Mutex<Vec<String>>>,
    events: Arc<Mutex<Vec<String>>>,
    task: JoinHandle<()>,
    _certs: Option<TempDir>,
}

fn test_cert() -> CertifiedKey<KeyPair> {
    generate_simple_self_signed(vec!["localhost".into(), "127.0.0.1".into()]).unwrap()
}

impl FtpServer {
    async fn start(tls: bool) -> Self {
        Self::with_mode(tls, ActivePassiveMode::PassiveOnly).await
    }

    async fn with_mode(tls: bool, mode: ActivePassiveMode) -> Self {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().to_owned();
        let logins = Arc::new(Mutex::new(Vec::new()));
        let events = Arc::new(Mutex::new(Vec::new()));
        let mut builder = libunftp::ServerBuilder::with_authenticator(
            Box::new(move || unftp_sbe_fs::Filesystem::new(path.clone()).unwrap()),
            Arc::new(TestAuth(logins.clone())),
        )
        .active_passive_mode(mode)
        .notify_data(EventLog(events.clone()));
        let certs = if tls {
            let dir = tempfile::tempdir().unwrap();
            let CertifiedKey { cert, signing_key } = test_cert();
            let cert_path = dir.path().join("cert.pem");
            let key_path = dir.path().join("key.pem");
            std::fs::write(&cert_path, cert.pem()).unwrap();
            std::fs::write(&key_path, signing_key.serialize_pem()).unwrap();
            builder = builder
                .ftps(cert_path, key_path)
                .ftps_required(FtpsRequired::All, FtpsRequired::All);
            Some(dir)
        } else {
            None
        };
        let server = builder.build().unwrap();
        let (listener, port) = listen().await;
        let task =
            tokio::spawn(async move { server.listen_with_listener(listener).await.unwrap() });
        Self {
            port,
            root,
            logins,
            events,
            task,
            _certs: certs,
        }
    }

    fn path(&self, rel: &str) -> PathBuf {
        self.root.path().join(rel)
    }

    fn read(&self, rel: &str) -> Option<String> {
        std::fs::read_to_string(self.path(rel)).ok()
    }

    fn write(&self, rel: &str, content: &str) {
        let path = self.path(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, content).unwrap();
    }

    fn logins(&self) -> Vec<String> {
        self.logins.lock().unwrap().clone()
    }

    /// Eventos de dados ate agora. Eles chegam assincronos: espera (ate 2 s) a contagem parar
    /// de crescer por 100 ms.
    async fn events(&self) -> Vec<String> {
        let started = Instant::now();
        let mut last = self.events.lock().unwrap().len();
        let mut stable = 0;
        while stable < 5 && started.elapsed() < Duration::from_secs(2) {
            tokio::time::sleep(Duration::from_millis(20)).await;
            let now = self.events.lock().unwrap().len();
            stable = if now == last { stable + 1 } else { 0 };
            last = now;
        }
        self.events.lock().unwrap().clone()
    }

    /// Nomes da pasta (sem os temporarios .deployer-*.tmp nao sobra nada de envio pela metade).
    fn temp_files(&self, rel: &str) -> Vec<String> {
        std::fs::read_dir(self.path(rel))
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|name| name.ends_with(".tmp"))
            .collect()
    }
}

impl Drop for FtpServer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

pub(super) async fn listen() -> (TcpListener, u16) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    (listener, port)
}

pub(super) fn ftp_integration(
    port: u16,
    tls: &str,
    extra: &[(&str, &str)],
    password: &str,
) -> Integration {
    let mut settings = BTreeMap::from([
        ("host".into(), "127.0.0.1".into()),
        ("port".into(), port.to_string()),
        ("username".into(), USER.into()),
    ]);
    if !tls.is_empty() {
        settings.insert("tls".into(), tls.into());
    }
    settings.extend(extra.iter().map(|&(key, value)| (key.into(), value.into())));
    Integration {
        id: 1,
        project_id: None,
        kind: IntegrationKind::Ftp,
        name: "Servidor FTP".into(),
        settings,
        secrets: BTreeMap::from([("password".into(), password.into())]),
        created_at: String::new(),
        updated_at: String::new(),
    }
}

async fn test_server(port: u16, tls: &str, extra: &[(&str, &str)], password: &str) -> TestResult {
    let result = ftp::test(&ftp_integration(port, tls, extra, password))
        .await
        .unwrap();
    assert!(!result.message.contains(password));
    assert_eq!(result.host_key, None);
    result
}

#[tokio::test(flavor = "multi_thread")]
async fn ftp_testar_conexao_sem_tls() {
    let server = FtpServer::start(false).await;
    let result = test_server(server.port, "none", &[], PASSWORD).await;
    assert!(result.ok, "{}", result.message);
    assert_eq!(
        result.message,
        "Conectado em 127.0.0.1 como deploy (sem TLS; pasta inicial /; conexao de dados ok)"
    );
    assert_eq!(server.logins(), [USER]);
}

#[tokio::test(flavor = "multi_thread")]
async fn ftp_testar_conexao_detecta_falha_na_conexao_de_dados() {
    let server = FtpServer::with_mode(false, ActivePassiveMode::ActiveOnly).await;
    let result = test_server(server.port, "none", &[], PASSWORD).await;
    assert!(!result.ok);
    assert!(
        result
            .message
            .starts_with("Conectou e autenticou, mas a conexao de dados falhou"),
        "{}",
        result.message
    );
    assert_eq!(server.logins(), [USER]);
}

#[tokio::test(flavor = "multi_thread")]
async fn ftp_testar_conexao_senha_errada() {
    let server = FtpServer::start(false).await;
    let result = test_server(server.port, "none", &[], "senha-errada").await;
    assert!(!result.ok);
    assert!(
        result
            .message
            .starts_with("Usuario ou senha recusados pelo servidor FTP"),
        "{}",
        result.message
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn ftps_explicito_testar_conexao_com_certificado_autoassinado() {
    let server = FtpServer::start(true).await;
    server.write("loja.txt", "Loja");
    let result = test_server(
        server.port,
        "explicit",
        &[("verify_cert", "false")],
        PASSWORD,
    )
    .await;
    assert!(result.ok, "{}", result.message);
    assert!(
        result
            .message
            .contains("TLS explicito, sem verificar o certificado")
    );
    assert_eq!(server.read("loja.txt").as_deref(), Some("Loja"));
}

#[tokio::test(flavor = "multi_thread")]
async fn ftps_verifica_certificado_por_padrao() {
    let server = FtpServer::start(true).await;
    let result = test_server(server.port, "explicit", &[], PASSWORD).await;
    assert!(!result.ok);
    assert!(
        result.message.contains("Certificado do servidor recusado"),
        "{}",
        result.message
    );
    assert!(server.logins().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn ftp_tls_explicito_em_servidor_sem_tls_nao_envia_a_senha() {
    let server = FtpServer::start(false).await;
    let result = test_server(server.port, "", &[], PASSWORD).await;
    assert!(!result.ok);
    assert!(
        result.message.contains("nao aceitou TLS explicito"),
        "{}",
        result.message
    );
    assert!(server.logins().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn ftp_tls_implicito_em_servidor_sem_tls_falha_no_tls() {
    let server = FtpServer::start(false).await;
    let result = test_server(server.port, "implicit", &[("timeout_secs", "1")], PASSWORD).await;
    assert!(!result.ok);
    assert!(
        result.message.contains("Falha no TLS") || result.message.contains("nao respondeu"),
        "{}",
        result.message
    );
    assert!(server.logins().is_empty());
}

pub(super) async fn exchange<S: AsyncRead + AsyncWrite + Unpin>(
    stream: &mut BufReader<S>,
    command: &str,
    reply: &str,
) {
    let mut line = String::new();
    stream.read_line(&mut line).await.unwrap();
    assert!(
        line.trim_end_matches("\r\n") == command,
        "Comando FTP inesperado"
    );
    stream.get_mut().write_all(reply.as_bytes()).await.unwrap();
}

pub(super) async fn login<S: AsyncRead + AsyncWrite + Unpin>(stream: &mut BufReader<S>) {
    stream
        .get_mut()
        .write_all(b"220 FTP pronto\r\n")
        .await
        .unwrap();
    exchange(stream, "USER deploy", "331 Password required\r\n").await;
    exchange(stream, &format!("PASS {PASSWORD}"), "230 Logged in\r\n").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn ftps_implicito_autentica_e_protege_a_conexao_de_dados() {
    let CertifiedKey { cert, signing_key } = test_cert();
    #[allow(deprecated)]
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let config = rustls::ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(
            vec![cert.der().clone()],
            PrivatePkcs8KeyDer::from(signing_key.serialize_der()).into(),
        )
        .unwrap();
    let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(config));
    let (listener, port) = listen().await;
    let task = tokio::spawn(async move {
        let (tcp, _) = listener.accept().await.unwrap();
        let mut control = BufReader::new(acceptor.accept(tcp).await.unwrap());
        login(&mut control).await;
        exchange(&mut control, "PBSZ 0", "200 PBSZ ok\r\n").await;
        exchange(&mut control, "PROT P", "200 PROT ok\r\n").await;
        exchange(&mut control, "TYPE I", "200 Binary mode\r\n").await;
        exchange(&mut control, "FEAT", "211-Features\r\n utf8\r\n211 End\r\n").await;
        exchange(&mut control, "OPTS UTF8 ON", "502 Not implemented\r\n").await;
        exchange(&mut control, "PWD", "257 \"/\" is current directory\r\n").await;
        let (data, data_port) = listen().await;
        let [hi, lo] = data_port.to_be_bytes();
        // O IP do PASV difere do controle para testar o tratamento de NAT.
        exchange(
            &mut control,
            "PASV",
            &format!("227 Entering Passive Mode (192,0,2,1,{hi},{lo})\r\n"),
        )
        .await;
        let (tcp, _) = data.accept().await.unwrap();
        exchange(
            &mut control,
            "NLST /",
            "150 Here comes the directory listing\r\n",
        )
        .await;
        let mut data = acceptor.accept(tcp).await.unwrap();
        data.write_all(b"loja.txt\r\n").await.unwrap();
        data.shutdown().await.unwrap();
        control
            .get_mut()
            .write_all(b"226 Transfer complete\r\n")
            .await
            .unwrap();
        exchange(&mut control, "QUIT", "221 Bye\r\n").await;
    });

    let result = test_server(
        port,
        "implicit",
        &[("verify_cert", "false"), ("timeout_secs", "3")],
        PASSWORD,
    )
    .await;
    assert!(result.ok, "{}", result.message);
    assert!(
        result
            .message
            .contains("TLS implicito, sem verificar o certificado")
    );
    tokio::time::timeout(Duration::from_secs(5), task)
        .await
        .unwrap()
        .unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn ftp_feat_sem_resposta_falha_a_conexao() {
    let (listener, port) = listen().await;
    let task = tokio::spawn(async move {
        let mut control = BufReader::new(listener.accept().await.unwrap().0);
        login(&mut control).await;
        exchange(&mut control, "TYPE I", "200 Binary mode\r\n").await;
        exchange(&mut control, "FEAT", "").await;
        pending::<()>().await;
    });
    assert_timeout(port).await;
    task.abort();
}

#[tokio::test(flavor = "multi_thread")]
async fn ftp_feat_truncado_falha_a_conexao() {
    let (listener, port) = listen().await;
    let task = tokio::spawn(async move {
        let mut control = BufReader::new(listener.accept().await.unwrap().0);
        login(&mut control).await;
        exchange(&mut control, "TYPE I", "200 Binary mode\r\n").await;
        exchange(&mut control, "FEAT", "211-Features\r\n UTF8\r\n").await;
    });
    let result = test_server(port, "none", &[("timeout_secs", "1")], PASSWORD).await;
    assert!(!result.ok);
    assert!(
        result
            .message
            .starts_with("Falha ao ler os recursos do servidor (FEAT)"),
        "{}",
        result.message
    );
    task.await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn ftp_opts_sem_resposta_falha_a_conexao() {
    let (listener, port) = listen().await;
    let task = tokio::spawn(async move {
        let mut control = BufReader::new(listener.accept().await.unwrap().0);
        login(&mut control).await;
        exchange(&mut control, "TYPE I", "200 Binary mode\r\n").await;
        exchange(&mut control, "FEAT", "211-Features\r\n UTF8\r\n211 End\r\n").await;
        exchange(&mut control, "OPTS UTF8 ON", "").await;
        pending::<()>().await;
    });
    assert_timeout(port).await;
    task.abort();
}

/// Resposta completa com outro codigo no FEAT (502) ou no OPTS UTF8 ON (o 202 "UTF8 sempre
/// ligado" de alguns servidores) nao derruba a conexao, e ela continua em sincronia: o PWD
/// seguinte le a propria resposta.
#[tokio::test(flavor = "multi_thread")]
async fn ftp_feat_e_opts_com_resposta_completa_seguem() {
    for (feat, opts) in [
        ("502 Command not implemented\r\n", None),
        (
            "211-Features\r\n MDTM\r\n UTF8\r\n211 End\r\n",
            Some("202 UTF8 mode is always enabled. No need to send this command.\r\n"),
        ),
    ] {
        let (listener, port) = listen().await;
        let task = tokio::spawn(async move {
            let mut control = BufReader::new(listener.accept().await.unwrap().0);
            login(&mut control).await;
            exchange(&mut control, "TYPE I", "200 Binary mode\r\n").await;
            exchange(&mut control, "FEAT", feat).await;
            if let Some(opts) = opts {
                exchange(&mut control, "OPTS UTF8 ON", opts).await;
            }
            exchange(
                &mut control,
                "PWD",
                "257 \"/loja\" is current directory\r\n",
            )
            .await;
            exchange(&mut control, "QUIT", "221 Bye\r\n").await;
        });
        let integration = ftp_integration(port, "none", &[("timeout_secs", "3")], PASSWORD);
        let settings = ftp::Settings::of(&integration).unwrap();
        let mut conn = ftp::connect(&settings).await.unwrap().ftp;
        let pwd = ftp::timed(&settings, conn.pwd()).await.unwrap().unwrap();
        assert_eq!(pwd, "/loja");
        ftp::disconnect(&mut conn).await;
        tokio::time::timeout(Duration::from_secs(5), task)
            .await
            .unwrap()
            .unwrap();
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn ftp_sem_resposta_respeita_tempo_limite() {
    let (listener, port) = listen().await;
    let task = tokio::spawn(async move {
        let _tcp = listener.accept().await.unwrap().0;
        pending::<()>().await;
    });
    assert_timeout(port).await;
    task.abort();
}

async fn assert_timeout(port: u16) {
    let started = Instant::now();
    let result = test_server(port, "none", &[("timeout_secs", "1")], PASSWORD).await;
    assert!(!result.ok);
    assert_eq!(
        result.message,
        format!("O servidor 127.0.0.1:{port} nao respondeu em 1 s")
    );
    assert!(started.elapsed() < Duration::from_secs(5));
}

#[tokio::test(flavor = "multi_thread")]
async fn ftp_testar_conexao_sem_servidor() {
    let (listener, port) = listen().await;
    drop(listener);
    let result = test_server(port, "none", &[], PASSWORD).await;
    assert!(!result.ok);
    assert!(result.message.contains("Falha ao conectar em 127.0.0.1:"));
}

// ---------------------------------------------------------------------------------------------
// Acao ftp: pipeline, run e ActionCtx de teste (como em ssh_tests.rs)

struct Fixture {
    db: Db,
    runner: Runner,
    pipeline: Pipeline,
    integration_id: Id,
    workdir: PathBuf,
    env: HashMap<String, String>,
    _dir: TempDir,
}

fn ftp_action(params: &[(&str, &str)]) -> Action {
    Action {
        name: "Envio FTP".into(),
        kind: ActionKind::Ftp,
        params: params
            .iter()
            .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
            .collect(),
        ..Default::default()
    }
}

/// Integracao padrao dos testes: 127.0.0.1, porta do servidor, usuario deploy e sem TLS.
fn ftp_settings(server: &FtpServer, extra: &[(&str, &str)]) -> BTreeMap<String, String> {
    let mut settings = BTreeMap::from([
        ("host".to_owned(), "127.0.0.1".to_owned()),
        ("port".to_owned(), server.port.to_string()),
        ("username".to_owned(), USER.to_owned()),
        ("tls".to_owned(), "none".to_owned()),
    ]);
    settings.extend(
        extra
            .iter()
            .map(|&(key, value)| (key.to_owned(), value.to_owned())),
    );
    settings
}

impl Fixture {
    fn new(action: Action, settings: BTreeMap<String, String>, password: &str) -> Fixture {
        let dir = tempfile::tempdir().unwrap();
        let workdir = dir.path().join("repo");
        std::fs::create_dir(&workdir).unwrap();
        let db = Db::open(&dir.path().join("test.sqlite")).unwrap();
        let integration = db
            .create_integration(&IntegrationInput {
                project_id: None,
                kind: IntegrationKind::Ftp,
                name: "Servidor FTP".into(),
                settings,
                secrets: BTreeMap::from([("password".to_owned(), password.to_owned())]),
            })
            .unwrap();
        let mut action = action;
        action.integration_id = Some(integration.id);
        let pipeline = db
            .create_pipeline(&PipelineInput {
                project_id: 1,
                name: "Loja".into(),
                branch: "main".into(),
                trigger: TriggerMode::Manual,
                workdir: workdir.to_str().unwrap().into(),
                actions: vec![action],
                ..Default::default()
            })
            .unwrap();
        let env = HashMap::from([("APP".to_owned(), "app".to_owned())]);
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

    fn new_run(&self) -> Run {
        self.db
            .create_run(&self.pipeline, "manual", None, None, None)
            .unwrap()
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
    async fn run(&self) -> (Option<i32>, Vec<LogLine>) {
        let run = self.new_run();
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
    lines(logs, stream).iter().any(|text| text.contains(needle))
}

fn dump(logs: &[LogLine]) -> String {
    logs.iter()
        .map(|line| format!("[{}] {}", line.stream, line.text))
        .collect::<Vec<_>>()
        .join("\n")
}

/// Mesma arvore do teste SFTP: big.bin tem os bytes 10 e 13 (prova o modo binario).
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
async fn ftp_envio_completo_cria_pastas_e_ignora() {
    let server = FtpServer::start(false).await;
    let fixture = Fixture::new(
        ftp_action(&[
            ("target", "/var/www/${APP}/"),
            ("changed_only", "false"),
            ("ignore", "*.log\nlogs/\n"),
        ]),
        ftp_settings(&server, &[]),
        PASSWORD,
    );
    let big = sample_tree(&fixture);
    let (code, logs) = fixture.run().await;
    assert_eq!(code, Some(0), "{}", dump(&logs));
    assert_eq!(
        std::fs::read(server.path("var/www/app/index.php")).unwrap(),
        b"<?php echo 1;"
    );
    assert_eq!(
        std::fs::read(server.path("var/www/app/src/deep/x/y.txt")).unwrap(),
        b"fundo"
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
    for dir in ["var/www/app", "var/www/app/src/deep/x"] {
        assert!(server.temp_files(dir).is_empty(), "{dir}");
    }
    assert!(
        has(
            &logs,
            "sys",
            &format!("Conectando em deploy@127.0.0.1:{} (sem TLS)", server.port)
        ),
        "{}",
        dump(&logs)
    );
    assert!(has(
        &logs,
        "sys",
        "Aviso: conexao sem TLS; a senha e os arquivos trafegam sem criptografia"
    ));
    assert!(!dump(&logs).contains(PASSWORD));
}

#[tokio::test(flavor = "multi_thread")]
async fn ftp_so_mudancas_envia_alterados_e_apaga_removidos() {
    let server = FtpServer::start(false).await;
    let fixture = Fixture::new(
        ftp_action(&[
            ("source", "public"),
            ("target", "site"),
            ("ignore", "*.log"),
        ]),
        ftp_settings(&server, &[]),
        PASSWORD,
    );
    fixture.write("public/index.php", b"index antigo");
    fixture.write("public/removido.txt", b"velho");
    fixture.write("public/antigo/nome.txt", b"nome antigo");
    fixture.write("public/nao-mudou.txt", b"igual");
    // Gerado no build (fora do git): tambem entra na comparacao.
    fixture.write("public/vendor/lib.php", b"gerado");
    fixture.write("README.md", b"fora da origem");
    let (code, logs) = fixture.run().await;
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

    let (code, logs) = fixture.run().await;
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
async fn ftp_destino_novo_ou_esquecido_envia_tudo() {
    let server = FtpServer::start(false).await;
    let fixture = Fixture::new(
        ftp_action(&[("target", "/site")]),
        ftp_settings(&server, &[]),
        PASSWORD,
    );
    fixture.write("a.txt", b"a");
    fixture.write("b/c.txt", b"c");

    let (code, logs) = fixture.run().await;
    assert_eq!(code, Some(0), "{}", dump(&logs));
    assert!(has(&logs, "sys", "Primeiro envio para este destino"));
    assert_eq!(server.read("site/b/c.txt").as_deref(), Some("c"));

    let (code, logs) = fixture.run().await;
    assert_eq!(code, Some(0), "{}", dump(&logs));
    assert!(
        has(&logs, "sys", "Nenhum arquivo para enviar"),
        "{}",
        dump(&logs)
    );

    let targets = fixture.db.list_targets(fixture.pipeline.id).unwrap();
    assert_eq!(targets.len(), 1);
    assert_eq!(targets[0].kind, "ftp");
    assert_eq!(targets[0].target, "Servidor FTP:/site");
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
    let (code, logs) = fixture.run().await;
    assert_eq!(code, Some(0), "{}", dump(&logs));
    assert!(has(&logs, "sys", "Primeiro envio para este destino"));
    assert_eq!(server.read("site/a.txt").as_deref(), Some("a"));
    assert_eq!(server.read("site/b/c.txt").as_deref(), Some("c"));
}

#[tokio::test(flavor = "multi_thread")]
async fn ftp_delete_removed_apaga_o_que_saiu_da_origem() {
    let server = FtpServer::start(false).await;
    let fixture = Fixture::new(
        ftp_action(&[
            ("target", "/site"),
            ("changed_only", "false"),
            ("delete_removed", "true"),
            ("ignore", "storage/\n.env"),
        ]),
        ftp_settings(&server, &[]),
        PASSWORD,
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

    let (code, logs) = fixture.run().await;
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
async fn ftp_apagar_arquivo_que_ja_nao_existia_no_servidor() {
    let server = FtpServer::start(false).await;
    let fixture = Fixture::new(
        ftp_action(&[("target", "/site")]),
        ftp_settings(&server, &[]),
        PASSWORD,
    );
    fixture.write("a.txt", b"a");
    fixture.write("b.txt", b"b");
    let (code, logs) = fixture.run().await;
    assert_eq!(code, Some(0), "{}", dump(&logs));
    assert_eq!(server.read("site/b.txt").as_deref(), Some("b"));

    std::fs::remove_file(fixture.workdir.join("b.txt")).unwrap();
    std::fs::remove_file(server.path("site/b.txt")).unwrap();
    let (code, logs) = fixture.run().await;
    assert_eq!(code, Some(0), "{}", dump(&logs));
    assert!(
        has(&logs, "sys", "- b.txt (ja nao existia no servidor)"),
        "{}",
        dump(&logs)
    );
    assert!(
        has(&logs, "sys", "0 enviados, 0 apagados, 0 ignorados em "),
        "{}",
        dump(&logs)
    );
    assert_eq!(server.read("site/a.txt").as_deref(), Some("a"));
}

#[tokio::test(flavor = "multi_thread")]
async fn ftp_envio_usa_temporario_e_renomeia() {
    let server = FtpServer::start(false).await;
    let fixture = Fixture::new(
        ftp_action(&[("target", "/site")]),
        ftp_settings(&server, &[]),
        PASSWORD,
    );
    fixture.write("a.txt", b"a");
    let (code, logs) = fixture.run().await;
    assert_eq!(code, Some(0), "{}", dump(&logs));
    assert_eq!(server.read("site/a.txt").as_deref(), Some("a"));
    let events = server.events().await;
    assert!(
        events.iter().any(|event| event.starts_with("put ")
            && event.contains(".deployer-")
            && event.ends_with(".tmp")),
        "{events:?}"
    );
    assert!(
        events.iter().any(|event| event.starts_with("rename ")
            && event.contains(".deployer-")
            && event.ends_with("a.txt")),
        "{events:?}"
    );
    // Nada foi escrito direto no nome final.
    assert!(
        !events
            .iter()
            .any(|event| event.starts_with("put ") && event.ends_with("a.txt")),
        "{events:?}"
    );
    assert!(server.temp_files("site").is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn ftp_sem_arquivo_temporario_grava_direto() {
    let server = FtpServer::start(false).await;
    let fixture = Fixture::new(
        ftp_action(&[("target", "/site"), ("temp_upload", "false")]),
        ftp_settings(&server, &[]),
        PASSWORD,
    );
    fixture.write("a.txt", b"linha 1\nlinha 2\r\n");
    let (code, logs) = fixture.run().await;
    assert_eq!(code, Some(0), "{}", dump(&logs));
    assert_eq!(
        std::fs::read(server.path("site/a.txt")).unwrap(),
        b"linha 1\nlinha 2\r\n"
    );
    let events = server.events().await;
    assert!(
        events.iter().any(|event| event.starts_with("put ")
            && event.ends_with("a.txt")
            && !event.contains(".deployer-")),
        "{events:?}"
    );
    assert!(
        !events.iter().any(|event| event.starts_with("rename ")),
        "{events:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn ftp_falha_num_arquivo_mostra_o_caminho() {
    let server = FtpServer::start(false).await;
    let fixture = Fixture::new(
        ftp_action(&[("target", "site"), ("changed_only", "false")]),
        ftp_settings(&server, &[]),
        PASSWORD,
    );
    fixture.write("a.txt", b"a");
    fixture.write("index.php", b"x");
    // No servidor, index.php e uma pasta: o envio desse arquivo falha.
    std::fs::create_dir_all(server.path("site/index.php")).unwrap();
    let (code, logs) = fixture.run().await;
    assert_eq!(code, Some(1), "{}", dump(&logs));
    assert!(has(&logs, "err", "Falha em index.php"), "{}", dump(&logs));
    assert!(has(&logs, "out", "+ a.txt"));
    assert!(server.temp_files("site").is_empty(), "{}", dump(&logs));
    assert!(server.path("site/index.php").is_dir());
    // Envio com falha nao grava o registro: o proximo repete tudo.
    assert!(
        fixture
            .db
            .list_targets(fixture.pipeline.id)
            .unwrap()
            .is_empty()
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn ftps_explicito_envia_arquivos_com_certificado_autoassinado() {
    let server = FtpServer::start(true).await;
    let fixture = Fixture::new(
        ftp_action(&[("target", "/site")]),
        ftp_settings(&server, &[("tls", "explicit"), ("verify_cert", "false")]),
        PASSWORD,
    );
    let big: Vec<u8> = (0..200_000u32).map(|i| (i % 251) as u8).collect();
    fixture.write("a.txt", b"a\r\nb\n");
    fixture.write("big.bin", &big);
    let (code, logs) = fixture.run().await;
    assert_eq!(code, Some(0), "{}", dump(&logs));
    assert_eq!(
        std::fs::read(server.path("site/a.txt")).unwrap(),
        b"a\r\nb\n"
    );
    assert_eq!(std::fs::read(server.path("site/big.bin")).unwrap(), big);
    assert!(
        has(&logs, "sys", "(TLS explicito, sem verificar o certificado)"),
        "{}",
        dump(&logs)
    );
    assert!(!has(&logs, "sys", "Aviso: conexao sem TLS"));
    assert!(!dump(&logs).contains(PASSWORD));
    assert_eq!(server.logins(), [USER]);
}

#[tokio::test(flavor = "multi_thread")]
async fn ftp_modo_ativo_envia_arquivos() {
    let server = FtpServer::with_mode(false, ActivePassiveMode::ActiveAndPassive).await;
    let fixture = Fixture::new(
        ftp_action(&[("target", "/site")]),
        ftp_settings(&server, &[("mode", "active")]),
        PASSWORD,
    );
    fixture.write("a.txt", b"a");
    let (code, logs) = fixture.run().await;
    assert_eq!(code, Some(0), "{}", dump(&logs));
    assert_eq!(server.read("site/a.txt").as_deref(), Some("a"));
}

#[tokio::test(flavor = "multi_thread")]
async fn ftp_senha_errada_nao_envia_nada() {
    let server = FtpServer::start(false).await;
    let fixture = Fixture::new(
        ftp_action(&[("target", "/site")]),
        ftp_settings(&server, &[]),
        "senha-errada",
    );
    fixture.write("a.txt", b"a");
    let (code, logs) = fixture.run().await;
    assert_eq!(code, Some(1), "{}", dump(&logs));
    assert!(
        has(&logs, "err", "Usuario ou senha recusados"),
        "{}",
        dump(&logs)
    );
    assert!(!dump(&logs).contains("senha-errada"));
    assert!(!server.path("site").exists());
    assert!(
        fixture
            .db
            .list_targets(fixture.pipeline.id)
            .unwrap()
            .is_empty()
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn ftp_valida_parametros_e_respeita_cancelamento() {
    let server = FtpServer::start(false).await;
    let fixture = Fixture::new(ftp_action(&[]), ftp_settings(&server, &[]), PASSWORD);
    let (code, logs) = fixture.run().await;
    assert_eq!(code, Some(1));
    assert!(has(&logs, "err", "Informe a pasta de destino"));

    let fixture = Fixture::new(
        ftp_action(&[("target", "site"), ("temp_upload", "talvez")]),
        ftp_settings(&server, &[]),
        PASSWORD,
    );
    let (code, logs) = fixture.run().await;
    assert_eq!(code, Some(1));
    assert!(
        has(&logs, "err", "Valor invalido em temp_upload"),
        "{}",
        dump(&logs)
    );

    // chmod_files / chmod_dirs nao existem no FTP: sao ignorados.
    let fixture = Fixture::new(
        ftp_action(&[("target", "permissoes"), ("chmod_files", "abc")]),
        ftp_settings(&server, &[]),
        PASSWORD,
    );
    fixture.write("a.txt", b"a");
    let (code, logs) = fixture.run().await;
    assert_eq!(code, Some(0), "{}", dump(&logs));
    assert_eq!(server.read("permissoes/a.txt").as_deref(), Some("a"));

    let fixture = Fixture::new(
        ftp_action(&[("target", "site"), ("changed_only", "false")]),
        ftp_settings(&server, &[]),
        PASSWORD,
    );
    fixture.write("a.txt", b"a");
    let run = fixture.new_run();
    let signal = Notify::new();
    signal.notify_one();
    assert_eq!(fixture.execute(&run, &signal).await, None);
    assert_eq!(server.read("site/a.txt"), None);
}
