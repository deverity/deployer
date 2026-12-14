//! E-mail por SMTP (integracao smtp). params: to, cc (virgula, ponto e virgula ou uma por linha), subject,
//! html ("true" = corpo em HTML); `script` = corpo (vazio = resumo padrao do run).
//! Com html, os valores de ${VAR} (e a mensagem padrao inteira) entram com escape HTML: uma
//! mensagem de commit com <a href=...> chega como texto, nao como link. O modelo escrito na acao
//! vai como esta. Com tls "none" e usuario, o log do passo e o teste avisam que a senha vai sem
//! criptografia.

use super::super::notify::{default_message, expand_with};
use super::*;
use lettre::message::{Mailbox, Message, header::ContentType};
use lettre::transport::smtp::authentication::Credentials;
use lettre::{AsyncSmtpTransport, AsyncTransport, Tokio1Executor};

type Transport = AsyncSmtpTransport<Tokio1Executor>;

/// Separa enderecos por virgula, ponto e virgula ou quebra de linha e valida cada um.
fn parse_addresses(text: &str) -> Result<Vec<Mailbox>, String> {
    text.split([',', ';', '\n', '\r'])
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| {
            s.parse::<Mailbox>()
                .map_err(|_| format!("Endereço de e-mail inválido: {s}"))
        })
        .collect()
}

/// Assunto padrao: "[Deployer] Pipeline #12 — falhou".
fn default_subject(env: &HashMap<String, String>) -> String {
    let get = |key: &str| env.get(key).map(String::as_str).unwrap_or("");
    let status = match get("DEPLOYER_STATUS") {
        "success" => "sucesso",
        "failed" => "falhou",
        "cancelled" => "cancelado",
        _ => "em execução",
    };
    format!(
        "[Deployer] {} #{} — {status}",
        get("DEPLOYER_PIPELINE"),
        get("DEPLOYER_RUN_NUMBER")
    )
}

/// Monta a mensagem. `Err` = texto em portugues para o log.
fn build_message(
    from: &str,
    to: &[Mailbox],
    cc: &[Mailbox],
    subject: &str,
    html: bool,
    body: String,
) -> Result<Message, String> {
    let from: Mailbox = from
        .trim()
        .parse()
        .map_err(|_| format!("Remetente (from) da integração inválido: {from}"))?;
    let mut builder = Message::builder().from(from).subject(subject);
    for mailbox in to {
        builder = builder.to(mailbox.clone());
    }
    for mailbox in cc {
        builder = builder.cc(mailbox.clone());
    }
    builder
        .header(if html {
            ContentType::TEXT_HTML
        } else {
            ContentType::TEXT_PLAIN
        })
        .body(body)
        .map_err(|e| format!("Não foi possível montar o e-mail: {e}"))
}

/// Texto pronto para HTML (conteudo e atributos entre aspas simples ou duplas).
fn html_escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(c),
        }
    }
    out
}

/// Corpo do e-mail: o script com ${VAR} expandido (com escape HTML nos valores quando `html`)
/// ou a mensagem padrao do run (em HTML, escapada inteira e com <br> nas quebras).
fn email_body(script: &str, env: &HashMap<String, String>, html: bool) -> String {
    let expanded = if html {
        expand_with(script, env, html_escape)
    } else {
        expand_with(script, env, str::to_owned)
    };
    if !expanded.trim().is_empty() {
        return expanded;
    }
    let message = default_message(env);
    if html {
        html_escape(&message).replace('\n', "<br>\n")
    } else {
        message
    }
}

/// Integracao sem criptografia com usuario: a senha vai em texto puro (como o aviso do FTP).
fn plain_credentials(integration: &Integration) -> bool {
    integration.setting("tls").trim() == "none"
        && !integration.setting("username").trim().is_empty()
}

const PLAIN_WARNING: &str =
    "Aviso: conexão SMTP sem criptografia; o usuário, a senha e o e-mail trafegam em texto puro";

