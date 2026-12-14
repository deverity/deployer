//! Webhook HTTP generico. `url` da acao (relativa a base_url da integracao, se houver); `script` = corpo;
//! params: method (padrao POST), headers (uma por linha "Nome: valor"), content_type (padrao
//! application/json), expect_status ("2xx" padrao, ou lista "200,201").
//!
//! Seguranca:
//! - `url` com ${VAR} inexistente ou vazia falha o passo (vazia, cairia na base da integracao).
//! - Com integracao, a URL final precisa ter a mesma origem (esquema, host e porta) da base_url:
//!   senao o passo falha sem mandar nada, porque o auth_header e os cabecalhos da integracao so
//!   valem para o servidor dela.
//! - Corpo JSON (content-type application/json ou +json): os valores de ${VAR} entram com escape
//!   de string JSON (o modelo fica como esta), entao uma mensagem de commit com aspas nao injeta
//!   campos. Outros content-types recebem o valor cru.
//! - O log mostra so metodo e esquema://host[:porta]/caminho (sem usuario, senha nem query); os
//!   valores dos cabecalhos nunca vao para o log.

use super::super::notify::expand_with;
use super::*;
use reqwest::Method;
use reqwest::header::{AUTHORIZATION, CONTENT_TYPE, HeaderName, HeaderValue};

/// Maximo de caracteres da resposta que vai para o log.
const BODY_LOG_LIMIT: usize = 2000;

/// Maximo de bytes lidos do corpo da resposta; o resto e descartado.
pub(super) const BODY_READ_LIMIT: usize = 64 * 1024;

/// Le o corpo em pedacos ate `limit` bytes (o resto e descartado) e diz se cortou.
/// O timeout e o cancelamento do chamador valem para a leitura inteira.
pub(super) async fn read_body_limited(
    mut response: reqwest::Response,
    limit: usize,
) -> Result<(String, bool), reqwest::Error> {
    let mut body = Vec::new();
    let mut cut = false;
    while let Some(chunk) = response.chunk().await? {
        if body.len() + chunk.len() > limit {
            body.extend_from_slice(&chunk[..limit - body.len()]);
            cut = true;
            break;
        }
        body.extend_from_slice(&chunk);
    }
    Ok((String::from_utf8_lossy(&body).into_owned(), cut))
}

type Headers = Vec<(HeaderName, HeaderValue)>;

/// Cabecalhos "Nome: valor", um por linha (linhas vazias sao ignoradas). As mensagens de erro
/// citam o numero da linha e o nome, nunca o valor (pode ser um token).
fn parse_headers(text: &str) -> Result<Headers, String> {
    let mut out = Vec::new();
    for (index, line) in text.lines().map(str::trim).enumerate() {
        if line.is_empty() {
            continue;
        }
        let Some((name, value)) = line.split_once(':') else {
            return Err(format!(
                "Cabeçalho inválido na linha {} (use \"Nome: valor\").",
                index + 1
            ));
        };
        let name = HeaderName::from_bytes(name.trim().as_bytes()).map_err(|_| {
            format!(
                "Nome de cabeçalho inválido na linha {} (use \"Nome: valor\").",
                index + 1
            )
        })?;
        let mut value = HeaderValue::from_str(value.trim())
            .map_err(|_| format!("Valor inválido no cabeçalho {name}"))?;
        value.set_sensitive(true);
        out.push((name, value));
    }
    Ok(out)
}

/// Para o log: "esquema://host[:porta]/caminho", sem usuario, senha, query nem fragmento (onde
/// costumam ir tokens).
fn shown_url(url: &str) -> String {
    match reqwest::Url::parse(url) {
        Ok(parsed) => {
            let port = parsed
                .port()
                .map(|port| format!(":{port}"))
                .unwrap_or_default();
            format!(
                "{}://{}{port}{}",
                parsed.scheme(),
                parsed.host_str().unwrap_or(""),
                parsed.path()
            )
        }
        Err(_) => "(URL inválida)".into(),
    }
}

/// Com integracao, a URL final tem de ficar no servidor da base_url (mesmo esquema, host e
/// porta): o auth_header e os cabecalhos da integracao nao podem ir para outro lugar.
fn check_origin(url: &str, base: &str) -> Result<(), String> {
    let parsed = reqwest::Url::parse(url).map_err(|_| "URL inválida (use http:// ou https://).")?;
    let base_url = reqwest::Url::parse(base.trim())
        .map_err(|_| "URL base da integração inválida (use http:// ou https://).")?;
    if parsed.origin() == base_url.origin() {
        return Ok(());
    }
    Err(format!(
        "Recusado: a URL {} não está no mesmo servidor (esquema, host e porta) da URL base da \
         integração ({}). Os cabeçalhos da integração só vão para ela: use um caminho relativo ou \
         tire a integração da ação.",
        shown_url(url),
        shown_url(base.trim())
    ))
}

/// Content-type JSON (application/json ou ...+json, com ou sem parametros).
fn is_json(content_type: &str) -> bool {
    let media = content_type
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    media == "application/json" || media.ends_with("+json")
}

