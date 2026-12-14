//! FTP e FTPS (integracao ftp): conexao, Testar conexao e a acao ftp (envio pelo modulo transfer.rs).
//!
//! A acao ftp tem os mesmos params da sftp (source, target, changed_only, delete_removed, ignore,
//! registro por destino e log), mais temp_upload ("true" padrao): cada arquivo sobe como
//! .deployer-<hex>.tmp na mesma pasta e so entao substitui o antigo. Sem chmod (o FTP nao tem
//! comando padrao de permissao) e sem deteccao de link simbolico no servidor.

use super::ssh;
use super::transfer::{self, CHUNK, Listing, Options, RemoteDir, remote_ancestors, remote_parent};
use super::{ActionCtx, Integration};
use crate::integrations::TestResult;
use anyhow::Result;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::CryptoProvider;
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{DigitallySignedStruct, SignatureScheme};
use rustls_platform_verifier::BuilderVerifierExt;
use std::collections::HashSet;
use std::fmt;
use std::future::Future;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;
use suppaftp::list::ListParser;
use suppaftp::tokio::AsyncRustlsConnector;
use suppaftp::types::{FileType, Response};
use suppaftp::{FtpError, Mode, Status};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;
use tokio::time::{Instant, timeout};
use tracing::instrument::WithSubscriber;

pub(super) type Ftp = suppaftp::tokio::AsyncRustlsFtpStream;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Security {
    Plain,
    Explicit,
    Implicit,
}

pub(super) struct Settings {
    host: String,
    port: u16,
    username: String,
    password: String,
    security: Security,
    verify_cert: bool,
    passive: bool,
    timeout: Duration,
}

impl fmt::Debug for Settings {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Settings")
            .field("host", &self.host)
            .field("port", &self.port)
            .field("username", &self.username)
            .field("password", &"***")
            .field("security", &self.security)
            .field("verify_cert", &self.verify_cert)
            .field("passive", &self.passive)
            .field("timeout", &self.timeout)
            .finish()
    }
}

impl fmt::Display for Settings {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}@{}", self.username, self.endpoint())
    }
}

impl Settings {
    pub(super) fn of(integration: &Integration) -> Result<Self, String> {
        let setting = |key| integration.setting(key).trim();
        let host = setting("host");
        let host = host
            .strip_prefix('[')
            .and_then(|inner| inner.strip_suffix(']'))
            .unwrap_or(host);
        if host.is_empty() {
            return Err("Informe o servidor (host) na integracao.".into());
        }
        if host.chars().any(char::is_whitespace) {
            return Err("O host do servidor FTP nao pode ter espacos.".into());
        }

        let username = integration.setting("username");
        let password = integration.secret("password");
        if username.contains(['\r', '\n', '\0']) || password.contains(['\r', '\n', '\0']) {
            return Err("O usuario e a senha do FTP nao podem ter quebras de linha.".into());
        }
        let username = username.trim();
        if username.is_empty() {
            return Err("Informe o usuario na integracao.".into());
        }
        if password.is_empty() {
            return Err("Informe a senha na integracao.".into());
        }

        let security = match setting("tls") {
            "" | "explicit" => Security::Explicit,
            "none" => Security::Plain,
            "implicit" => Security::Implicit,
            value => {
                return Err(format!(
                    "Seguranca invalida na integracao: {value} (use explicit, implicit ou none)"
                ));
            }
        };
        let port = match setting("port") {
            "" if security == Security::Implicit => 990,
            "" => 21,
            value => value
                .parse::<u16>()
                .ok()
                .filter(|port| *port != 0)
                .ok_or_else(|| format!("Porta invalida na integracao: {value}"))?,
        };
        let verify_cert = transfer::flag(setting("verify_cert"), true, "verify_cert")?;
        let passive = match setting("mode") {
            "" | "passive" => true,
            "active" => false,
            value => {
                return Err(format!(
                    "Modo invalido na integracao: {value} (use passive ou active)"
                ));
            }
        };
        let secs = match setting("timeout_secs") {
            "" => 30,
            value => value
                .parse::<u64>()
                .ok()
                .filter(|secs| (1..=600).contains(secs))
                .ok_or_else(|| {
                    format!(
                        "Tempo limite invalido na integracao: {value} (use de 1 a 600 segundos)"
                    )
                })?,
        };
        Ok(Self {
            host: host.into(),
            port,
            username: username.into(),
            password: password.into(),
            security,
            verify_cert,
            passive,
            timeout: Duration::from_secs(secs),
        })
    }

    fn endpoint(&self) -> String {
        if self.host.contains(':') {
            format!("[{}]:{}", self.host, self.port)
        } else {
            format!("{}:{}", self.host, self.port)
        }
    }

    pub(super) fn security_label(&self) -> String {
        let label = match self.security {
            Security::Plain => "sem TLS",
            Security::Explicit => "TLS explicito",
            Security::Implicit => "TLS implicito",
        };
        if self.security != Security::Plain && !self.verify_cert {
            format!("{label}, sem verificar o certificado")
        } else {
            label.into()
        }
    }
}

/// Conexao pronta: login, TLS, modo binario e recursos do servidor (FEAT) ja lidos.
pub(super) struct Connected {
    pub(super) ftp: Ftp,
    /// FEAT com MLST ou MLSD
    pub(super) mlsd: bool,
}

pub(super) async fn connect(settings: &Settings) -> Result<Connected, String> {
    connect_inner(settings)
        .await
        .map_err(|error| error.replace(&settings.password, "***"))
}

async fn connect_inner(settings: &Settings) -> Result<Connected, String> {
    let endpoint = settings.endpoint();
    let tcp = timed(
        settings,
        TcpStream::connect((settings.host.as_str(), settings.port)),
    )
    .await?
    .map_err(|error| format!("Falha ao conectar em {endpoint}: {error}"))?;
    let peer = tcp
        .peer_addr()
        .map_err(|error| format!("Falha ao conectar em {endpoint}: {error}"))?;

    let connector = || {
        tls_connector(settings.verify_cert)
            .map_err(|error| format!("Falha ao preparar o TLS: {error}"))
    };
    let mut ftp = if settings.security == Security::Implicit {
        timed(
            settings,
            Ftp::connect_secure_implicit_with_stream(tcp, connector()?, &settings.host),
        )
        .await?
        .map_err(|error| match error {
            FtpError::SecureError(_) => tls_error(settings, &error),
            _ => format!("Falha ao conectar em {endpoint}: {}", describe(&error)),
        })?
    } else {
        let ftp = timed(settings, Ftp::connect_with_stream(tcp))
            .await?
            .map_err(|error| format!("Falha ao conectar em {endpoint}: {}", describe(&error)))?;
        if settings.security == Security::Explicit {
            timed(settings, ftp.into_secure(connector()?, &settings.host))
                .await?
                .map_err(|error| match error {
                    FtpError::UnexpectedResponse(_) => format!(
                        "O servidor nao aceitou TLS explicito (AUTH TLS): {}. Confira a opcao Seguranca da integracao.",
                        describe(&error)
                    ),
                    _ => tls_error(settings, &error),
                })?
        } else {
            ftp
        }
    };

    if !settings.passive {
        ftp = ftp.active_mode(settings.timeout);
    } else if peer.is_ipv6() {
        ftp.set_mode(Mode::ExtendedPassive);
    } else {
        ftp.set_mode(Mode::Passive);
        ftp.set_passive_nat_workaround(true);
    }
    timed(settings, ftp.login(&settings.username, &settings.password))
        .await?
        .map_err(|error| match &error {
            FtpError::UnexpectedResponse(reply) if reply.status == Status::NotLoggedIn => {
                format!(
                    "Usuario ou senha recusados pelo servidor FTP: {}",
                    describe(&error)
                )
            }
            _ => format!("Falha no login: {}", describe(&error)),
        })?;

    if settings.security == Security::Implicit {
        for command in ["PBSZ 0", "PROT P"] {
            timed(settings, ftp.custom_command(command, &[Status::CommandOk]))
                .await?
                .map_err(|error| {
                    format!(
                        "O servidor recusou a protecao TLS dos dados (PROT P): {}",
                        describe(&error)
                    )
                })?;
        }
    }
    timed(settings, ftp.transfer_type(FileType::Binary))
        .await?
        .map_err(|error| {
            format!(
                "O servidor recusou o modo binario (TYPE I): {}",
                describe(&error)
            )
        })?;

    let feat = optional_command(
        settings,
        &mut ftp,
        "FEAT",
        "Falha ao ler os recursos do servidor (FEAT)",
    )
    .await?;
    if supports_utf8(&feat) {
        optional_command(
            settings,
            &mut ftp,
            "OPTS UTF8 ON",
            "Falha ao ativar UTF-8 (OPTS UTF8 ON)",
        )
        .await?;
    }
    Ok(Connected {
        mlsd: supports_mlsd(&feat),
        ftp,
    })
}

