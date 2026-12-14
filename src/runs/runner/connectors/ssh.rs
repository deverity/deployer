//! SSH: roda `script` num servidor externo (integracao ssh; `workdir` = pasta remota).
//!
//! Contrato:
//! - `connect` (usado tambem por sftp.rs): TCP + handshake + autenticacao com limite de 15 s.
//!   Autentica com a chave privada se houver (e, se ela for recusada, com a senha), senao com a
//!   senha.
//! - Chave do servidor: impressao "SHA256:..." (como `ssh-keygen -l`). Se a integracao tem
//!   `host_key` e ela nao bate, a conexao e recusada antes de mandar qualquer credencial. Vazia =
//!   confianca no primeiro uso: `open` aceita a chave e so a grava na integracao depois de
//!   autenticar com sucesso (o log mostra a impressao gravada).
//! - "Testar conexao" com `host_key` vazia faz so o handshake e devolve a impressao, sem mandar
//!   senha nem chave; a interface oferece "Confiar nesta chave" e o teste seguinte autentica.
//! - `run`: o script vai pelo STDIN de `bash -s` (ou `sh -s`), com `set -e`, os `export` das
//!   variaveis do run e o `cd` para o workdir no topo; nada disso aparece na linha de comando do
//!   servidor. O script da acao vai dentro de `{ ... } </dev/null`: o shell le o grupo inteiro
//!   antes de rodar e os comandos recebem /dev/null como entrada, entao um comando que le o stdin
//!   (mysql, docker exec -i, ssh, read) nao engole as linhas seguintes do script. O proprio shell
//!   remoto expande ${VAR} no script (como na acao shell local), por isso o script nao passa por
//!   `ctx.expand` (valores com aspas ou $(...) nao viram codigo). O `workdir` passa por
//!   `expand_required`: variavel inexistente ou vazia falha o passo antes de conectar.
//! - stdout -> log "out", stderr -> log "err", linha a linha. Exit status do canal = codigo do passo.
//! - `timeout_secs` (sem padrao = sem limite, conta desde a conexao) -> "Tempo limite de N s
//!   atingido" e Some(124). Cancelamento -> TERM e, se necessario, KILL; fecha canal e sessao, Ok(None).

use super::*;
use russh::client;
use russh::keys::{
    Algorithm, HashAlg, PrivateKey, PrivateKeyWithHashAlg, PublicKey, PublicKeyOrCertificate,
    decode_secret_key,
};
use russh::{Channel, ChannelMsg, Disconnect, Sig};
use std::future::Future;
use std::sync::{Arc, Mutex};
use tokio::time::Instant;

/// Limite para TCP + handshake + autenticacao.
pub(super) const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
/// Codigo de saida quando o tempo limite da acao estoura (mesmo do `timeout` do coreutils).
pub(super) const TIMEOUT_EXIT: i32 = 124;
/// Linha sem quebra maior que isso e escrita no log assim mesmo (protege a memoria).
const MAX_LINE: usize = 64 * 1024;
/// Espera maxima para os passos de encerramento (signal, close, disconnect).
const CLOSE_TIMEOUT: Duration = Duration::from_secs(2);

pub(super) type Session = client::Handle<Client>;

/// Handler do cliente russh: confere a chave do servidor e guarda a impressao vista.
pub(super) struct Client {
    expected: Option<String>,
    seen: Arc<Mutex<Option<String>>>,
}

impl client::Handler for Client {
    type Error = russh::Error;

    async fn check_server_key(
        &mut self,
        server_public_key: &PublicKeyOrCertificate,
    ) -> Result<bool, Self::Error> {
        let found = fingerprint(&server_public_key.public_key());
        let accepted = self
            .expected
            .as_ref()
            .is_none_or(|expected| *expected == found);
        *self.seen.lock().unwrap() = Some(found);
        Ok(accepted)
    }
}

/// Impressao da chave no formato do `ssh-keygen -l` ("SHA256:<base64 sem =>").
pub(super) fn fingerprint(key: &PublicKey) -> String {
    key.fingerprint(HashAlg::Sha256).to_string()
}

/// Servidor, porta e usuario da integracao.
#[derive(Debug)]
pub(super) struct Target {
    pub(super) host: String,
    pub(super) port: u16,
    pub(super) username: String,
}

