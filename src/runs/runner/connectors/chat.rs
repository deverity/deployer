//! Discord e Slack (webhook do canal; integracao ou `url` na acao). `script` = mensagem (vazio = mensagem
//! padrao do run, ver notify::default_message). Tambem o teste das integracoes Teams/Telegram/Discord/Slack
//! (manda uma mensagem curta "Teste do Deployer").

use super::super::notify::{default_message, teams_payload};
use super::webhook::{BODY_READ_LIMIT, read_body_limited};
use super::*;
use serde_json::{Value, json};

/// Limite de caracteres da mensagem no Discord.
const DISCORD_LIMIT: usize = 2000;

pub(super) async fn run(ctx: &ActionCtx<'_>) -> Result<Option<i32>> {
    let discord = ctx.action.kind == ActionKind::Discord;
    let label = if discord { "Discord" } else { "Slack" };
    // ${VAR} inexistente ou vazia falha o passo: vazia, a mensagem iria para o canal da integracao.
    let own = match ctx.expand_required(ctx.action.url.as_deref().unwrap_or(""), "url") {
        Ok(own) => own,
        Err(message) => {
            ctx.log.write("err", &message)?;
            return Ok(Some(1));
        }
    };
    let url = match (own.trim(), ctx.integration) {
        ("", Some(i)) => i.secret("url").trim().to_owned(),
        (own, _) => own.to_owned(),
    };
    if url.is_empty() {
        ctx.log.write(
            "err",
            &format!("Informe a URL do webhook do {label} na acao ou escolha uma integracao."),
        )?;
        return Ok(Some(1));
    }
    let script = ctx.expand(&ctx.action.script);
    let message = if script.trim().is_empty() {
        default_message(ctx.env)
    } else {
        script
    };
    let payload = if discord {
        json!({
            "content": message.chars().take(DISCORD_LIMIT).collect::<String>(),
            "username": "Deployer",
        })
    } else {
        json!({"text": message})
    };
    ctx.log
        .write("sys", &format!("Enviando mensagem para o {label}"))?;
    // Mascara a mensagem inteira antes de separar as linhas do log.
    let masked = ctx.log.mask(&message);
    for line in masked.lines() {
        ctx.log.write_masked("out", line)?;
    }

    let request = ctx
        .http()
        .post(&url)
        .timeout(ctx.timeout(30))
        .json(&payload);
    let result = tokio::select! {
        biased;
        _ = ctx.signal.notified() => return Ok(None),
        result = async {
            let response = request.send().await?;
            let status = response.status();
            let (body, cut) = if status.is_success() {
                (String::new(), false)
            } else {
                read_body_limited(response, BODY_READ_LIMIT).await?
            };
            Ok::<_, reqwest::Error>((status, body, cut))
        } => result,
    };
    match result {
        Ok((status, _, _)) if status.is_success() => {
            ctx.log
                .write("sys", &format!("Enviado (HTTP {})", status.as_u16()))?;
            Ok(Some(0))
        }
        Ok((status, body, cut)) => {
            // Mascara o corpo inteiro antes do corte: um segredo partido nao vaza.
            let masked = ctx.log.mask(&body);
            let body: String = masked.chars().take(300).collect();
            ctx.log
                .write_masked("err", &format!("HTTP {}: {body}", status.as_u16()))?;
            if cut || masked.chars().count() > 300 {
                ctx.log.write("sys", "(resposta cortada)")?;
            }
            Ok(Some(1))
        }
        Err(error) => {
            ctx.log.write("err", &error.without_url().to_string())?;
            Ok(Some(1))
        }
    }
}

fn result(ok: bool, message: impl Into<String>) -> Result<TestResult> {
    Ok(TestResult {
        ok,
        message: message.into(),
        host_key: None,
    })
}

/// Envia a mensagem de teste pelo canal da integracao. Nunca devolve o token nem a URL do webhook.
pub(super) async fn test(http: &reqwest::Client, integration: &Integration) -> Result<TestResult> {
    let text = format!(
        "Teste do Deployer: integração {} funcionando.",
        integration.name
    );
    let (endpoint, payload): (String, Value) = match integration.kind {
        IntegrationKind::Teams | IntegrationKind::Discord | IntegrationKind::Slack => {
            let url = integration.secret("url").trim();
            if url.is_empty() {
                return result(false, "Informe a URL do webhook.");
            }
            let payload = match integration.kind {
                IntegrationKind::Teams => {
                    let mut card = teams_payload(&text, "", false);
                    // o botao "Abrir execucao" nao faz sentido no teste (e URL vazia pode ser recusada)
                    if let Some(content) = card["attachments"][0]["content"].as_object_mut() {
                        content.remove("actions");
                    }
                    card
                }
                IntegrationKind::Discord => json!({"content": text, "username": "Deployer"}),
                _ => json!({"text": text}),
            };
            (url.to_owned(), payload)
        }
        IntegrationKind::Telegram => {
            let token = integration.secret("token").trim();
            let chat_id = integration.setting("chat_id").trim();
            if token.is_empty() {
                return result(false, "Informe o token do bot.");
            }
            if chat_id.is_empty() {
                return result(false, "Informe o chat_id.");
            }
            let base = match integration.setting("api_url").trim() {
                "" => "https://api.telegram.org",
                custom => custom.trim_end_matches('/'),
            };
            (
                format!("{base}/bot{token}/sendMessage"),
                json!({"chat_id": chat_id, "text": text, "disable_web_page_preview": true}),
            )
        }
        _ => return result(false, "Esta integração não é de canal de mensagens."),
    };

    let sent = http
        .post(&endpoint)
        .timeout(Duration::from_secs(15))
        .json(&payload)
        .send()
        .await;
    let response = match sent {
        Ok(response) => response,
        Err(error) => {
            return result(
                false,
                format!(
                    "Não foi possível enviar: {}",
                    scrub(integration, &error.without_url().to_string())
                ),
            );
        }
    };
    let status = response.status();
    if status.is_success() {
        return result(
            true,
            format!("Mensagem de teste enviada (HTTP {})", status.as_u16()),
        );
    }
    let (body, cut) = read_body_limited(response, BODY_READ_LIMIT)
        .await
        .unwrap_or_default();
    let masked = scrub(integration, &body);
    let truncated = cut || masked.chars().count() > 200;
    let body: String = masked.chars().take(200).collect();
    let note = if truncated { " (resposta cortada)" } else { "" };
    result(
        false,
        format!("O canal respondeu HTTP {}: {body}{note}", status.as_u16()),
    )
}

/// Tira de um texto qualquer segredo da integracao.
fn scrub(integration: &Integration, text: &str) -> String {
    integration
        .secrets
        .values()
        .map(|v| v.trim())
        .filter(|v| !v.is_empty())
        .fold(text.to_owned(), |text, secret| text.replace(secret, "***"))
}