/// Comando opcional (FEAT, OPTS UTF8 ON). Sem codigos esperados, o suppaftp le a resposta
/// inteira (ate a linha final "NNN ") e sempre a devolve como `UnexpectedResponse`; resposta
/// completa com qualquer codigo final = segue (ex.: 502 sem FEAT, 202 "UTF8 sempre ligado").
/// Tempo esgotado, erro de transporte, resposta invalida ou resposta preliminar 1xx (outra
/// resposta ainda viria e seria lida pelo comando seguinte) falham a conexao.
/// O `feat()` do suppaftp nao serve: depois de uma resposta "211 " de uma linha so ele continua
/// esperando linhas que nao vem.
async fn optional_command(
    settings: &Settings,
    ftp: &mut Ftp,
    command: &str,
    error_label: &str,
) -> Result<Response, String> {
    let reply = match timed(settings, ftp.custom_command(command, &[])).await? {
        Ok(reply) | Err(FtpError::UnexpectedResponse(reply)) => reply,
        Err(error) => return Err(format!("{error_label}: {}", describe(&error))),
    };
    // 1xx conferido pelo texto: codigo fora da lista do suppaftp vira Status::Unknown (0).
    if reply.body.first() == Some(&b'1') {
        let error = FtpError::UnexpectedResponse(reply);
        return Err(format!("{error_label}: {}", describe(&error)));
    }
    Ok(reply)
}

/// Resposta 211 do FEAT com a chave UTF8 (sem diferenciar maiusculas) numa das linhas de recurso.
fn supports_utf8(feat: &Response) -> bool {
    has_feature(feat, &["UTF8"])
}

/// Resposta 211 do FEAT com MLST ou MLSD: a limpeza do delete_removed lista com MLSD.
fn supports_mlsd(feat: &Response) -> bool {
    has_feature(feat, &["MLST", "MLSD"])
}

fn has_feature(feat: &Response, keys: &[&str]) -> bool {
    feat.status == Status::System
        && String::from_utf8_lossy(&feat.body)
            .lines()
            .skip(1)
            .any(|line| {
                line.split_ascii_whitespace()
                    .next()
                    .is_some_and(|key| keys.iter().any(|wanted| key.eq_ignore_ascii_case(wanted)))
            })
}

pub(super) async fn disconnect(ftp: &mut Ftp) {
    let _ = timeout(Duration::from_secs(2), ftp.quit())
        .with_subscriber(tracing::Dispatch::none())
        .await;
}

pub(super) async fn test(integration: &Integration) -> Result<TestResult> {
    let (ok, mut message) = match check(integration).await {
        Ok(message) => (true, message),
        Err(message) => (false, message),
    };
    // O Runner::test_integration tambem mascara; aqui cobre quem chama o teste direto.
    let password = integration.secret("password");
    if !password.is_empty() {
        message = message.replace(password, "***");
    }
    Ok(TestResult {
        ok,
        message,
        host_key: None,
    })
}

/// Conecta, le a pasta inicial e lista essa pasta (abre uma conexao de dados).
async fn check(integration: &Integration) -> Result<String, String> {
    let settings = Settings::of(integration)?;
    let mut ftp = connect(&settings).await?.ftp;
    let pwd = timed(&settings, ftp.pwd())
        .await?
        .and_then(|pwd| {
            if pwd.contains(['\r', '\n', '\0']) {
                Err(FtpError::BadResponse)
            } else {
                Ok(pwd)
            }
        })
        .map_err(|error| format!("Falha ao ler a pasta inicial (PWD): {}", describe(&error)))?;

    // 450/550 na listagem = pasta vazia em alguns servidores: conta como conexao de dados ok.
    let data_error = match timed(&settings, ftp.nlst(Some(&pwd))).await {
        Ok(Ok(_)) => None,
        Ok(Err(FtpError::UnexpectedResponse(reply)))
            if matches!(
                reply.status,
                Status::RequestFileActionIgnored | Status::FileUnavailable
            ) =>
        {
            None
        }
        Ok(Err(error)) => Some(describe(&error)),
        Err(error) => Some(error),
    };
    if let Some(error) = data_error {
        return Err(format!(
            "Conectou e autenticou, mas a conexao de dados falhou: {error}. Confira o modo de conexao (passivo ou ativo) e o firewall."
        ));
    }
    disconnect(&mut ftp).await;
    Ok(format!(
        "Conectado em {} como {} ({}; pasta inicial {pwd}; conexao de dados ok)",
        settings.host,
        settings.username,
        settings.security_label()
    ))
}

pub(super) fn describe(error: &FtpError) -> String {
    match error {
        FtpError::UnexpectedResponse(reply) => reply.as_string().map_or_else(
            |_| "resposta invalida do servidor".into(),
            |body| body.lines().map(str::trim).collect::<Vec<_>>().join(" "),
        ),
        FtpError::ConnectionError(error) => format!("conexao interrompida: {error}"),
        FtpError::SecureError(detail) => format!("TLS: {detail}"),
        FtpError::BadResponse => "resposta invalida do servidor".into(),
        FtpError::InvalidAddress(error) => {
            format!("endereco invalido na resposta do servidor: {error}")
        }
        FtpError::DataConnectionAlreadyOpen => "conexao de dados ja aberta".into(),
    }
}

fn tls_error(settings: &Settings, error: &FtpError) -> String {
    let detail = match error {
        FtpError::SecureError(detail) => detail.clone(),
        _ => describe(error),
    };
    if settings.verify_cert && detail.contains("invalid peer certificate") {
        format!(
            "Certificado do servidor recusado ({detail}). Se o servidor usa certificado autoassinado, desligue \"Verificar o certificado\" na integracao."
        )
    } else {
        format!("Falha no TLS com {}: {detail}", settings.endpoint())
    }
}

/// Espera `work` ate o tempo limite; estourar vira "O servidor {ep} nao respondeu em {n} s".
/// O limite e a duracao maxima da etapa (nao tempo sem resposta).
pub(super) async fn timed<T>(
    settings: &Settings,
    work: impl Future<Output = T>,
) -> Result<T, String> {
    // O suppaftp registra comandos completos (inclusive PASS) em nivel trace.
    timeout(settings.timeout, work)
        .with_subscriber(tracing::Dispatch::none())
        .await
        .map_err(|_| {
            format!(
                "O servidor {} nao respondeu em {} s",
                settings.endpoint(),
                settings.timeout.as_secs()
            )
        })
}

