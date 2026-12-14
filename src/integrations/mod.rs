//! Integracoes: servidores e canais cadastrados uma vez e usados pelas acoes (como no Buddy).
//!
//! Cada integracao tem um tipo, um nome, `settings` (visiveis) e `secrets` (senha, chave, token, URL
//! com segredo). Segredos nunca voltam pela API: no GET vem `SECRET_MASK` no lugar do valor; no PUT,
//! `SECRET_MASK` (ou chave ausente) mantem o valor guardado e "" apaga. Segredo guardado so e
//! reaproveitado para o mesmo destino: trocar o tipo, ou mudar host/porta/usuario/URL base ou
//! tirar o TLS sem digitar o segredo de novo, e recusado (`check_kept_secrets`).
//!
//! Chaves por tipo (todas texto):
//! - `ssh`:      settings host, port (padrao 22), username, host_key (impressao "SHA256:..." aceita;
//!   vazia = grava a do primeiro acesso, depois de autenticar; na edicao, vazia mantem a guardada
//!   e so `forget_host_key` apaga); secrets password e/ou private_key (PEM/OpenSSH) e passphrase.
//! - `ftp`: settings host, port (padrao 21; 990 com tls implicit), username, tls ("explicit" |
//!   "implicit" | "none", padrao explicit), verify_cert ("true" padrao), mode ("passive" padrao |
//!   "active"), timeout_secs (padrao 30); secrets password.
//! - `smtp`:     settings host, port (padrao 587), username, from, tls ("starttls" | "tls" | "none");
//!   secrets password.
//! - `teams`:    secrets url (webhook do canal).
//! - `telegram`: settings chat_id, api_url (opcional); secrets token.
//! - `discord`:  secrets url (webhook do canal).
//! - `slack`:    secrets url (incoming webhook).
//! - `webhook`:  settings base_url, headers (uma por linha "Nome: valor"); secrets auth_header
//!   (valor completo do cabecalho Authorization, ex.: "Bearer ...").
//!
//! `project_id` None = global (todos os projetos). So administradores veem e mudam integracoes;
//! as acoes guardam so o `integration_id`.

pub mod api;
pub mod store;
#[cfg(test)]
mod tests;

use crate::infra::Id;
use lettre::message::Mailbox;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Valor mostrado no lugar de um segredo guardado.
pub const SECRET_MASK: &str = "********";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IntegrationKind {
    Ssh,
    Ftp,
    Smtp,
    Teams,
    Telegram,
    Discord,
    Slack,
    Webhook,
}