/// Valor pronto para ficar dentro de uma string JSON (sem as aspas de fora).
fn json_escape(value: &str) -> String {
    let quoted = serde_json::to_string(value).unwrap_or_default();
    quoted
        .strip_prefix('"')
        .and_then(|inner| inner.strip_suffix('"'))
        .unwrap_or("")
        .to_owned()
}

/// Junta a base da integracao com o caminho da acao.
fn resolve_url(url: &str, base: &str) -> Result<String, String> {
    let url = url.trim();
    let base = base.trim();
    let lower = url.to_ascii_lowercase();
    let full = if lower.starts_with("http://") || lower.starts_with("https://") {
        url.to_owned()
    } else if base.is_empty() {
        return Err("Informe uma URL absoluta (http:// ou https://).".into());
    } else if url.is_empty() {
        base.to_owned()
    } else {
        format!(
            "{}/{}",
            base.trim_end_matches('/'),
            url.trim_start_matches('/')
        )
    };
    match reqwest::Url::parse(&full) {
        Ok(parsed) if matches!(parsed.scheme(), "http" | "https") => Ok(full),
        _ => Err("URL inválida (use http:// ou https://).".into()),
    }
}

/// Cabecalhos da integracao: `auth_header` como Authorization e a lista `headers`.
fn integration_headers(integration: &Integration) -> Result<Headers, String> {
    let mut headers = Vec::new();
    let auth = integration.secret("auth_header").trim();
    if !auth.is_empty() {
        let mut value =
            HeaderValue::from_str(auth).map_err(|_| "Valor inválido em auth_header.".to_owned())?;
        value.set_sensitive(true);
        headers.push((AUTHORIZATION, value));
    }
    headers.extend(parse_headers(integration.setting("headers"))?);
    Ok(headers)
}

/// Aceita "2xx", "200" ou lista ("200,201,3xx"). (numero, true) = classe inteira (2 = 2xx).
fn parse_expect(text: &str) -> Result<Vec<(u16, bool)>, String> {
    let text = if text.trim().is_empty() { "2xx" } else { text };
    let mut rules = Vec::new();
    for token in text
        .split([',', ';', ' ', '\n'])
        .map(str::trim)
        .filter(|t| !t.is_empty())
    {
        let lower = token.to_ascii_lowercase();
        let rule = if let Some(class) = lower.strip_suffix("xx") {
            class
                .parse::<u16>()
                .ok()
                .filter(|c| (1..=5).contains(c))
                .map(|c| (c, true))
        } else {
            lower
                .parse::<u16>()
                .ok()
                .filter(|c| (100..=599).contains(c))
                .map(|c| (c, false))
        };
        rules.push(rule.ok_or_else(|| format!("Status esperado inválido: {token}"))?);
    }
    Ok(rules)
}

fn status_matches(rules: &[(u16, bool)], status: u16) -> bool {
    rules.iter().any(|&(n, class)| {
        if class {
            status / 100 == n
        } else {
            status == n
        }
    })
}