fn tls_connector(verify: bool) -> Result<AsyncRustlsConnector, String> {
    // Nunca ClientConfig::builder(): ring e aws-lc-rs estao os dois no binario e ele entraria
    // em panico sem saber qual provedor usar.
    #[allow(deprecated)]
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let builder = rustls::ClientConfig::builder_with_provider(provider.clone())
        .with_safe_default_protocol_versions()
        .map_err(|error| error.to_string())?;
    let config = if verify {
        builder
            .with_platform_verifier()
            .map_err(|error| error.to_string())?
            .with_no_client_auth()
    } else {
        builder
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(AcceptAnyCert(provider)))
            .with_no_client_auth()
    };
    Ok(AsyncRustlsConnector::from(
        suppaftp::tokio_rustls::TlsConnector::from(Arc::new(config)),
    ))
}

// So para certificado autoassinado; quem escolhe e o administrador na integracao.
#[derive(Debug)]
struct AcceptAnyCert(Arc<CryptoProvider>);

impl ServerCertVerifier for AcceptAnyCert {
    fn verify_server_cert(
        &self,
        _end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        signature: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(
            message,
            cert,
            signature,
            &self.0.signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        signature: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(
            message,
            cert,
            signature,
            &self.0.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.0.signature_verification_algorithms.supported_schemes()
    }
}

// ---------------------------------------------------------------------------------------------
// Acao ftp

/// Acrescentado aos erros do STOR e do rename quando temp_upload esta ligado.
const TEMP_HINT: &str = " (se o servidor nao aceita nomes iniciados por ponto ou nao permite renomear, desligue \"Enviar para um arquivo temporario e renomear\" na acao)";
/// Tetos da listagem do delete_removed (linhas somando todas as pastas e niveis de pasta).
const LIST_MAX_ENTRIES: usize = 200_000;
const LIST_MAX_DEPTH: usize = 64;
/// Maior linha aceita numa listagem (um nome de arquivo tem no maximo algumas centenas de bytes).
const LIST_MAX_LINE: u64 = 16 * 1024;
const LIST_TOO_BIG: &str = "Listagem remota grande demais para o delete_removed (mais de 200000 itens ou 64 niveis de pasta); nada foi apagado";

/// Envia `source` para `target` no servidor FTP (plano, registro do destino e log em transfer.rs).
pub(super) async fn run(ctx: &ActionCtx<'_>) -> Result<Option<i32>> {
    let Some(integration) = ctx.require_integration()? else {
        return Ok(Some(1));
    };
    let started = Instant::now();
    let deadline = ssh::deadline(ctx);
    let parsed = Options::read(ctx).and_then(|options| {
        let temp_upload = transfer::flag(&ctx.param("temp_upload"), true, "temp_upload")?;
        Ok((options, temp_upload, Settings::of(integration)?))
    });
    let (options, temp_upload, settings) = match parsed {
        Ok(parsed) => parsed,
        Err(message) => {
            ctx.log.write("err", &message)?;
            return Ok(Some(1));
        }
    };
    let dest = destination(integration, &settings, &options);
    let mut stats = transfer::Stats::default();
    let plan = match transfer::guard_plan(ctx, deadline, &options, &dest, &mut stats).await? {
        Ok(Some(plan)) => plan,
        Ok(None) => return Ok(Some(1)),
        Err(stop) => return ssh::stopped(ctx, stop),
    };

    ctx.log.write(
        "sys",
        &format!("Conectando em {settings} ({})", settings.security_label()),
    )?;
    if settings.security == Security::Plain {
        ctx.log.write(
            "sys",
            "Aviso: conexao sem TLS; a senha e os arquivos trafegam sem criptografia",
        )?;
    }
    let connected = match ssh::guard(ctx, deadline, connect(&settings)).await {
        Ok(Ok(connected)) => connected,
        Ok(Err(message)) => {
            ctx.log.write("err", &message)?;
            return Ok(Some(1));
        }
        Err(stop) => return ssh::stopped(ctx, stop),
    };
    let mut remote = FtpRemote::new(connected, &options, &settings, temp_upload);
    let mut pending = None;
    let result = ssh::guard(
        ctx,
        deadline,
        transfer::run_plan(ctx, &options, &mut remote, &plan, &mut stats, &mut pending),
    )
    .await;
    // O guard pode descartar a transferencia antes de ela publicar o arquivo.
    remote.close(pending).await;
    transfer::finish(ctx, result, &stats, started, &plan).await
}

/// Destino no registro: o servidor entra com a porta efetiva (21/990 ja aplicados), entao trocar
/// `tls` de explicit para implicit com a porta vazia e outro destino. tls, mode e verify_cert
/// nao entram (mesmo servidor).
fn destination(
    integration: &Integration,
    settings: &Settings,
    options: &Options,
) -> transfer::Destination {
    transfer::Destination::new(
        "ftp",
        integration,
        serde_json::json!([settings.host, settings.port.to_string(), settings.username]),
        options,
    )
}

/// Recusa caminho remoto com quebra de linha ou NUL: o nome iria cru na linha de comando do FTP
/// e um arquivo malicioso injetaria comandos (ex.: "a\r\nDELE x"). Recusa tambem "\" e
/// componente "..": no IIS (Windows) "..\..\web.config" sairia da pasta de destino. O target ja
/// chega com "/" e sem ".." (transfer.rs); aqui e a ultima barreira antes do comando.
fn check_path(path: &str) -> Result<(), String> {
    if path.contains(['\r', '\n', '\0']) {
        return Err(format!(
            "Nome com quebra de linha nao pode ser enviado por FTP: {path:?}"
        ));
    }
    if path.contains('\\') || path.split('/').any(|part| part == "..") {
        return Err(format!(
            "Caminho com \"\\\" ou \"..\" nao pode ser enviado por FTP (sairia da pasta de destino): {path:?}"
        ));
    }
    Ok(())
}

fn status(error: &FtpError) -> Option<Status> {
    match error {
        FtpError::UnexpectedResponse(reply) => Some(reply.status),
        _ => None,
    }
}

/// Lado remoto do envio por FTP. Todos os comandos usam o caminho completo (sem CWD): `target`
/// relativo continua relativo a pasta inicial do usuario.
struct FtpRemote<'a> {
    ftp: Ftp,
    options: &'a Options,
    /// Tempo limite e host:porta das mensagens (via timed).
    settings: &'a Settings,
    temp_upload: bool,
    /// Vira false se o servidor recusar o MLSD (usa LIST dai em diante).
    mlsd: bool,
    /// Pastas ja criadas ou conferidas nesta conexao.
    known_dirs: HashSet<String>,
}

impl<'a> FtpRemote<'a> {
    fn new(
        connected: Connected,
        options: &'a Options,
        settings: &'a Settings,
        temp_upload: bool,
    ) -> Self {
        Self {
            ftp: connected.ftp,
            options,
            settings,
            temp_upload,
            mlsd: connected.mlsd,
            known_dirs: HashSet::new(),
        }
    }