impl IntegrationKind {
    pub fn as_str(self) -> &'static str {
        match self {
            IntegrationKind::Ssh => "ssh",
            IntegrationKind::Ftp => "ftp",
            IntegrationKind::Smtp => "smtp",
            IntegrationKind::Teams => "teams",
            IntegrationKind::Telegram => "telegram",
            IntegrationKind::Discord => "discord",
            IntegrationKind::Slack => "slack",
            IntegrationKind::Webhook => "webhook",
        }
    }
    pub fn parse(s: &str) -> Option<IntegrationKind> {
        Some(match s {
            "ssh" => IntegrationKind::Ssh,
            "ftp" => IntegrationKind::Ftp,
            "smtp" => IntegrationKind::Smtp,
            "teams" => IntegrationKind::Teams,
            "telegram" => IntegrationKind::Telegram,
            "discord" => IntegrationKind::Discord,
            "slack" => IntegrationKind::Slack,
            "webhook" => IntegrationKind::Webhook,
            _ => return None,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Integration {
    pub id: Id,
    /// None = global.
    pub project_id: Option<Id>,
    pub kind: IntegrationKind,
    pub name: String,
    pub settings: BTreeMap<String, String>,
    /// No banco: valores reais. Na API: `SECRET_MASK` para cada chave guardada.
    pub secrets: BTreeMap<String, String>,
    pub created_at: String,
    pub updated_at: String,
}

impl Integration {
    /// Copia para devolver pela API (segredos mascarados).
    pub fn masked(&self) -> Integration {
        let mut copy = self.clone();
        for value in copy.secrets.values_mut() {
            *value = SECRET_MASK.to_owned();
        }
        copy
    }

    pub fn setting(&self, key: &str) -> &str {
        self.settings.get(key).map(String::as_str).unwrap_or("")
    }

    pub fn secret(&self, key: &str) -> &str {
        self.secrets.get(key).map(String::as_str).unwrap_or("")
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct IntegrationInput {
    #[serde(default)]
    pub project_id: Option<Id>,
    pub kind: IntegrationKind,
    pub name: String,
    #[serde(default)]
    pub settings: BTreeMap<String, String>,
    #[serde(default)]
    pub secrets: BTreeMap<String, String>,
}

/// Resultado do botao "Testar conexao".
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TestResult {
    pub ok: bool,
    /// Ex.: "Conectado em srv01 como deploy (OpenSSH_9.6)".
    pub message: String,
    /// SSH: impressao digital da chave do servidor ("SHA256:..."), para gravar em host_key.
    #[serde(default)]
    pub host_key: Option<String>,
}

/// Junta os segredos enviados com os guardados (mesma regra do update no banco):
/// mascara/ausente mantem o valor guardado, "" apaga.
pub fn merge_secrets(
    sent: &BTreeMap<String, String>,
    stored: &BTreeMap<String, String>,
) -> BTreeMap<String, String> {
    let mut out = stored.clone();
    for (key, value) in sent {
        if value == SECRET_MASK {
            continue;
        }
        if value.is_empty() {
            out.remove(key);
        } else {
            out.insert(key.clone(), value.clone());
        }
    }
    out
}

/// Erro de validacao: o campo do formulario que a UI destaca e a mensagem para o usuario.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FieldError {
    pub field: String,
    pub message: String,
}

impl FieldError {
    fn new(field: &str, message: impl Into<String>) -> Self {
        Self {
            field: field.to_owned(),
            message: message.into(),
        }
    }
}

/// Segredos de cada tipo, na ordem dos campos do formulario.
fn secret_keys(kind: IntegrationKind) -> &'static [&'static str] {
    match kind {
        IntegrationKind::Ssh => &["password", "private_key", "passphrase"],
        IntegrationKind::Ftp | IntegrationKind::Smtp => &["password"],
        IntegrationKind::Telegram => &["token"],
        IntegrationKind::Webhook => &["auth_header"],
        IntegrationKind::Teams | IntegrationKind::Discord | IntegrationKind::Slack => &["url"],
    }
}

/// Nome do segredo na mensagem ("digite a senha de novo").
fn secret_label(key: &str) -> &'static str {
    match key {
        "password" => "a senha",
        "private_key" => "a chave privada",
        "passphrase" => "a senha da chave",
        "token" => "o token",
        "auth_header" => "o cabeçalho de autorização",
        "url" => "a URL do webhook",
        _ => "o segredo",
    }
}

/// Origem (esquema, host e porta) de uma URL; texto invalido vale como esta.
fn origin(value: &str) -> String {
    match reqwest::Url::parse(value.trim()) {
        Ok(url) => url.origin().ascii_serialization(),
        Err(_) => value.trim().to_owned(),
    }
}

/// Campos que definem para onde os segredos vao, ja com os padroes aplicados (porta vazia = a
/// porta padrao, host sem diferenca de caixa, URL so pela origem). Cada item: rotulo e valor.
fn endpoint(
    kind: IntegrationKind,
    settings: &BTreeMap<String, String>,
) -> Vec<(&'static str, String)> {
    let setting = |key: &str| settings.get(key).map(|value| value.trim()).unwrap_or("");
    let port = |default: &str| match setting("port") {
        "" => default.to_owned(),
        port => port.to_owned(),
    };
    match kind {
        IntegrationKind::Ssh => vec![
            ("O servidor (host)", setting("host").to_lowercase()),
            ("A porta", port("22")),
            ("O usuário", setting("username").to_owned()),
        ],
        IntegrationKind::Ftp => vec![
            ("O servidor (host)", setting("host").to_lowercase()),
            (
                "A porta",
                port(if setting("tls") == "implicit" {
                    "990"
                } else {
                    "21"
                }),
            ),
            ("O usuário", setting("username").to_owned()),
        ],
        IntegrationKind::Smtp => vec![
            ("O servidor (host)", setting("host").to_lowercase()),
            (
                "A porta",
                port(if setting("tls") == "tls" {
                    "465"
                } else {
                    "587"
                }),
            ),
            ("O usuário", setting("username").to_owned()),
        ],
        IntegrationKind::Telegram => vec![(
            "A URL da API",
            origin(match setting("api_url") {
                "" => "https://api.telegram.org",
                url => url,
            }),
        )],
        IntegrationKind::Webhook => vec![("A URL base", origin(setting("base_url")))],
        IntegrationKind::Teams | IntegrationKind::Discord | IntegrationKind::Slack => Vec::new(),
    }
}

/// Protecao que a edicao tirou do transporte dos segredos: TLS desligado (FTP e SMTP) ou
/// verificacao do certificado desligada (FTP).
fn weakened(
    kind: IntegrationKind,
    before: &BTreeMap<String, String>,
    after: &BTreeMap<String, String>,
) -> Option<&'static str> {
    let get = |settings: &BTreeMap<String, String>, key: &str| {
        settings
            .get(key)
            .map(|value| value.trim().to_owned())
            .unwrap_or_default()
    };
    if !matches!(kind, IntegrationKind::Ftp | IntegrationKind::Smtp) {
        return None;
    }
    let plain = |settings: &BTreeMap<String, String>| get(settings, "tls") == "none";
    if !plain(before) && plain(after) {
        return Some("A criptografia (TLS)");
    }
    let unverified = |settings: &BTreeMap<String, String>| {
        plain(settings) || get(settings, "verify_cert") == "false"
    };
    if kind == IntegrationKind::Ftp && !unverified(before) && unverified(after) {
        return Some("A verificação do certificado");
    }
    None
}

/// Edicao (PUT ou teste de rascunho com `id`) que reaproveitaria segredos guardados num destino
/// diferente. Segredo "reaproveitado" = guardado e enviado como `SECRET_MASK` ou ausente.
/// - trocar o tipo com algum segredo reaproveitado: recusado no campo `kind`;
/// - mudar host, porta, usuario, URL base/da API ou tirar o TLS com segredo reaproveitado:
///   recusado no campo do primeiro segredo ("digite a senha de novo"), para o valor guardado
///   nao ir a outro servidor sem quem edita conhecer o segredo.
///
/// `input` e a entrada normalizada por `validate_input` (segredos como enviados).
pub fn check_kept_secrets(
    current: &Integration,
    input: &IntegrationInput,
) -> Result<(), FieldError> {
    let kept = |key: &str| {
        current
            .secrets
            .get(key)
            .is_some_and(|value| !value.is_empty())
            && input
                .secrets
                .get(key)
                .is_none_or(|value| value == SECRET_MASK)
    };
    if input.kind != current.kind {
        let Some(key) = current.secrets.keys().find(|key| kept(key)) else {
            return Ok(());
        };
        return Err(FieldError::new(
            "kind",
            format!(
                "Ao trocar o tipo da integração, os segredos guardados não são reaproveitados: \
                 digite {} de novo ou apague o segredo \"{key}\".",
                secret_label(key)
            ),
        ));
    }
    let before = endpoint(current.kind, &current.settings);
    let after = endpoint(input.kind, &input.settings);
    let changed = before
        .iter()
        .zip(&after)
        .find(|(old, new)| old.1 != new.1)
        .map(|(old, _)| old.0)
        .or_else(|| weakened(input.kind, &current.settings, &input.settings));
    let Some(changed) = changed else {
        return Ok(());
    };
    match secret_keys(input.kind).iter().find(|key| kept(key)) {
        Some(key) => Err(FieldError::new(
            key,
            format!(
                "{changed} mudou: por segurança, digite {} de novo (o valor guardado não é \
                 enviado a um destino diferente).",
                secret_label(key)
            ),
        )),
        None => Ok(()),
    }
}

/// SSH: `host_key` vazio na edicao mantem a chave guardada, para uma edicao qualquer nao
/// voltar a aceitar a chave do proximo acesso. So `forget` (botao "Esquecer chave") apaga.
pub fn keep_host_key(input: &mut IntegrationInput, current: &Integration, forget: bool) {
    if forget || input.kind != IntegrationKind::Ssh || current.kind != IntegrationKind::Ssh {
        return;
    }
    let sent = input
        .settings
        .get("host_key")
        .map_or("", |value| value.trim());
    let stored = current.setting("host_key").trim();
    if sent.is_empty() && !stored.is_empty() {
        input
            .settings
            .insert("host_key".to_owned(), stored.to_owned());
    }
}

/// URL http(s) com host. `required` falso aceita vazio (campo opcional).
fn check_url(field: &str, value: &str, label: &str, required: bool) -> Result<(), FieldError> {
    let value = value.trim();
    if value.is_empty() {
        return if required {
            Err(FieldError::new(field, format!("Informe a {label}")))
        } else {
            Ok(())
        };
    }
    match reqwest::Url::parse(value) {
        Ok(url)
            if matches!(url.scheme(), "http" | "https")
                && url.host_str().is_some_and(|host| !host.is_empty()) =>
        {
            Ok(())
        }
        _ => Err(FieldError::new(
            field,
            format!("{label} inválida (use http:// ou https:// com host)"),
        )),
    }
}

/// Cabecalhos "Nome: valor", um por linha (mesma regra do conector de webhook).
fn check_headers(value: &str) -> Result<(), FieldError> {
    for line in value.lines().map(str::trim).filter(|line| !line.is_empty()) {
        let Some((name, value)) = line.split_once(':') else {
            return Err(FieldError::new(
                "headers",
                format!("Cabeçalho inválido (use \"Nome: valor\"): {line}"),
            ));
        };
        let name = name.trim();
        if reqwest::header::HeaderName::from_bytes(name.as_bytes()).is_err() {
            return Err(FieldError::new(
                "headers",
                format!("Nome de cabeçalho inválido: {name}"),
            ));
        }
        if reqwest::header::HeaderValue::from_str(value.trim()).is_err() {
            return Err(FieldError::new(
                "headers",
                format!("Valor inválido no cabeçalho {name}"),
            ));
        }
    }
    Ok(())
}

/// Valida a entrada. `stored` = segredos ja guardados da integracao (update/teste de rascunho),
/// usados para completar mascara/ausente antes de checar as chaves obrigatorias. Devolve a
/// entrada normalizada (nome e settings sem espacos nas pontas) e os segredos finais (reais)
/// para o teste de conexao. O banco aplica a mesma juncao ao gravar.
/// `FieldError` traz o campo do formulario (nome exato usado pela UI) e a mensagem.
pub fn validate_input(
    input: &IntegrationInput,
    stored: &BTreeMap<String, String>,
) -> Result<(IntegrationInput, BTreeMap<String, String>), FieldError> {
    let name = input.name.trim().to_owned();
    if name.is_empty() {
        return Err(FieldError::new("name", "Informe o nome da integração"));
    }
    if name.chars().count() > 80 {
        return Err(FieldError::new(
            "name",
            "O nome da integração pode ter até 80 caracteres",
        ));
    }
    let settings: BTreeMap<String, String> = input
        .settings
        .iter()
        .map(|(key, value)| (key.clone(), value.trim().to_owned()))
        .collect();
    let secrets = merge_secrets(&input.secrets, stored);
    let setting = |key: &str| settings.get(key).map(String::as_str).unwrap_or("");
    let secret = |key: &str| secrets.get(key).map(String::as_str).unwrap_or("");

    if let Some(port) = settings.get("port").filter(|port| !port.is_empty())
        && !port.parse::<u32>().is_ok_and(|n| (1..=65535).contains(&n))
    {
        return Err(FieldError::new(
            "port",
            "A porta precisa ser um número entre 1 e 65535",
        ));
    }
    match input.kind {
        IntegrationKind::Ssh => {
            let host = setting("host");
            if host.is_empty() {
                return Err(FieldError::new("host", "Informe o host do servidor SSH"));
            }
            if host.chars().any(char::is_whitespace) {
                return Err(FieldError::new(
                    "host",
                    "O host do servidor SSH não pode ter espaços",
                ));
            }
            if setting("username").is_empty() {
                return Err(FieldError::new(
                    "username",
                    "Informe o usuário do servidor SSH",
                ));
            }
            if secret("password").is_empty() && secret("private_key").is_empty() {
                return Err(FieldError::new(
                    "password",
                    "Informe a senha ou a chave privada do servidor SSH",
                ));
            }
        }
        IntegrationKind::Ftp => {
            let host = setting("host");
            if host.is_empty() {
                return Err(FieldError::new("host", "Informe o host do servidor FTP"));
            }
            if host.chars().any(char::is_whitespace) {
                return Err(FieldError::new(
                    "host",
                    "O host do servidor FTP não pode ter espaços",
                ));
            }
            let username = input.settings.get("username").map_or("", String::as_str);
            if username.contains(['\r', '\n', '\0']) {
                return Err(FieldError::new(
                    "username",
                    "O usuário do servidor FTP não pode ter quebras de linha",
                ));
            }
            if setting("username").is_empty() {
                return Err(FieldError::new(
                    "username",
                    "Informe o usuário do servidor FTP",
                ));
            }
            let password = secret("password");
            if password.contains(['\r', '\n', '\0']) {
                return Err(FieldError::new(
                    "password",
                    "A senha do servidor FTP não pode ter quebras de linha",
                ));
            }
            if password.is_empty() {
                return Err(FieldError::new(
                    "password",
                    "Informe a senha do servidor FTP",
                ));
            }
            if !matches!(setting("tls"), "" | "explicit" | "implicit" | "none") {
                return Err(FieldError::new(
                    "tls",
                    "Segurança inválida (use explicit, implicit ou none)",
                ));
            }
            if !matches!(setting("verify_cert"), "" | "true" | "false") {
                return Err(FieldError::new(
                    "verify_cert",
                    "Verificar certificado deve ser true ou false",
                ));
            }
            if !matches!(setting("mode"), "" | "passive" | "active") {
                return Err(FieldError::new(
                    "mode",
                    "Modo de conexão inválido (use passive ou active)",
                ));
            }
            let timeout = setting("timeout_secs");
            if !timeout.is_empty() && !timeout.parse::<u64>().is_ok_and(|n| (1..=600).contains(&n))
            {
                return Err(FieldError::new(
                    "timeout_secs",
                    "O tempo limite precisa ser um número de 1 a 600 segundos",
                ));
            }
        }
        IntegrationKind::Smtp => {
            if setting("host").is_empty() {
                return Err(FieldError::new("host", "Informe o host do servidor SMTP"));
            }
            let from = setting("from");
            if from.is_empty() {
                return Err(FieldError::new(
                    "from",
                    "Informe o remetente (From) do e-mail",
                ));
            }
            if from.parse::<Mailbox>().is_err() {
                return Err(FieldError::new(
                    "from",
                    format!("Remetente (From) inválido: {from}"),
                ));
            }
            let tls = setting("tls");
            if !tls.is_empty() && !matches!(tls, "starttls" | "tls" | "none") {
                return Err(FieldError::new(
                    "tls",
                    "Modo TLS inválido (use starttls, tls ou none)",
                ));
            }
        }
        IntegrationKind::Teams | IntegrationKind::Discord | IntegrationKind::Slack => {
            check_url("url", secret("url"), "URL do webhook", true)?;
        }
        IntegrationKind::Telegram => {
            if secret("token").is_empty() {
                return Err(FieldError::new(
                    "token",
                    "Informe o token do bot do Telegram",
                ));
            }
            if setting("chat_id").is_empty() {
                return Err(FieldError::new("chat_id", "Informe o chat_id do Telegram"));
            }
            check_url(
                "api_url",
                setting("api_url"),
                "URL da API do Telegram",
                false,
            )?;
        }
        IntegrationKind::Webhook => {
            check_url("base_url", setting("base_url"), "URL base do webhook", true)?;
            check_headers(setting("headers"))?;
        }
    }
    Ok((
        IntegrationInput {
            project_id: input.project_id,
            kind: input.kind,
            name,
            settings,
            secrets: input.secrets.clone(),
        },
        secrets,
    ))
}