pub(super) async fn run(ctx: &ActionCtx<'_>) -> Result<Option<i32>> {
    macro_rules! bail_log {
        ($msg:expr) => {{
            ctx.log.write("err", &$msg)?;
            return Ok(Some(1));
        }};
    }
    let base = ctx.integration.map(|i| i.setting("base_url"));
    let raw_url = match ctx.expand_required(ctx.action.url.as_deref().unwrap_or(""), "url") {
        Ok(url) => url,
        Err(message) => bail_log!(message),
    };
    let url = match resolve_url(&raw_url, base.unwrap_or("")) {
        Ok(url) => url,
        Err(message) => bail_log!(message),
    };
    if let Some(base) = base
        && let Err(message) = check_origin(&url, base)
    {
        bail_log!(message);
    }
    let method_text = match ctx.param("method").trim() {
        "" => "POST".to_owned(),
        m => m.to_ascii_uppercase(),
    };
    let method = match method_text.as_str() {
        "GET" => Method::GET,
        "POST" => Method::POST,
        "PUT" => Method::PUT,
        "PATCH" => Method::PATCH,
        "DELETE" => Method::DELETE,
        other => bail_log!(format!(
            "Método HTTP não suportado: {other} (use GET, POST, PUT, PATCH ou DELETE)."
        )),
    };
    let expect_text = ctx.param("expect_status");
    let rules = match parse_expect(&expect_text) {
        Ok(rules) => rules,
        Err(message) => bail_log!(message),
    };

    // Cabecalhos: integracao primeiro; os da acao substituem os de mesmo nome.
    let mut headers = match ctx.integration.map(integration_headers).transpose() {
        Ok(h) => h.unwrap_or_default(),
        Err(message) => bail_log!(message),
    };
    let own = match parse_headers(&ctx.param("headers")) {
        Ok(h) => h,
        Err(message) => bail_log!(message),
    };
    for (name, value) in own {
        headers.retain(|(n, _)| *n != name);
        headers.push((name, value));
    }

    // Content-type efetivo: o do cabecalho (integracao ou acao) ou o param (padrao JSON).
    let header_type = headers
        .iter()
        .find(|(n, _)| *n == CONTENT_TYPE)
        .map(|(_, value)| value.to_str().unwrap_or("").to_owned());
    let param_type = match ctx.param("content_type").trim() {
        "" => "application/json".to_owned(),
        other => other.to_owned(),
    };
    let json = is_json(header_type.as_deref().unwrap_or(&param_type));
    let body = if json {
        expand_with(&ctx.action.script, ctx.env, json_escape)
    } else {
        ctx.expand(&ctx.action.script)
    };
    let mut request = ctx.http().request(method, &url).timeout(ctx.timeout(30));
    for (name, value) in headers {
        request = request.header(name, value);
    }
    if !body.trim().is_empty() {
        if header_type.is_none() {
            request = request.header(CONTENT_TYPE, param_type);
        }
        request = request.body(body);
    }

    // Sem query nem usuario/senha (tokens costumam ir ali); os cabecalhos nunca vao para o log.
    ctx.log
        .write("sys", &format!("{method_text} {}", shown_url(&url)))?;
    let result = tokio::select! {
        biased;
        _ = ctx.signal.notified() => return Ok(None),
        result = async {
            let response = request.send().await?;
            let status = response.status();
            let (text, cut) = read_body_limited(response, BODY_READ_LIMIT).await?;
            Ok::<_, reqwest::Error>((status, text, cut))
        } => result,
    };
    let (status, text, cut) = match result {
        Ok(ok) => ok,
        Err(error) => bail_log!(error.without_url().to_string()),
    };
    ctx.log.write("sys", &format!("HTTP {status}"))?;
    // Mascara o texto inteiro antes de cortar: um segredo partido pelo corte nao vaza.
    let masked = ctx.log.mask(&text);
    let shown: String = masked.chars().take(BODY_LOG_LIMIT).collect();
    for line in shown.lines() {
        ctx.log.write_masked("out", line)?;
    }
    if cut || masked.chars().count() > BODY_LOG_LIMIT {
        ctx.log.write("sys", "(resposta cortada)")?;
    }
    if status_matches(&rules, status.as_u16()) {
        Ok(Some(0))
    } else {
        let expected = if expect_text.trim().is_empty() {
            "2xx"
        } else {
            expect_text.trim()
        };
        bail_log!(format!(
            "Status HTTP {} fora do esperado ({expected}).",
            status.as_u16()
        ))
    }
}

pub(super) async fn test(http: &reqwest::Client, integration: &Integration) -> Result<TestResult> {
    let fail = |message: String| {
        Ok(TestResult {
            ok: false,
            message,
            host_key: None,
        })
    };
    let base = integration.setting("base_url").trim();
    if base.is_empty() {
        return fail("Informe a URL base.".into());
    }
    let url = match resolve_url(base, "") {
        Ok(url) => url,
        Err(message) => return fail(message),
    };
    let headers = match integration_headers(integration) {
        Ok(h) => h,
        Err(message) => return fail(message),
    };
    let mut request = http.get(&url).timeout(Duration::from_secs(15));
    for (name, value) in headers {
        request = request.header(name, value);
    }
    match request.send().await {
        Ok(response) => {
            let code = response.status().as_u16();
            let message = if response.status().is_success() {
                format!("Respondeu HTTP {code}")
            } else {
                format!(
                    "Respondeu HTTP {code} (o servidor respondeu, mas não com sucesso; confira o caminho e a autenticação)"
                )
            };
            Ok(TestResult {
                ok: true,
                message,
                host_key: None,
            })
        }
        Err(error) => fail(format!(
            "Não foi possível conectar: {}",
            error.without_url()
        )),
    }
}

#[cfg(test)]
mod unit {
    use super::*;

    #[test]
    fn expect_status_rules() {
        let rules = parse_expect("200, 201,3xx").unwrap();
        assert!(status_matches(&rules, 201));
        assert!(status_matches(&rules, 302));
        assert!(!status_matches(&rules, 204));
        assert!(status_matches(&parse_expect("").unwrap(), 204));
        assert!(!status_matches(&parse_expect("").unwrap(), 404));
        assert!(parse_expect("abc").is_err());
    }

    #[test]
    fn url_resolution() {
        assert_eq!(
            resolve_url("/v1/x", "https://a.com/api/").unwrap(),
            "https://a.com/api/v1/x"
        );
        assert_eq!(resolve_url("", "https://a.com").unwrap(), "https://a.com");
        assert_eq!(
            resolve_url("http://b.com/x", "https://a.com").unwrap(),
            "http://b.com/x"
        );
        assert!(resolve_url("/x", "").is_err());
        assert!(resolve_url("ftp://x", "").is_err());
    }

    #[test]
    fn header_lines() {
        let h = parse_headers("X-A: 1\n\n  X-B :two:2 ").unwrap();
        assert_eq!(h.len(), 2);
        assert_eq!(h[1].1, "two:2");
        assert!(parse_headers("sem dois pontos").is_err());
    }
}