    /// Troca o temporario pelo nome final. Servidor que nao renomeia por cima (ex.: IIS responde
    /// 550/553 com o destino existente): o antigo vira uma copia de seguranca e so e apagado
    /// depois de o novo estar no lugar; nunca apaga o antigo antes. `pending` e o temporario a
    /// apagar se o envio parar: durante a troca ele sai de `pending`, porque um cancelamento ou
    /// tempo limite no meio de um RNFR/RNTO pode deixar o antigo so na copia, e entao o
    /// temporario e o unico arquivo novo (os dois ficam no servidor).
    async fn publish(
        &mut self,
        temp: &str,
        remote: &str,
        pending: &mut Option<String>,
    ) -> Result<(), String> {
        let fail = |detail: String| format!("Falha ao publicar {remote}: {detail}{TEMP_HINT}");
        let refused = match timed(self.settings, self.ftp.rename(temp, remote)).await? {
            Ok(()) => return Ok(()),
            Err(error) => error,
        };
        if !matches!(
            status(&refused),
            Some(Status::FileUnavailable | Status::BadFilename)
        ) || timed(self.settings, self.ftp.size(remote)).await?.is_err()
        {
            // Outro erro, ou o destino nao existe (o SIZE nao respondeu): nada foi mexido.
            return Err(fail(describe(&refused)));
        }
        let backup = transfer::temp_name(remote)?;
        *pending = None;
        if let Err(error) = timed(self.settings, self.ftp.rename(remote, backup.as_str())).await? {
            // O antigo continua no lugar: o temporario volta a ser descartavel.
            *pending = Some(temp.to_owned());
            return Err(fail(describe(&error)));
        }
        let detail = match timed(self.settings, self.ftp.rename(temp, remote)).await {
            Ok(Ok(())) => {
                // Falhar aqui deixa so uma copia .deployer-*.tmp (documentado no README).
                let _ = timed(self.settings, self.ftp.rm(&backup)).await;
                return Ok(());
            }
            Ok(Err(error)) => describe(&error),
            // Sem resposta, a conexao saiu de sincronia: nao da para devolver o antigo, e o
            // temporario fica (pode ser o unico arquivo novo).
            Err(message) => {
                return Err(fail(format!(
                    "{message} (o arquivo antigo ficou em {backup})"
                )));
            }
        };
        // O novo nao entrou: tenta devolver o antigo; o temporario e apagado como pendente.
        *pending = Some(temp.to_owned());
        let restored = matches!(
            timed(self.settings, self.ftp.rename(backup.as_str(), remote)).await,
            Ok(Ok(()))
        );
        if restored {
            Err(fail(detail))
        } else {
            Err(fail(format!(
                "{detail} (o arquivo antigo ficou em {backup})"
            )))
        }
    }

    /// Linhas de uma pasta: MLSD se o servidor anuncia, senao LIST. MLSD recusado (500, 501,
    /// 502 ou 504) passa para LIST nesta e nas proximas pastas.
    async fn listing(&mut self, path: &str, limit: usize) -> Result<Vec<String>, String> {
        let mut result = None;
        if self.mlsd {
            let command = format!("MLSD {path}");
            match timed(self.settings, read_listing(&mut self.ftp, &command, limit)).await? {
                Err(FtpError::UnexpectedResponse(reply))
                    if matches!(
                        reply.status,
                        Status::BadCommand
                            | Status::BadArguments
                            | Status::NotImplemented
                            | Status::NotImplementedParameter
                    ) =>
                {
                    self.mlsd = false;
                }
                read => result = Some(read),
            }
        }
        let result = match result {
            Some(result) => result,
            None => {
                let command = format!("LIST {path}");
                timed(self.settings, read_listing(&mut self.ftp, &command, limit)).await?
            }
        };
        result
            .map_err(|error| format!("Falha ao listar {path}: {}", describe(&error)))?
            .ok_or_else(|| LIST_TOO_BIG.to_owned())
    }

    /// Apaga o temporario pendente e encerra (QUIT). Melhor esforco: se o cancelamento ou o tempo
    /// limite derrubou um comando no meio (MKD, RNFR/RNTO, SIZE), a conexao de controle pode estar
    /// fora de sincronia; o DELE entao falha calado e sobra um .deployer-*.tmp no servidor.
    async fn close(mut self, pending: Option<String>) {
        if let Some(temp) = pending.filter(|temp| check_path(temp).is_ok()) {
            let _ = timeout(Duration::from_secs(2), self.ftp.rm(&temp))
                .with_subscriber(tracing::Dispatch::none())
                .await;
        }
        disconnect(&mut self.ftp).await;
    }
}

impl RemoteDir for FtpRemote<'_> {
    /// MKD de cada pasta do caminho ainda nao conferida. Resposta negativa (ja existe, ou sem
    /// permissao: o envio do arquivo mostra o erro real) conta como conferida.
    async fn ensure_dir(&mut self, dir: &str) -> Result<(), String> {
        check_path(dir)?;
        for path in remote_ancestors(dir) {
            if self.known_dirs.contains(path) {
                continue;
            }
            match timed(self.settings, self.ftp.mkdir(path)).await? {
                Ok(()) | Err(FtpError::UnexpectedResponse(_)) => {
                    self.known_dirs.insert(path.to_owned());
                }
                Err(error) => {
                    return Err(format!(
                        "Falha ao criar a pasta {path}: {}",
                        describe(&error)
                    ));
                }
            }
        }
        Ok(())
    }

    async fn upload(
        &mut self,
        rel: &str,
        local: &Path,
        pending: &mut Option<String>,
    ) -> Result<(), String> {
        let remote = self.options.remote(rel);
        check_path(&remote)?;
        let mut input = tokio::fs::File::open(local)
            .await
            .map_err(|error| format!("Falha ao abrir {}: {error}", local.display()))?;
        if let Some(parent) = remote_parent(&remote) {
            self.ensure_dir(parent).await?;
        }
        let (stored, hint) = if self.temp_upload {
            let temp = transfer::temp_name(&remote)?;
            *pending = Some(temp.clone());
            (temp, TEMP_HINT)
        } else {
            (remote.clone(), "")
        };
        // Modo binario (TYPE I na conexao): os bytes vao sem conversao de fim de linha.
        let mut output = timed(self.settings, self.ftp.put_with_stream(&stored))
            .await?
            .map_err(|error| format!("Falha ao criar {remote}: {}{hint}", describe(&error)))?;
        let mut buffer = vec![0; CHUNK];
        loop {
            let read = input
                .read(&mut buffer)
                .await
                .map_err(|error| format!("Falha ao ler {}: {error}", local.display()))?;
            if read == 0 {
                break;
            }
            timed(self.settings, output.write_all(&buffer[..read]))
                .await?
                .map_err(|error| format!("Falha ao gravar {remote}: {error}"))?;
        }
        timed(self.settings, output.finish())
            .await?
            .map_err(|error| format!("Falha ao gravar {remote}: {}", describe(&error)))?;
        if self.temp_upload {
            self.publish(&stored, &remote, pending).await?;
        }
        *pending = None;
        Ok(())
    }

    /// DELE 550 e ambiguo (nao existe ou sem permissao): so responde "ja nao existia" depois de
    /// o SIZE e a listagem da pasta pai confirmarem. Senao o registro do destino seria gravado
    /// com o arquivo antigo ainda no servidor.
    async fn delete(&mut self, rel: &str) -> Result<bool, String> {
        let remote = self.options.remote(rel);
        check_path(&remote)?;
        let dele = match timed(self.settings, self.ftp.rm(&remote)).await? {
            Ok(()) => return Ok(true),
            Err(error) => error,
        };
        let refused = format!("Falha ao apagar {remote}: {}", describe(&dele));
        if status(&dele) != Some(Status::FileUnavailable) {
            return Err(refused);
        }
        // 1. O SIZE respondeu: o arquivo existe (falta permissao para apagar).
        match timed(self.settings, self.ftp.size(&remote)).await? {
            Ok(_) => return Err(refused),
            // 550 (ou SIZE sem suporte): quem decide e a listagem da pasta pai.
            Err(FtpError::UnexpectedResponse(_)) => {}
            Err(error) => {
                return Err(format!("Falha ao apagar {remote}: {}", describe(&error)));
            }
        }
        // 2. Listagem da pasta pai (NLST). Compara so o ultimo componente: alguns servidores
        // devolvem o caminho inteiro.
        let parent = remote_parent(&remote).unwrap_or(".");
        let name = remote.rsplit('/').next().unwrap_or(&remote);
        let command = format!("NLST {parent}");
        match timed(
            self.settings,
            read_listing(&mut self.ftp, &command, LIST_MAX_ENTRIES),
        )
        .await?
        {
            Ok(Some(names)) => {
                let listed = names
                    .iter()
                    .any(|listed| listed.trim_end_matches('/').rsplit('/').next() == Some(name));
                if listed { Err(refused) } else { Ok(false) }
            }
            // Pasta grande demais para conferir: na duvida, falha.
            Ok(None) => Err(refused),
            // A pasta pai nao existe mais (ou esta vazia, em alguns servidores).
            Err(error)
                if matches!(
                    status(&error),
                    Some(Status::RequestFileActionIgnored | Status::FileUnavailable)
                ) =>
            {
                Ok(false)
            }
            Err(error) => Err(format!("Falha ao apagar {remote}: {}", describe(&error))),
        }
    }