impl Target {
    pub(super) fn of(integration: &Integration) -> Result<Target, String> {
        let host = integration.setting("host").trim().to_owned();
        if host.is_empty() {
            return Err("Informe o servidor (host) na integracao.".into());
        }
        let username = integration.setting("username").trim().to_owned();
        if username.is_empty() {
            return Err("Informe o usuario na integracao.".into());
        }
        let port = match integration.setting("port").trim() {
            "" => 22,
            port => match port.parse::<u16>() {
                Ok(port) if port > 0 => port,
                _ => return Err(format!("Porta invalida na integracao: {port}")),
            },
        };
        Ok(Target {
            host,
            port,
            username,
        })
    }

    /// "host:porta" das mensagens.
    fn address(&self) -> String {
        format!("{}:{}", self.host, self.port)
    }
}

impl std::fmt::Display for Target {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}@{}:{}", self.username, self.host, self.port)
    }
}

/// Conexao autenticada.
pub(super) struct Connected {
    pub(super) session: Session,
    /// Impressao da chave apresentada pelo servidor.
    pub(super) fingerprint: String,
}

/// Falha ao conectar/autenticar, com a mensagem para o usuario.
#[derive(Debug)]
pub(super) struct ConnectError {
    pub(super) message: String,
    /// Impressao da chave do servidor, se o handshake chegou a acontecer.
    pub(super) fingerprint: Option<String>,
}

impl ConnectError {
    fn new(message: impl Into<String>, fingerprint: Option<String>) -> Self {
        Self {
            message: message.into(),
            fingerprint,
        }
    }
}

/// Impressao esperada a partir do `host_key` da integracao. Aceita "SHA256:...", a saida do
/// `ssh-keygen -l` ou uma linha de chave publica (authorized_keys / known_hosts).
pub(super) fn expected_fingerprint(setting: &str) -> Result<Option<String>, String> {
    let setting = setting.trim();
    if setting.is_empty() {
        return Ok(None);
    }
    let tokens: Vec<&str> = setting.split_whitespace().collect();
    if let Some(sha) = tokens.iter().find(|token| token.starts_with("SHA256:")) {
        return Ok(Some((*sha).to_owned()));
    }
    for pair in tokens.windows(2) {
        if let Ok(key) = PublicKey::from_openssh(&format!("{} {}", pair[0], pair[1])) {
            return Ok(Some(fingerprint(&key)));
        }
    }
    Err(format!(
        "A chave do servidor gravada na integracao ({setting}) nao e uma impressao SHA256 valida. \
         Apague o campo para gravar a do proximo acesso ou cole a impressao \"SHA256:...\"."
    ))
}

fn load_private_key(integration: &Integration) -> Result<Option<PrivateKey>, String> {
    let pem = integration.secret("private_key").replace("\r\n", "\n");
    let pem = pem.trim();
    if pem.is_empty() {
        return Ok(None);
    }
    let passphrase = integration.secret("passphrase");
    let passphrase = (!passphrase.is_empty()).then_some(passphrase);
    decode_secret_key(&format!("{pem}\n"), passphrase)
        .map(Some)
        .map_err(|error| {
            format!(
                "Chave privada da integracao invalida (use o formato OpenSSH ou PEM) ou senha da \
                 chave incorreta: {error}"
            )
        })
}

/// TCP + troca de chaves (nenhuma credencial vai ao servidor). Devolve a sessao ainda sem
/// autenticar e a impressao da chave apresentada; com `expected`, chave diferente e recusada.
async fn handshake(
    target: &Target,
    expected: Option<&str>,
    seen: &Arc<Mutex<Option<String>>>,
) -> Result<(Session, String), ConnectError> {
    let address = target.address();
    let config = Arc::new(client::Config {
        keepalive_interval: Some(Duration::from_secs(30)),
        ..Default::default()
    });
    let handler = Client {
        expected: expected.map(str::to_owned),
        seen: seen.clone(),
    };
    let connected = client::connect(config, (target.host.as_str(), target.port), handler).await;
    let found = seen.lock().unwrap().clone();
    let session = match connected {
        Ok(session) => session,
        Err(error) => {
            if let (Some(expected), Some(found)) = (expected, &found)
                && expected != found
            {
                return Err(ConnectError::new(
                    format!(
                        "A chave do servidor {address} nao confere com a gravada na integracao \
                         (esperada {expected}, recebida {found}). Pode ser um ataque (alguem no \
                         meio da conexao) ou o servidor foi trocado/reinstalado. Se a troca for \
                         esperada, atualize a chave do servidor na integracao."
                    ),
                    Some(found.clone()),
                ));
            }
            return Err(ConnectError::new(
                format!("Falha ao conectar em {address}: {error}"),
                found,
            ));
        }
    };
    match found {
        Some(found) => Ok((session, found)),
        None => {
            disconnect(&session).await;
            Err(ConnectError::new(
                format!("Chave do servidor {address} indisponivel"),
                None,
            ))
        }
    }
}