/// Transporte conforme a integracao (tls "starttls" | "tls" | "none").
fn transport(integration: &Integration, timeout: Duration) -> Result<Transport, String> {
    let host = integration.setting("host").trim();
    if host.is_empty() {
        return Err("Informe o servidor SMTP (host).".into());
    }
    let tls = match integration.setting("tls").trim() {
        "" => "starttls",
        other => other,
    };
    let port = match integration.setting("port").trim() {
        "" if tls == "tls" => 465,
        "" => 587,
        text => text
            .parse::<u16>()
            .map_err(|_| format!("Porta inválida: {text}"))?,
    };
    let err = |e: lettre::transport::smtp::Error| format!("Configuração SMTP inválida: {e}");
    let builder = match tls {
        "starttls" => Transport::starttls_relay(host).map_err(err)?,
        "tls" => Transport::relay(host).map_err(err)?,
        "none" => Transport::builder_dangerous(host),
        other => {
            return Err(format!(
                "Modo TLS inválido: {other} (use starttls, tls ou none)."
            ));
        }
    };
    let mut builder = builder.port(port).timeout(Some(timeout));
    let username = integration.setting("username").trim();
    if !username.is_empty() {
        builder = builder.credentials(Credentials::new(
            username.to_owned(),
            integration.secret("password").to_owned(),
        ));
    }
    Ok(builder.build())
}

pub(super) async fn run(ctx: &ActionCtx<'_>) -> Result<Option<i32>> {
    let Some(integration) = ctx.require_integration()? else {
        return Ok(Some(1));
    };
    macro_rules! bail_log {
        ($msg:expr) => {{
            ctx.log.write("err", &$msg)?;
            return Ok(Some(1));
        }};
    }
    let to = match parse_addresses(&ctx.param("to")) {
        Ok(list) if !list.is_empty() => list,
        Ok(_) => bail_log!("Informe ao menos um destinatário (to)."),
        Err(message) => bail_log!(message),
    };
    let cc = match parse_addresses(&ctx.param("cc")) {
        Ok(list) => list,
        Err(message) => bail_log!(message),
    };
    let subject = match ctx.param("subject").trim() {
        "" => default_subject(ctx.env),
        s => s.replace(['\r', '\n'], " "),
    };
    let html = ctx.param("html").trim().eq_ignore_ascii_case("true");
    let body = email_body(&ctx.action.script, ctx.env, html);
    let message = match build_message(integration.setting("from"), &to, &cc, &subject, html, body) {
        Ok(message) => message,
        Err(message) => bail_log!(message),
    };
    let timeout = ctx.timeout(30);
    let transport = match transport(integration, timeout) {
        Ok(t) => t,
        Err(message) => bail_log!(message),
    };

    let all: Vec<String> = to.iter().chain(&cc).map(|m| m.email.to_string()).collect();
    if plain_credentials(integration) {
        ctx.log.write("sys", PLAIN_WARNING)?;
    }
    ctx.log
        .write("sys", &format!("Enviando e-mail para {}", all.join(", ")))?;
    let result = tokio::select! {
        biased;
        _ = ctx.signal.notified() => return Ok(None),
        result = tokio::time::timeout(timeout, transport.send(message)) => result,
    };
    match result {
        Ok(Ok(response)) => {
            let text: Vec<&str> = response.message().collect();
            ctx.log.write(
                "sys",
                format!("Enviado (SMTP {} {})", response.code(), text.join(" ")).trim_end(),
            )?;
            Ok(Some(0))
        }
        Ok(Err(error)) => bail_log!(format!("Falha ao enviar o e-mail: {error}")),
        Err(_) => bail_log!("Tempo esgotado ao enviar o e-mail."),
    }
}

pub(super) async fn test(integration: &Integration) -> Result<TestResult> {
    let host = integration.setting("host").trim();
    let port = integration.setting("port").trim();
    let transport = match transport(integration, Duration::from_secs(15)) {
        Ok(t) => t,
        Err(message) => {
            return Ok(TestResult {
                ok: false,
                message,
                host_key: None,
            });
        }
    };
    let shown_port = if port.is_empty() {
        if integration.setting("tls").trim() == "tls" {
            "465"
        } else {
            "587"
        }
    } else {
        port
    };
    let result = tokio::time::timeout(Duration::from_secs(20), transport.test_connection()).await;
    let (ok, message) = match result {
        Ok(Ok(true)) => (true, format!("Servidor SMTP {host}:{shown_port} respondeu")),
        Ok(Ok(false)) => (
            false,
            format!("O servidor SMTP {host}:{shown_port} não aceitou a conexão."),
        ),
        Ok(Err(error)) => (false, format!("Falha na conexão SMTP: {error}")),
        Err(_) => (false, "Tempo esgotado ao conectar no servidor SMTP.".into()),
    };
    let message = if plain_credentials(integration) {
        format!("{}. {PLAIN_WARNING}.", message.trim_end_matches('.'))
    } else {
        message
    };
    Ok(TestResult {
        ok,
        message,
        host_key: None,
    })
}