    async fn remove_dir(&mut self, rel: &str) -> bool {
        let remote = self.options.remote(rel);
        if check_path(&remote).is_err() {
            return false;
        }
        match timed(self.settings, self.ftp.rmdir(&remote)).await {
            Ok(Ok(())) => {
                self.known_dirs.remove(&remote);
                true
            }
            _ => false,
        }
    }

    /// Arquivos e pastas sob target (sem .git e sem os ignorados). Le tudo antes de a limpeza
    /// apagar qualquer coisa, entao estourar um teto nunca apaga nada.
    async fn list(&mut self) -> Result<Listing, String> {
        let mut files = Vec::new();
        let mut dirs = Vec::new();
        let mut kept = 0;
        let mut read = 0;
        let mut stack = vec![(String::new(), 0)];
        while let Some((rel_dir, depth)) = stack.pop() {
            let path = self.options.remote(&rel_dir);
            check_path(&path)?;
            let lines = self.listing(&path, LIST_MAX_ENTRIES - read).await?;
            read += lines.len();
            for line in &lines {
                let entry = if self.mlsd {
                    parse_mlsd(line)?
                } else {
                    parse_list(line)?
                };
                let (Entry::File(name) | Entry::Dir(name) | Entry::Kept(name)) = &entry else {
                    continue;
                };
                if name.is_empty() || name == "." || name == ".." || name.contains(['/', '\\']) {
                    continue;
                }
                let rel = if rel_dir.is_empty() {
                    name.clone()
                } else {
                    format!("{rel_dir}/{name}")
                };
                if self.options.ignore.matches(&rel) {
                    continue;
                }
                match entry {
                    Entry::Dir(_) => {
                        if depth >= LIST_MAX_DEPTH {
                            return Err(LIST_TOO_BIG.into());
                        }
                        dirs.push(rel.clone());
                        stack.push((rel, depth + 1));
                    }
                    Entry::File(_) => files.push(rel),
                    Entry::Kept(_) => kept += 1,
                    Entry::Skip => {}
                }
            }
        }
        files.sort();
        Ok(Listing { files, dirs, kept })
    }
}

/// Le a listagem de `command` (MLSD ou LIST) linha a linha, sem guardar mais que `limit` linhas
/// nem linhas maiores que LIST_MAX_LINE: Ok(None) se passar (o suppaftp acumularia a listagem
/// inteira na memoria antes de qualquer teto). Largar a transferencia no meio e seguro: o comando
/// seguinte le a resposta pendente.
async fn read_listing(
    ftp: &mut Ftp,
    command: &str,
    limit: usize,
) -> Result<Option<Vec<String>>, FtpError> {
    let (_, stream) = ftp
        .custom_data_command(command, &[Status::AboutToSend, Status::AlreadyOpen])
        .await?;
    let mut reader = BufReader::new(stream);
    let mut lines = Vec::new();
    let mut line = Vec::new();
    loop {
        line.clear();
        let read = (&mut reader)
            .take(LIST_MAX_LINE + 1)
            .read_until(b'\n', &mut line)
            .await
            .map_err(FtpError::ConnectionError)?;
        if read == 0 {
            break;
        }
        if read as u64 > LIST_MAX_LINE {
            return Ok(None);
        }
        let bytes = line.strip_suffix(b"\n").unwrap_or(&line);
        let bytes = bytes.strip_suffix(b"\r").unwrap_or(bytes);
        if bytes.is_empty() {
            continue;
        }
        if lines.len() >= limit {
            return Ok(None);
        }
        lines.push(String::from_utf8_lossy(bytes).into_owned());
    }
    reader.into_inner().finish().await?;
    Ok(Some(lines))
}

/// Uma linha da listagem remota.
#[derive(Debug, PartialEq)]
enum Entry {
    /// Linha sem arquivo (total, pasta atual ou pasta pai).
    Skip,
    File(String),
    Dir(String),
    /// Link ou tipo desconhecido: nunca seguido nem apagado.
    Kept(String),
}

fn unknown_format(line: &str) -> String {
    format!("Listagem em formato desconhecido: {line}")
}

/// Linha do MLSD: "fato=valor;...; nome" (o nome pode ter espacos e ";"); comecando com espaco,
/// nao tem fatos. Nao usa o parser do suppaftp: ele recusa type=OS.unix=slink:... (vsftpd,
/// ProFTPD).
fn parse_mlsd(line: &str) -> Result<Entry, String> {
    let line = line.trim_end_matches(['\r', '\n']);
    let (facts, name) = match line.strip_prefix(' ') {
        Some(name) => ("", name),
        None => line.split_once("; ").ok_or_else(|| unknown_format(line))?,
    };
    let kind = facts.split(';').find_map(|fact| {
        let (key, value) = fact.split_once('=')?;
        key.trim()
            .eq_ignore_ascii_case("type")
            .then(|| value.trim().to_ascii_lowercase())
    });
    let name = name.to_owned();
    Ok(match kind.as_deref() {
        Some("file") => Entry::File(name),
        Some("dir") => Entry::Dir(name),
        Some("cdir" | "pdir") => Entry::Skip,
        // link, OS.unix=slink:..., OS.unix=symlink, sem type ou outro valor.
        _ => Entry::Kept(name),
    })
}

/// Linha do LIST (formato POSIX "ls -l", DOS/IIS ou, raro, MLST).
fn parse_list(line: &str) -> Result<Entry, String> {
    let line = line.trim_end_matches('\r');
    if line.trim().is_empty() || line.starts_with("total ") {
        return Ok(Entry::Skip);
    }
    // Nao usa File::try_from: o parser MLST dele aceita qualquer texto como nome de arquivo
    // ("lixo" viraria um arquivo a apagar). MLST so com o fato type.
    let file = match ListParser::parse_posix(line).or_else(|_| ListParser::parse_dos(line)) {
        Ok(file) => file,
        Err(_) if looks_like_mlst(line) => return parse_mlsd(line),
        Err(_) => return Err(unknown_format(line)),
    };
    let name = file.name().to_owned();
    Ok(if file.is_directory() {
        Entry::Dir(name)
    } else if file.is_symlink() {
        Entry::Kept(name)
    } else {
        Entry::File(name)
    })
}