/// Autentica com a chave privada (e, se recusada, com a senha) ou so com a senha. Falhou =
/// desconecta e explica.
async fn authenticate(
    session: &mut Session,
    target: &Target,
    key: Option<PrivateKey>,
    password: &str,
    found: &str,
) -> Result<(), ConnectError> {
    let address = target.address();
    let network = |error: russh::Error| {
        ConnectError::new(
            format!("Falha na autenticacao em {address}: {error}"),
            Some(found.to_owned()),
        )
    };
    let mut tried = Vec::new();
    let mut authenticated = false;
    if let Some(key) = key {
        let hash = if matches!(key.algorithm(), Algorithm::Rsa { .. }) {
            session
                .best_supported_rsa_hash()
                .await
                .ok()
                .flatten()
                .flatten()
        } else {
            None
        };
        let result = session
            .authenticate_publickey(
                target.username.as_str(),
                PrivateKeyWithHashAlg::new(Arc::new(key), hash),
            )
            .await
            .map_err(network)?;
        authenticated = result.success();
        tried.push("chave privada");
    }
    if !authenticated && !password.is_empty() {
        let result = session
            .authenticate_password(target.username.as_str(), password)
            .await
            .map_err(network)?;
        authenticated = result.success();
        tried.push("senha");
    }
    if authenticated {
        return Ok(());
    }
    let _ = tokio::time::timeout(CLOSE_TIMEOUT, disconnect(session)).await;
    Err(ConnectError::new(
        format!(
            "Autenticacao recusada pelo servidor {address} para o usuario {} \
             (tentativa com {}). Confira o usuario e as credenciais na integracao.",
            target.username,
            tried.join(" e ")
        ),
        Some(found.to_owned()),
    ))
}

/// Confianca no primeiro uso: grava a chave ja autenticada na integracao (se outro run gravou
/// outra antes, recusa) e registra a impressao no log do passo.
async fn pin(
    ctx: &ActionCtx<'_>,
    integration: &Integration,
    session: &Session,
    target: &Target,
    found: &str,
) -> Result<(), ConnectError> {
    let address = target.address();
    let fail = |message: String| ConnectError::new(message, Some(found.to_owned()));
    let pinned = match ctx
        .runner
        .db
        .pin_integration_host_key(integration.id, found)
    {
        Ok(pinned) => pinned,
        Err(error) => {
            disconnect(session).await;
            return Err(fail(format!(
                "Falha ao fixar a chave do servidor {address}: {error}"
            )));
        }
    };
    if expected_fingerprint(&pinned).ok().flatten().as_deref() != Some(found) {
        disconnect(session).await;
        return Err(fail(format!(
            "A chave do servidor {address} nao confere com a gravada na integracao (esperada {pinned}, recebida {found})."
        )));
    }
    ctx.log
        .write(
            "sys",
            &format!(
                "Chave do servidor {found} gravada na integracao (confianca no primeiro uso; \
                 os proximos acessos so aceitam esta chave)"
            ),
        )
        .map_err(|error| fail(error.to_string()))
}

/// Conecta e autentica no servidor da integracao (limite de 15 s). Com `action` e `host_key`
/// vazia, grava a chave do servidor so depois de autenticar.
async fn connect(
    integration: &Integration,
    action: Option<&ActionCtx<'_>>,
) -> Result<Connected, ConnectError> {
    let target = Target::of(integration).map_err(|message| ConnectError::new(message, None))?;
    let expected = expected_fingerprint(integration.setting("host_key"))
        .map_err(|message| ConnectError::new(message, None))?;
    let key = load_private_key(integration).map_err(|message| ConnectError::new(message, None))?;
    let password = integration.secret("password");
    if key.is_none() && password.is_empty() {
        return Err(ConnectError::new(
            "Informe a senha ou a chave privada na integracao.",
            None,
        ));
    }
    let seen = Arc::new(Mutex::new(None::<String>));

    let attempt = async {
        let (mut session, found) = handshake(&target, expected.as_deref(), &seen).await?;
        authenticate(&mut session, &target, key, password, &found).await?;
        if expected.is_none()
            && let Some(ctx) = action
        {
            pin(ctx, integration, &session, &target, &found).await?;
        }
        Ok(Connected {
            session,
            fingerprint: found,
        })
    };
    within_connect_timeout(&target, &seen, attempt).await
}