#[cfg(test)]
mod unit {
    use super::*;

    fn format(message: &Message) -> String {
        String::from_utf8_lossy(&message.formatted()).into_owned()
    }

    #[test]
    fn address_lists() {
        let list = parse_addresses("a@x.com, b@y.com;c@z.com\nNome <d@w.com>,,").unwrap();
        assert_eq!(list.len(), 4);
        assert_eq!(list[3].email.to_string(), "d@w.com");
        assert!(parse_addresses("").unwrap().is_empty());
        assert!(parse_addresses("a@x.com, invalido").is_err());
    }

    #[test]
    fn plain_and_html_message() {
        let to = parse_addresses("a@x.com").unwrap();
        let cc = parse_addresses("b@y.com").unwrap();
        let plain =
            build_message("Deployer <d@x.com>", &to, &cc, "Oi", false, "corpo".into()).unwrap();
        let text = format(&plain);
        assert!(text.contains("To: a@x.com"));
        assert!(text.contains("Cc: b@y.com"));
        assert!(text.contains("text/plain"));
        let html = build_message("d@x.com", &to, &[], "Oi", true, "<b>x</b>".into()).unwrap();
        assert!(format(&html).contains("text/html"));
        assert!(build_message("nao e email", &to, &[], "Oi", false, String::new()).is_err());
    }

    #[test]
    fn corpo_html_escapa_as_variaveis_e_a_mensagem_padrao() {
        let env = HashMap::from([
            (
                "MSG".to_owned(),
                "<script>alert(\"x\")</script> & 'y'".to_owned(),
            ),
            ("DEPLOYER_PIPELINE".to_owned(), "Loja <b>".to_owned()),
            ("DEPLOYER_RUN_NUMBER".to_owned(), "7".to_owned()),
            ("DEPLOYER_STATUS".to_owned(), "failed".to_owned()),
        ]);
        // O HTML do modelo fica; so o valor da variavel e escapado.
        assert_eq!(
            email_body("<p>${MSG}</p>", &env, true),
            "<p>&lt;script&gt;alert(&quot;x&quot;)&lt;/script&gt; &amp; &#39;y&#39;</p>"
        );
        // Texto puro: valor cru.
        assert_eq!(
            email_body("Commit: ${MSG}", &env, false),
            "Commit: <script>alert(\"x\")</script> & 'y'"
        );
        // Corpo vazio em HTML: mensagem padrao escapada, com <br> nas quebras.
        let html = email_body("", &env, true);
        assert!(
            html.starts_with("❌ Loja &lt;b&gt; #7 falhou<br>\n"),
            "{html}"
        );
        assert!(!html.contains("<b>"), "{html}");
        assert!(email_body("", &env, false).starts_with("❌ Loja <b> #7 falhou\n"));
    }

    #[test]
    fn smtp_sem_criptografia_com_usuario_avisa() {
        let integration = |tls: &str, username: &str| Integration {
            id: 1,
            project_id: None,
            kind: crate::integrations::IntegrationKind::Smtp,
            name: "SMTP".into(),
            settings: [("tls", tls), ("username", username)]
                .into_iter()
                .map(|(key, value)| (key.to_owned(), value.to_owned()))
                .collect(),
            secrets: Default::default(),
            created_at: String::new(),
            updated_at: String::new(),
        };
        assert!(plain_credentials(&integration("none", "deploy")));
        assert!(plain_credentials(&integration(" none ", "deploy")));
        assert!(!plain_credentials(&integration("none", "")));
        assert!(!plain_credentials(&integration("starttls", "deploy")));
        assert!(!plain_credentials(&integration("", "deploy")));
    }

    #[test]
    fn default_subject_uses_status() {
        let env = HashMap::from([
            ("DEPLOYER_PIPELINE".to_owned(), "Site".to_owned()),
            ("DEPLOYER_RUN_NUMBER".to_owned(), "7".to_owned()),
            ("DEPLOYER_STATUS".to_owned(), "failed".to_owned()),
        ]);
        assert_eq!(default_subject(&env), "[Deployer] Site #7 — falhou");
    }
}