fn looks_like_mlst(line: &str) -> bool {
    line.split_once("; ").is_some_and(|(facts, _)| {
        facts.split(';').any(|fact| {
            fact.split_once('=')
                .is_some_and(|(key, _)| key.trim().eq_ignore_ascii_case("type"))
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runs::runner::connectors::ftp_tests::{
        PASSWORD, exchange, ftp_integration, listen, login,
    };
    use std::path::PathBuf;
    use tokio::io::{AsyncRead, AsyncWrite};

    #[test]
    fn configuracao_da_integracao_e_padroes() {
        let mut integration = ftp_integration(21, "", &[], "senha-falsa");
        integration.settings.remove("port");
        let settings = Settings::of(&integration).unwrap();
        assert_eq!(settings.port, 21);
        assert_eq!(settings.security, Security::Explicit);
        assert!(settings.verify_cert);
        assert!(settings.passive);
        assert_eq!(settings.timeout, Duration::from_secs(30));
        assert_eq!(settings.security_label(), "TLS explicito");
        assert_eq!(settings.to_string(), "deploy@127.0.0.1:21");
        assert!(!format!("{settings:?}").contains("senha-falsa"));

        integration.settings.extend([
            ("tls".into(), "implicit".into()),
            ("host".into(), "[::1]".into()),
        ]);
        let settings = Settings::of(&integration).unwrap();
        assert_eq!(settings.host, "::1");
        assert_eq!(settings.port, 990);
        assert_eq!(settings.security_label(), "TLS implicito");
        assert_eq!(settings.to_string(), "deploy@[::1]:990");

        for (tls, expected) in [
            ("none", "sem TLS"),
            ("explicit", "TLS explicito, sem verificar o certificado"),
            ("implicit", "TLS implicito, sem verificar o certificado"),
        ] {
            let integration = ftp_integration(21, tls, &[("verify_cert", "false")], "senha-falsa");
            assert_eq!(
                Settings::of(&integration).unwrap().security_label(),
                expected
            );
        }

        for (key, value, expected) in [
            ("host", "", "Informe o servidor (host) na integracao."),
            ("username", "", "Informe o usuario na integracao."),
            (
                "username",
                "deploy\r",
                "O usuario e a senha do FTP nao podem ter quebras de linha.",
            ),
            ("port", "99999", "Porta invalida na integracao: 99999"),
            (
                "tls",
                "ssl",
                "Seguranca invalida na integracao: ssl (use explicit, implicit ou none)",
            ),
            (
                "verify_cert",
                "x",
                "Valor invalido em verify_cert: x (use true ou false).",
            ),
            (
                "mode",
                "x",
                "Modo invalido na integracao: x (use passive ou active)",
            ),
            (
                "timeout_secs",
                "0",
                "Tempo limite invalido na integracao: 0 (use de 1 a 600 segundos)",
            ),
            (
                "timeout_secs",
                "601",
                "Tempo limite invalido na integracao: 601 (use de 1 a 600 segundos)",
            ),
        ] {
            let integration = ftp_integration(21, "", &[(key, value)], "senha-falsa");
            assert_eq!(Settings::of(&integration).unwrap_err(), expected);
        }
        let missing = ftp_integration(21, "", &[], "");
        assert_eq!(
            Settings::of(&missing).unwrap_err(),
            "Informe a senha na integracao."
        );
        let multiline = ftp_integration(21, "", &[], "senha\n");
        assert_eq!(
            Settings::of(&multiline).unwrap_err(),
            "O usuario e a senha do FTP nao podem ter quebras de linha."
        );
    }

    #[test]
    fn reconhece_utf8_na_resposta_do_feat() {
        let reply = |status, body: &str| Response::new(status, body.as_bytes().to_vec());
        for (status, body, expected) in [
            (
                Status::System,
                "211-Features\r\n MDTM\r\n utf8\r\n211 End\r\n",
                true,
            ),
            (Status::System, "211-Features\r\nUTF8\r\n211 End\r\n", true),
            (
                Status::System,
                "211-Features\r\n MDTM\r\n UTF8X\r\n211 End\r\n",
                false,
            ),
            (Status::System, "211 Sem recursos extras\r\n", false),
            (
                Status::NotImplemented,
                "502 Comando nao implementado\r\n",
                false,
            ),
        ] {
            assert_eq!(supports_utf8(&reply(status, body)), expected, "{body}");
        }
    }

    #[test]
    fn descreve_erros_do_ftp() {
        let reply = Response::new(Status::NotLoggedIn, b"530 Login incorrect.\r\n".to_vec());
        assert_eq!(
            describe(&FtpError::UnexpectedResponse(reply)),
            "530 Login incorrect."
        );
        assert_eq!(
            describe(&FtpError::BadResponse),
            "resposta invalida do servidor"
        );
        assert_eq!(describe(&FtpError::SecureError("erro".into())), "TLS: erro");
    }

    #[test]
    fn listagem_mlsd_e_list() {
        let file = |name: &str| Entry::File(name.into());
        let dir = |name: &str| Entry::Dir(name.into());
        let kept = |name: &str| Entry::Kept(name.into());
        for (line, expected) in [
            (
                "type=file;size=3;modify=20240101000000; index.php",
                file("index.php"),
            ),
            ("type=dir;modify=20240101000000; src", dir("src")),
            ("type=cdir; /site", Entry::Skip),
            ("type=pdir; ..", Entry::Skip),
            ("type=OS.unix=slink:/etc; atalho", kept("atalho")),
            ("TYPE=link; atalho", kept("atalho")),
            (
                "type=file; nome com espaço.txt",
                file("nome com espaço.txt"),
            ),
            ("type=file; a; b.txt", file("a; b.txt")),
            (" sem-fatos.txt", kept("sem-fatos.txt")),
        ] {
            assert_eq!(parse_mlsd(line).unwrap(), expected, "{line}");
        }
        for (line, expected) in [
            (
                "-rw-r--r-- 1 deploy deploy 12 Jan 01 12:00 index.php",
                file("index.php"),
            ),
            (
                "drwxr-xr-x 2 deploy deploy 4096 Jan 01 12:00 src",
                dir("src"),
            ),
            (
                "lrwxrwxrwx 1 deploy deploy 4 Jan 01 12:00 atalho -> /etc",
                kept("atalho"),
            ),
            ("total 12", Entry::Skip),
            ("01-19-24  03:19PM       <DIR>          pub", dir("pub")),
            (
                "01-19-24  03:19PM                  403 readme.txt",
                file("readme.txt"),
            ),
            ("type=file;size=3; index.php", file("index.php")),
        ] {
            assert_eq!(parse_list(line).unwrap(), expected, "{line}");
        }
        for line in ["lixo", "a; b"] {
            let error = parse_list(line).unwrap_err();
            assert!(
                error.contains("Listagem em formato desconhecido"),
                "{error}"
            );
        }
        assert!(parse_mlsd("lixo").is_err());
    }

    #[test]
    fn caminho_com_quebra_de_linha_e_recusado() {
        for path in ["a\r\nDELE x", "a\nb", "a\0b"] {
            let error = check_path(path).unwrap_err();
            assert!(
                error.starts_with("Nome com quebra de linha nao pode ser enviado por FTP: "),
                "{error}"
            );
        }
        assert_eq!(check_path("/site/nome com espaço.txt"), Ok(()));
        // "\" separa pastas no IIS FTP: "..\..\web.config" sairia do destino.
        for path in [
            "/site/..\\..\\web.config",
            "/site/a\\b.txt",
            "/site/../x",
            "../x",
        ] {
            let error = check_path(path).unwrap_err();
            assert!(error.starts_with("Caminho com \"\\\" ou \"..\""), "{error}");
        }
        assert_eq!(check_path("/site/..arquivo/a..b.txt"), Ok(()));
    }

    fn options(target: &str) -> Options {
        Options {
            source: PathBuf::from("/repo/public"),
            target: target.into(),
            changed_only: true,
            delete_removed: false,
            ignore: transfer::Ignore::new("").unwrap(),
        }
    }

    #[test]
    fn chave_do_destino_usa_a_porta_efetiva() {
        let options = options("/site");
        let key = |port: Option<&str>, tls: &str| {
            let mut integration = ftp_integration(21, tls, &[], "senha-falsa");
            match port {
                Some(port) => integration.settings.insert("port".into(), port.into()),
                None => integration.settings.remove("port"),
            };
            let settings = Settings::of(&integration).unwrap();
            let dest = destination(&integration, &settings, &options);
            assert_eq!(dest.kind, "ftp");
            assert_eq!(dest.label, "Servidor FTP:/site");
            assert!(!dest.key.contains("senha-falsa"));
            dest.key
        };
        let explicit = key(None, "explicit");
        let implicit = key(None, "implicit");
        assert_eq!(
            explicit,
            r#"ftp|[1,["127.0.0.1","21","deploy"],"/repo/public","/site"]"#
        );
        assert!(
            implicit.contains(r#"["127.0.0.1","990","deploy"]"#),
            "{implicit}"
        );
        assert_ne!(explicit, implicit);
        assert_eq!(key(Some("2121"), "explicit"), key(Some("2121"), "implicit"));
        assert!(key(Some("2121"), "none").contains(r#""2121""#));
    }

    #[test]
    fn reconhece_mlsd_na_resposta_do_feat() {
        let reply = |status, body: &str| Response::new(status, body.as_bytes().to_vec());
        for (body, expected) in [
            (
                "211-Features\r\n MLST type*;size*;modify*;\r\n211 End\r\n",
                true,
            ),
            ("211-Features\r\n mlsd\r\n211 End\r\n", true),
            ("211-Features\r\n MDTM\r\n UTF8\r\n211 End\r\n", false),
        ] {
            assert_eq!(
                supports_mlsd(&reply(Status::System, body)),
                expected,
                "{body}"
            );
        }
        assert!(!supports_mlsd(&reply(
            Status::NotImplemented,
            "502 MLST nao\r\n"
        )));
    }

    // Servidor roteirizado: confere a ordem exata dos comandos nos casos que o libunftp nao
    // reproduz (550 ambiguo, servidor que nao renomeia por cima, MLSD recusado).

    /// Le um comando que comeca com `prefix`, responde e devolve a linha.
    async fn expect<S: AsyncRead + AsyncWrite + Unpin>(
        control: &mut BufReader<S>,
        prefix: &str,
        reply: &str,
    ) -> String {
        let mut line = String::new();
        control.read_line(&mut line).await.unwrap();
        let line = line.trim_end_matches("\r\n").to_owned();
        assert!(line.starts_with(prefix), "Comando FTP inesperado: {line}");
        control.get_mut().write_all(reply.as_bytes()).await.unwrap();
        line
    }

    /// PASV + comando de dados: Ok(linhas) manda a listagem e 226; Err(resposta) recusa.
    async fn data_command(
        control: &mut BufReader<TcpStream>,
        command: &str,
        reply: Result<&str, &str>,
    ) {
        let (data, port) = listen().await;
        let [hi, lo] = port.to_be_bytes();
        exchange(
            control,
            "PASV",
            &format!("227 Entering Passive Mode (127,0,0,1,{hi},{lo})\r\n"),
        )
        .await;
        let (mut tcp, _) = data.accept().await.unwrap();
        match reply {
            Ok(lines) => {
                exchange(control, command, "150 Listing\r\n").await;
                tcp.write_all(lines.as_bytes()).await.unwrap();
                tcp.shutdown().await.unwrap();
                drop(tcp);
                control
                    .get_mut()
                    .write_all(b"226 Transfer complete\r\n")
                    .await
                    .unwrap();
            }
            Err(reply) => exchange(control, command, reply).await,
        }
    }

    /// Login sem TLS e o FEAT do servidor roteirizado.
    async fn scripted(listener: tokio::net::TcpListener, feat: &str) -> BufReader<TcpStream> {
        let mut control = BufReader::new(listener.accept().await.unwrap().0);
        login(&mut control).await;
        exchange(&mut control, "TYPE I", "200 Binary mode\r\n").await;
        exchange(&mut control, "FEAT", feat).await;
        control
    }

    async fn remote_of(port: u16) -> (Settings, Connected) {
        let integration = ftp_integration(port, "none", &[("timeout_secs", "3")], PASSWORD);
        let settings = Settings::of(&integration).unwrap();
        let connected = connect(&settings).await.unwrap();
        (settings, connected)
    }

    async fn finish_script(task: tokio::task::JoinHandle<()>) {
        tokio::time::timeout(Duration::from_secs(5), task)
            .await
            .unwrap()
            .unwrap();
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn apagar_com_550_so_diz_que_nao_existia_depois_do_size_e_do_nlst() {
        let (listener, port) = listen().await;
        let task = tokio::spawn(async move {
            let mut control = scripted(listener, "502 Not implemented\r\n").await;
            // Sem permissao, mas existe: o SIZE responde.
            exchange(
                &mut control,
                "DELE /site/a.txt",
                "550 Permission denied\r\n",
            )
            .await;
            exchange(&mut control, "SIZE /site/a.txt", "213 5\r\n").await;
            // O SIZE tambem da 550, mas a pasta pai ainda lista o arquivo.
            exchange(
                &mut control,
                "DELE /site/b.txt",
                "550 Permission denied\r\n",
            )
            .await;
            exchange(
                &mut control,
                "SIZE /site/b.txt",
                "550 Permission denied\r\n",
            )
            .await;
            data_command(
                &mut control,
                "NLST /site",
                Ok("/site/a.txt\r\n/site/b.txt\r\n"),
            )
            .await;
            // Ninguem mostra o arquivo: ja nao existia.
            exchange(&mut control, "DELE /site/c.txt", "550 No such file\r\n").await;
            exchange(&mut control, "SIZE /site/c.txt", "550 No such file\r\n").await;
            data_command(&mut control, "NLST /site", Ok("a.txt\r\nb.txt\r\n")).await;
            // A pasta pai sumiu (NLST 550): tambem ja nao existia.
            exchange(
                &mut control,
                "DELE /site/velha/d.txt",
                "550 No such file\r\n",
            )
            .await;
            exchange(
                &mut control,
                "SIZE /site/velha/d.txt",
                "550 No such file\r\n",
            )
            .await;
            data_command(
                &mut control,
                "NLST /site/velha",
                Err("550 No such directory\r\n"),
            )
            .await;
            // Outro erro do DELE nao e ambiguo.
            exchange(&mut control, "DELE /site/e.txt", "450 Busy\r\n").await;
            // close: apaga o temporario que ficou pendente e so entao sai.
            exchange(
                &mut control,
                "DELE /site/.deployer-pendente.tmp",
                "250 Deleted\r\n",
            )
            .await;
            exchange(&mut control, "QUIT", "221 Bye\r\n").await;
        });
        let options = options("/site");
        let (settings, connected) = remote_of(port).await;
        assert!(!connected.mlsd);
        let mut remote = FtpRemote::new(connected, &options, &settings, true);
        assert_eq!(
            remote.delete("a.txt").await.unwrap_err(),
            "Falha ao apagar /site/a.txt: 550 Permission denied"
        );
        assert_eq!(
            remote.delete("b.txt").await.unwrap_err(),
            "Falha ao apagar /site/b.txt: 550 Permission denied"
        );
        assert_eq!(remote.delete("c.txt").await, Ok(false));
        assert_eq!(remote.delete("velha/d.txt").await, Ok(false));
        assert_eq!(
            remote.delete("e.txt").await.unwrap_err(),
            "Falha ao apagar /site/e.txt: 450 Busy"
        );
        remote
            .close(Some("/site/.deployer-pendente.tmp".into()))
            .await;
        finish_script(task).await;
    }

    /// Rename por cima recusado com o destino existente: o antigo vira a copia (devolvida) e o
    /// temporario e renomeado de novo. Nunca um DELE do antigo antes disso.
    async fn backup_old(control: &mut BufReader<TcpStream>, temp: &str) -> String {
        exchange(control, &format!("RNFR {temp}"), "350 Ready\r\n").await;
        exchange(control, "RNTO /site/a.txt", "550 File exists\r\n").await;
        exchange(control, "SIZE /site/a.txt", "213 3\r\n").await;
        exchange(control, "RNFR /site/a.txt", "350 Ready\r\n").await;
        let line = expect(control, "RNTO /site/.deployer-", "250 Renamed\r\n").await;
        exchange(control, &format!("RNFR {temp}"), "350 Ready\r\n").await;
        line["RNTO ".len()..].to_owned()
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn servidor_que_nao_renomeia_por_cima_nunca_perde_o_arquivo_antigo() {
        let (listener, port) = listen().await;
        let task = tokio::spawn(async move {
            let mut control = scripted(listener, "502 Not implemented\r\n").await;
            // 1. O novo entra no lugar: so entao a copia do antigo e apagada.
            let backup = backup_old(&mut control, "/site/.deployer-1.tmp").await;
            exchange(&mut control, "RNTO /site/a.txt", "250 Renamed\r\n").await;
            exchange(&mut control, &format!("DELE {backup}"), "250 Deleted\r\n").await;
            // 2. O novo nao entra: o antigo volta para o lugar.
            let backup = backup_old(&mut control, "/site/.deployer-2.tmp").await;
            exchange(&mut control, "RNTO /site/a.txt", "553 Not allowed\r\n").await;
            exchange(&mut control, &format!("RNFR {backup}"), "350 Ready\r\n").await;
            exchange(&mut control, "RNTO /site/a.txt", "250 Renamed\r\n").await;
            // 3. Nem a devolucao funciona: a mensagem diz onde o antigo ficou.
            let backup = backup_old(&mut control, "/site/.deployer-3.tmp").await;
            exchange(&mut control, "RNTO /site/a.txt", "553 Not allowed\r\n").await;
            exchange(&mut control, &format!("RNFR {backup}"), "350 Ready\r\n").await;
            exchange(&mut control, "RNTO /site/a.txt", "550 Nope\r\n").await;
            // 4. Recusado e o destino nao existe: falha sem mexer em nada.
            exchange(&mut control, "RNFR /site/.deployer-4.tmp", "350 Ready\r\n").await;
            exchange(&mut control, "RNTO /site/b.txt", "550 Nope\r\n").await;
            exchange(&mut control, "SIZE /site/b.txt", "550 No such file\r\n").await;
            // 5. Outro erro do rename nao tenta a copia.
            exchange(&mut control, "RNFR /site/.deployer-5.tmp", "350 Ready\r\n").await;
            exchange(&mut control, "RNTO /site/b.txt", "452 Disk full\r\n").await;
            // 6. Nem a copia do antigo e aceita: o antigo fica no lugar.
            exchange(&mut control, "RNFR /site/.deployer-6.tmp", "350 Ready\r\n").await;
            exchange(&mut control, "RNTO /site/a.txt", "550 File exists\r\n").await;
            exchange(&mut control, "SIZE /site/a.txt", "213 3\r\n").await;
            exchange(&mut control, "RNFR /site/a.txt", "350 Ready\r\n").await;
            expect(&mut control, "RNTO /site/.deployer-", "550 Locked\r\n").await;
            exchange(&mut control, "QUIT", "221 Bye\r\n").await;
        });
        let options = options("/site");
        let (settings, connected) = remote_of(port).await;
        let mut remote = FtpRemote::new(connected, &options, &settings, true);
        // `pending` como o upload deixa: o temporario recem-enviado.
        let mut publish = async |temp: &str, target: &str| {
            let mut pending = Some(temp.to_owned());
            let result = remote.publish(temp, target, &mut pending).await;
            (result, pending)
        };
        let (result, pending) = publish("/site/.deployer-1.tmp", "/site/a.txt").await;
        assert_eq!(result, Ok(()));
        assert_eq!(pending, None);

        let (result, pending) = publish("/site/.deployer-2.tmp", "/site/a.txt").await;
        assert_eq!(
            result.unwrap_err(),
            format!("Falha ao publicar /site/a.txt: 553 Not allowed{TEMP_HINT}")
        );
        // O antigo voltou: o temporario e apagado como pendente.
        assert_eq!(pending.as_deref(), Some("/site/.deployer-2.tmp"));

        let (result, pending) = publish("/site/.deployer-3.tmp", "/site/a.txt").await;
        let error = result.unwrap_err();
        assert!(
            error.starts_with(
                "Falha ao publicar /site/a.txt: 553 Not allowed (o arquivo antigo ficou em /site/.deployer-"
            ),
            "{error}"
        );
        assert!(error.ends_with(TEMP_HINT), "{error}");
        assert_eq!(pending.as_deref(), Some("/site/.deployer-3.tmp"));

        let (result, pending) = publish("/site/.deployer-4.tmp", "/site/b.txt").await;
        assert_eq!(
            result.unwrap_err(),
            format!("Falha ao publicar /site/b.txt: 550 Nope{TEMP_HINT}")
        );
        assert_eq!(pending.as_deref(), Some("/site/.deployer-4.tmp"));

        let (result, _) = publish("/site/.deployer-5.tmp", "/site/b.txt").await;
        assert_eq!(
            result.unwrap_err(),
            format!("Falha ao publicar /site/b.txt: 452 Disk full{TEMP_HINT}")
        );

        let (result, pending) = publish("/site/.deployer-6.tmp", "/site/a.txt").await;
        assert_eq!(
            result.unwrap_err(),
            format!("Falha ao publicar /site/a.txt: 550 Locked{TEMP_HINT}")
        );
        assert_eq!(pending.as_deref(), Some("/site/.deployer-6.tmp"));
        remote.close(None).await;
        finish_script(task).await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn listagem_usa_list_quando_o_mlsd_e_recusado_e_recusa_formato_desconhecido() {
        let (listener, port) = listen().await;
        let task = tokio::spawn(async move {
            let mut control = scripted(
                listener,
                "211-Features\r\n MLST type*;size*;\r\n211 End\r\n",
            )
            .await;
            data_command(&mut control, "MLSD /site", Err("500 Unknown command\r\n")).await;
            data_command(
                &mut control,
                "LIST /site",
                Ok(concat!(
                    "total 4\r\n",
                    "drwxr-xr-x 2 deploy deploy 4096 Jan 01 12:00 .\r\n",
                    "-rw-r--r-- 1 deploy deploy 12 Jan 01 12:00 index.php\r\n",
                    "-rw-r--r-- 1 deploy deploy 1 Jan 01 12:00 debug.log\r\n",
                    "drwxr-xr-x 2 deploy deploy 4096 Jan 01 12:00 src\r\n",
                    "lrwxrwxrwx 1 deploy deploy 4 Jan 01 12:00 atalho -> /etc\r\n",
                )),
            )
            .await;
            // Daqui em diante, so LIST.
            data_command(
                &mut control,
                "LIST /site/src",
                Ok("01-19-24  03:19PM                  403 app.js\r\n"),
            )
            .await;
            data_command(&mut control, "LIST /site", Ok("lixo\r\n")).await;
            exchange(&mut control, "QUIT", "221 Bye\r\n").await;
        });
        let mut options = options("/site");
        options.ignore = transfer::Ignore::new("*.log").unwrap();
        let (settings, connected) = remote_of(port).await;
        assert!(connected.mlsd);
        let mut remote = FtpRemote::new(connected, &options, &settings, true);
        let listing = remote.list().await.unwrap();
        assert_eq!(listing.files, ["index.php", "src/app.js"]);
        assert_eq!(listing.dirs, ["src"]);
        assert_eq!(listing.kept, 1);
        assert!(!remote.mlsd);
        assert_eq!(
            remote.list().await.err().unwrap(),
            "Listagem em formato desconhecido: lixo"
        );
        remote.close(None).await;
        finish_script(task).await;
    }
}