/// Aplica o limite de 15 s da conexao; estourar vira a mensagem de tempo esgotado.
async fn within_connect_timeout<T>(
    target: &Target,
    seen: &Arc<Mutex<Option<String>>>,
    attempt: impl Future<Output = Result<T, ConnectError>>,
) -> Result<T, ConnectError> {
    match tokio::time::timeout(CONNECT_TIMEOUT, attempt).await {
        Ok(result) => result,
        Err(_) => Err(ConnectError::new(
            format!(
                "Tempo de conexao esgotado ({} s) ao conectar em {}.",
                CONNECT_TIMEOUT.as_secs(),
                target.address()
            ),
            seen.lock().unwrap().clone(),
        )),
    }
}

/// Conecta para uma acao: escreve "Conectando em ...", grava a chave aprendida e, se falhar, a
/// explicacao no log (None).
pub(super) async fn open(
    ctx: &ActionCtx<'_>,
    integration: &Integration,
) -> Result<Option<Session>> {
    let target = match Target::of(integration) {
        Ok(target) => target,
        Err(message) => {
            ctx.log.write("err", &message)?;
            return Ok(None);
        }
    };
    ctx.log.write("sys", &format!("Conectando em {target}"))?;
    match connect(integration, Some(ctx)).await {
        Ok(connected) => Ok(Some(connected.session)),
        Err(error) => {
            ctx.log.write("err", &error.message)?;
            Ok(None)
        }
    }
}

/// Encerra a sessao sem esperar demais (servidor pode ter sumido).
pub(super) async fn disconnect(session: &Session) {
    let _ = tokio::time::timeout(
        CLOSE_TIMEOUT,
        session.disconnect(Disconnect::ByApplication, "", "pt-BR"),
    )
    .await;
}

/// Por que a acao parou antes de terminar.
pub(super) enum Stop {
    Cancelled,
    TimedOut,
}

/// Instante limite da acao (None = sem limite), contado a partir de agora.
pub(super) fn deadline(ctx: &ActionCtx<'_>) -> Option<Instant> {
    ctx.action
        .timeout_secs
        .and_then(|seconds| Instant::now().checked_add(Duration::from_secs(seconds)))
}

/// Roda `work` ate terminar, ate o cancelamento ou ate o tempo limite.
pub(super) async fn guard<T>(
    ctx: &ActionCtx<'_>,
    deadline: Option<Instant>,
    work: impl Future<Output = T>,
) -> Result<T, Stop> {
    let expired = async {
        match deadline {
            Some(deadline) => tokio::time::sleep_until(deadline).await,
            None => std::future::pending().await,
        }
    };
    tokio::select! {
        biased;
        _ = ctx.signal.notified() => Err(Stop::Cancelled),
        _ = expired => Err(Stop::TimedOut),
        value = work => Ok(value),
    }
}

/// Resultado do passo quando ele parou: cancelamento = None; tempo limite = 124 com aviso no log.
pub(super) fn stopped(ctx: &ActionCtx<'_>, stop: Stop) -> Result<Option<i32>> {
    match stop {
        Stop::Cancelled => Ok(None),
        Stop::TimedOut => {
            ctx.log.write(
                "sys",
                &format!(
                    "Tempo limite de {} s atingido",
                    ctx.action.timeout_secs.unwrap_or_default()
                ),
            )?;
            Ok(Some(TIMEOUT_EXIT))
        }
    }
}

pub(super) async fn run(ctx: &ActionCtx<'_>) -> Result<Option<i32>> {
    let Some(integration) = ctx.require_integration()? else {
        return Ok(Some(1));
    };
    let shell = match ctx.action.shell.as_deref().map(str::trim) {
        None | Some("") | Some("bash") => "bash",
        Some("sh") => "sh",
        Some(other) => {
            ctx.log.write(
                "err",
                &format!("O shell {other} nao serve para SSH; use bash ou sh."),
            )?;
            return Ok(Some(1));
        }
    };
    let local_env = ctx.env.get("DEPLOYER_ENV_FILE");
    let remote_env = if local_env.is_some() {
        let mut nonce = [0u8; 16];
        getrandom::fill(&mut nonce)
            .map_err(|error| anyhow::anyhow!("Falha ao gerar caminho remoto: {error}"))?;
        Some(format!(
            "/tmp/deployer-env-{}-{:032x}",
            ctx.run_id,
            u128::from_ne_bytes(nonce)
        ))
    } else {
        None
    };
    let script = match remote_script(ctx, remote_env.as_deref()) {
        Ok(script) => script,
        Err(message) => {
            ctx.log.write("err", &message)?;
            return Ok(Some(1));
        }
    };
    let deadline = deadline(ctx);

    let session = match guard(ctx, deadline, open(ctx, integration)).await {
        Ok(opened) => match opened? {
            Some(session) => session,
            None => return Ok(Some(1)),
        },
        Err(stop) => return stopped(ctx, stop),
    };
    ctx.log.write(
        "sys",
        &format!("$ {}", ctx.action.script.lines().next().unwrap_or("")),
    )?;

    let command = format!("{shell} -s");
    let result = match guard(ctx, deadline, session.channel_open_session()).await {
        Err(stop) => Err(stop),
        Ok(Err(error)) => {
            ctx.log
                .write("err", &format!("Falha ao abrir o canal SSH: {error}"))?;
            Ok(Ok(Some(1)))
        }
        Ok(Ok(mut channel)) => {
            let mut out = Lines::new("out");
            let mut err = Lines::new("err");
            let mut sent = false;
            let result = guard(ctx, deadline, async {
                if let Err(error) = send_script(&channel, &command, &script).await {
                    ctx.log
                        .write("err", &format!("Falha ao enviar o script SSH: {error}"))?;
                    return Ok(Some(1));
                }
                sent = true;
                pump(ctx, &mut channel, &command, &mut out, &mut err).await
            })
            .await;
            if !matches!(result, Ok(Ok(_))) {
                stop_remote(&mut channel).await;
            }
            out.flush(ctx.log)?;
            err.flush(ctx.log)?;
            if sent
                && matches!(result, Ok(Ok(Some(_))))
                && let (Some(remote), Some(local)) = (&remote_env, local_env)
            {
                let collected = guard(
                    ctx,
                    Instant::now().checked_add(CONNECT_TIMEOUT),
                    collect_env(&session, remote, local),
                )
                .await;
                let error = match collected {
                    Ok(Ok(())) => None,
                    Ok(Err(error)) => Some(error.to_string()),
                    Err(Stop::Cancelled) => None,
                    Err(Stop::TimedOut) => Some("tempo de coleta esgotado".to_owned()),
                };
                if let Some(error) = error {
                    let _ = ctx.log.write(
                        "err",
                        &format!("Falha ao coletar DEPLOYER_ENV_FILE: {error}"),
                    );
                }
            }
            result
        }
    };
    disconnect(&session).await;
    match result {
        Ok(code) => code,
        Err(stop) => stopped(ctx, stop),
    }
}

/// Script enviado pelo STDIN: set -e, variaveis do run, cd para o workdir e o script da acao
/// num grupo com a entrada em /dev/null. Err = workdir com ${VAR} inexistente ou vazia.
fn remote_script(ctx: &ActionCtx<'_>, remote_env: Option<&str>) -> Result<String, String> {
    let workdir = match ctx.action.workdir.as_deref() {
        Some(dir) => ctx.expand_required(dir, "workdir")?.trim().to_owned(),
        None => String::new(),
    };
    let mut script = String::from("set -e\n");
    if let Some(path) = remote_env {
        let path = quote(path);
        script.push_str(&format!(
            "(umask 077; set -C; : > {path})\nexport DEPLOYER_ENV_FILE={path}\n"
        ));
    }
    let mut vars: Vec<_> = ctx
        .env
        .iter()
        .filter(|(key, _)| key.as_str() != "DEPLOYER_ENV_FILE" && is_shell_name(key))
        .collect();
    vars.sort();
    for (key, value) in vars {
        script.push_str(&format!("export {key}={}\n", quote(value)));
    }
    if !workdir.is_empty() {
        let target = if workdir == "~" {
            "\"$HOME\"".to_owned()
        } else if let Some(rest) = workdir.strip_prefix("~/") {
            format!("\"$HOME\"/{}", quote(rest))
        } else {
            quote(&workdir)
        };
        script.push_str(&format!("cd -- {target}\n"));
    }
    // O shell so executa o grupo depois de ler ate o "}": o script inteiro ja saiu do stdin
    // quando o primeiro comando roda, e todos leem /dev/null. O `exit N` do script sai do shell
    // (o grupo nao abre subshell) e heredocs continuam valendo. O ":" evita grupo vazio (erro de
    // sintaxe) quando o script so tem comentarios, sem mudar o codigo de saida do ultimo comando.
    script.push_str("{ :\n");
    script.push_str(&ctx.action.script.replace("\r\n", "\n"));
    if !script.ends_with('\n') {
        script.push('\n');
    }
    // Linha vazia antes do fecho: uma barra invertida no fim do script nao junta o "}" ao ultimo
    // comando.
    script.push_str("\n} </dev/null\n");
    Ok(script)
}

/// Nome aceito pelo `export` do shell.
fn is_shell_name(name: &str) -> bool {
    let mut chars = name.chars();
    chars
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// Aspas simples do shell, com as aspas internas escapadas.
pub(super) fn quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

async fn start(
    session: &Session,
    command: &str,
    script: &str,
) -> Result<Channel<client::Msg>, russh::Error> {
    let channel = session.channel_open_session().await?;
    send_script(&channel, command, script).await?;
    Ok(channel)
}

async fn send_script(
    channel: &Channel<client::Msg>,
    command: &str,
    script: &str,
) -> Result<(), russh::Error> {
    channel.exec(true, command).await?;
    channel.data(script.as_bytes()).await?;
    channel.eof().await
}

async fn stop_remote(channel: &mut Channel<client::Msg>) {
    // OpenSSH encaminha o sinal ao grupo enquanto o processo lider esta registrado.
    // O russh nao confirma a entrega: servidores podem ignorar o pedido, e filhos
    // que sobrevivam ao lider ou saiam do grupo podem continuar rodando.
    let _ = tokio::time::timeout(CLOSE_TIMEOUT, channel.signal(Sig::TERM)).await;
    if tokio::time::timeout(Duration::from_secs(5), wait_for_close(channel))
        .await
        .is_err()
    {
        let _ = tokio::time::timeout(CLOSE_TIMEOUT, channel.signal(Sig::KILL)).await;
        // Da tempo para o servidor processar o sinal antes de desconectar.
        let _ = tokio::time::timeout(CLOSE_TIMEOUT, wait_for_close(channel)).await;
    }
    let _ = tokio::time::timeout(CLOSE_TIMEOUT, channel.close()).await;
}

async fn wait_for_close(channel: &mut Channel<client::Msg>) {
    // O shell pode sair antes dos filhos; aguarda o fechamento do canal.
    while let Some(message) = channel.wait().await {
        if matches!(message, ChannelMsg::Close) {
            break;
        }
    }
}

async fn collect_env(session: &Session, remote: &str, local: &str) -> Result<()> {
    use tokio::io::AsyncWriteExt;
    const LIMIT: usize = 64 * 1024;
    let path = quote(remote);
    let command = format!("cat {path} 2>/dev/null; status=$?; rm -f {path} && exit \"$status\"");
    let mut channel = start(session, &command, "").await?;
    let mut content = Vec::new();
    let mut overflow = false;
    let mut status = None;
    while let Some(message) = channel.wait().await {
        match message {
            ChannelMsg::Data { data } => {
                let remaining = LIMIT - content.len();
                overflow |= data.len() > remaining;
                content.extend_from_slice(&data[..data.len().min(remaining)]);
            }
            ChannelMsg::ExitStatus { exit_status } => status = Some(exit_status),
            ChannelMsg::Failure | ChannelMsg::Close => break,
            _ => {}
        }
    }
    anyhow::ensure!(
        status == Some(0),
        "falha ao ler ou remover o arquivo remoto"
    );
    anyhow::ensure!(!overflow, "arquivo remoto excede 64 KB");
    if !content.is_empty() {
        let mut file = tokio::fs::OpenOptions::new()
            .append(true)
            .open(local)
            .await?;
        file.write_all(&content).await?;
        file.flush().await?;
    }
    Ok(())
}

/// Le o canal ate ele fechar: saida no log e o codigo de saida.
async fn pump(
    ctx: &ActionCtx<'_>,
    channel: &mut Channel<client::Msg>,
    command: &str,
    out: &mut Lines,
    err: &mut Lines,
) -> Result<Option<i32>> {
    let mut code = None;
    let mut refused = false;
    while let Some(message) = channel.wait().await {
        match message {
            ChannelMsg::Data { data } => out.push(ctx.log, &data)?,
            ChannelMsg::ExtendedData { data, ext: 1 } => err.push(ctx.log, &data)?,
            ChannelMsg::ExitStatus { exit_status } => {
                code = Some(i32::try_from(exit_status).unwrap_or(i32::MAX));
            }
            ChannelMsg::ExitSignal {
                signal_name,
                error_message,
                ..
            } => {
                out.flush(ctx.log)?;
                err.flush(ctx.log)?;
                let detail = error_message.trim();
                ctx.log.write(
                    "err",
                    &if detail.is_empty() {
                        format!("Processo remoto encerrado pelo sinal {signal_name:?}")
                    } else {
                        format!("Processo remoto encerrado pelo sinal {signal_name:?}: {detail}")
                    },
                )?;
                code.get_or_insert(128 + signal_number(&signal_name));
            }
            ChannelMsg::Failure => refused = true,
            ChannelMsg::Close => break,
            _ => {}
        }
    }
    out.flush(ctx.log)?;
    err.flush(ctx.log)?;
    Ok(Some(match code {
        Some(code) => code,
        None if refused => {
            ctx.log.write(
                "err",
                &format!("O servidor recusou executar \"{command}\"."),
            )?;
            1
        }
        None => {
            ctx.log
                .write("err", "A conexao terminou sem codigo de saida.")?;
            1
        }
    }))
}

fn signal_number(signal: &Sig) -> i32 {
    match signal {
        Sig::HUP => 1,
        Sig::INT => 2,
        Sig::QUIT => 3,
        Sig::ILL => 4,
        Sig::ABRT => 6,
        Sig::FPE => 8,
        Sig::KILL => 9,
        Sig::USR1 => 10,
        Sig::SEGV => 11,
        Sig::PIPE => 13,
        Sig::ALRM => 14,
        Sig::TERM => 15,
        Sig::Custom(_) => 0,
    }
}

/// Junta os pedacos recebidos e escreve no log linha a linha (UTF-8 com perdas).
pub(super) struct Lines {
    stream: &'static str,
    pending: Vec<u8>,
}

impl Lines {
    pub(super) fn new(stream: &'static str) -> Self {
        Self {
            stream,
            pending: Vec::new(),
        }
    }

    pub(super) fn push(&mut self, log: &StepLog<'_>, data: &[u8]) -> Result<()> {
        self.pending.extend_from_slice(data);
        if let Some(last) = self.pending.iter().rposition(|byte| *byte == b'\n') {
            let rest = self.pending.split_off(last + 1);
            let complete = std::mem::replace(&mut self.pending, rest);
            for line in complete[..last].split(|byte| *byte == b'\n') {
                self.write(log, line)?;
            }
        }
        if self.pending.len() > MAX_LINE {
            self.flush(log)?;
        }
        Ok(())
    }

    pub(super) fn flush(&mut self, log: &StepLog<'_>) -> Result<()> {
        if !self.pending.is_empty() {
            let line = std::mem::take(&mut self.pending);
            self.write(log, &line)?;
        }
        Ok(())
    }

    fn write(&self, log: &StepLog<'_>, line: &[u8]) -> Result<()> {
        let text = String::from_utf8_lossy(line);
        log.write(self.stream, text.trim_end_matches(['\r', '\n']))
    }
}

/// "Testar conexao": sem `host_key`, so o handshake (devolve a impressao para a interface
/// oferecer "Confiar nesta chave", sem mandar credenciais); com ela, conecta, autentica e
/// mostra o sistema do servidor.
pub(super) async fn test(integration: &Integration) -> Result<TestResult> {
    if matches!(
        expected_fingerprint(integration.setting("host_key")),
        Ok(None)
    ) {
        return Ok(fingerprint_only(integration).await);
    }
    let connected = match connect(integration, None).await {
        Ok(connected) => connected,
        Err(error) => {
            return Ok(TestResult {
                ok: false,
                message: error.message,
                host_key: error.fingerprint,
            });
        }
    };
    let output = tokio::time::timeout(CONNECT_TIMEOUT, probe(&connected.session))
        .await
        .ok()
        .and_then(Result::ok)
        .unwrap_or_default();
    disconnect(&connected.session).await;
    let target = Target::of(integration).map_err(anyhow::Error::msg)?;
    let system = output
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map(|line| format!(" ({line})"))
        .unwrap_or_default();
    Ok(TestResult {
        ok: true,
        message: format!(
            "Conectado em {} como {}{system}",
            target.host, target.username
        ),
        host_key: Some(connected.fingerprint),
    })
}

/// Teste sem chave confiada: handshake, impressao da chave e desconexao. ok=false porque o
/// login nao foi testado; a mensagem pede para conferir a impressao antes de confiar.
async fn fingerprint_only(integration: &Integration) -> TestResult {
    let failed = |error: ConnectError| TestResult {
        ok: false,
        message: error.message,
        host_key: error.fingerprint,
    };
    let target = match Target::of(integration) {
        Ok(target) => target,
        Err(message) => return failed(ConnectError::new(message, None)),
    };
    let seen = Arc::new(Mutex::new(None::<String>));
    let shaken = within_connect_timeout(&target, &seen, async {
        let (session, found) = handshake(&target, None, &seen).await?;
        disconnect(&session).await;
        Ok(found)
    })
    .await;
    match shaken {
        Ok(found) => TestResult {
            ok: false,
            message: format!(
                "O servidor {} apresentou a chave {found}. Nenhuma credencial foi enviada: confira \
                 a impressao digital com o administrador do servidor (ssh-keygen -lf no arquivo \
                 /etc/ssh/ssh_host_*_key.pub) e clique em \"Confiar nesta chave\" para testar o \
                 login.",
                target.address()
            ),
            host_key: Some(found),
        },
        Err(error) => failed(error),
    }
}

/// Saida (ate 4 KB) do comando que identifica o sistema do servidor.
async fn probe(session: &Session) -> Result<String, russh::Error> {
    const LIMIT: usize = 4096;
    let mut channel = session.channel_open_session().await?;
    channel.exec(true, "uname -srm 2>/dev/null || ver").await?;
    channel.eof().await?;
    let mut output = Vec::new();
    while let Some(message) = channel.wait().await {
        match message {
            ChannelMsg::Data { data } if output.len() < LIMIT => output.extend_from_slice(&data),
            ChannelMsg::Close => break,
            _ => {}
        }
    }
    output.truncate(LIMIT);
    Ok(String::from_utf8_lossy(&output).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_key_aceita_impressao_saida_do_keygen_e_chave_publica() {
        assert_eq!(expected_fingerprint("  "), Ok(None));
        assert_eq!(
            expected_fingerprint(" SHA256:abc123 "),
            Ok(Some("SHA256:abc123".into()))
        );
        assert_eq!(
            expected_fingerprint("256 SHA256:abc123 root@srv (ED25519)"),
            Ok(Some("SHA256:abc123".into()))
        );
        let key = PrivateKey::from(russh::keys::ssh_key::private::Ed25519Keypair::from_seed(
            &[7; 32],
        ));
        let line = key.public_key().to_openssh().unwrap();
        let expected = Some(fingerprint(key.public_key()));
        assert_eq!(expected_fingerprint(&line), Ok(expected.clone()));
        assert_eq!(
            expected_fingerprint(&format!("srv01,10.0.0.1 {line}")),
            Ok(expected)
        );
        assert!(expected_fingerprint("MD5:aa:bb").is_err());
    }

    #[test]
    fn aspas_e_nomes_do_shell() {
        assert_eq!(quote("simples"), "'simples'");
        assert_eq!(quote("it's"), "'it'\\''s'");
        assert_eq!(quote("$(rm -rf /)"), "'$(rm -rf /)'");
        assert!(is_shell_name("DEPLOYER_RUN_ID"));
        assert!(is_shell_name("_x1"));
        assert!(!is_shell_name("1X"));
        assert!(!is_shell_name("NAO-VALIDA"));
        assert!(!is_shell_name(""));
    }

    #[test]
    fn integracao_incompleta() {
        let mut integration = Integration {
            id: 1,
            project_id: None,
            kind: crate::integrations::IntegrationKind::Ssh,
            name: "srv".into(),
            settings: Default::default(),
            secrets: Default::default(),
            created_at: String::new(),
            updated_at: String::new(),
        };
        assert!(Target::of(&integration).unwrap_err().contains("host"));
        integration.settings.insert("host".into(), "srv01".into());
        assert!(Target::of(&integration).unwrap_err().contains("usuario"));
        integration
            .settings
            .insert("username".into(), "deploy".into());
        assert_eq!(Target::of(&integration).unwrap().port, 22);
        integration.settings.insert("port".into(), "99999".into());
        assert!(Target::of(&integration).unwrap_err().contains("Porta"));
        integration.settings.insert("port".into(), "2222".into());
        assert_eq!(
            Target::of(&integration).unwrap().to_string(),
            "deploy@srv01:2222"
        );
    }
}
