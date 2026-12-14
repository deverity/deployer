//! Acoes de notificacao: Teams (Adaptive Card) e Telegram (bot), com mensagem padrao.

use super::*;
use crate::integrations::Integration;
use crate::pipelines::{Action, ActionKind, TELEGRAM_ATTACH_LOG, TELEGRAM_PARSE_MODE};
use anyhow::Result;
use serde_json::json;
use std::collections::{HashMap, VecDeque};
use std::time::Duration;
use tokio::sync::Notify;

const ERROR_BODY_LIMIT: usize = 16 * 1024;
/// Tamanho maximo das linhas de log anexadas (bytes).
const LOG_ATTACH_LIMIT: usize = 1024 * 1024;
/// Limite da legenda do documento no Telegram (caracteres).
const CAPTION_LIMIT: usize = 1024;
/// Limite de uma mensagem do Telegram (caracteres).
const MESSAGE_LIMIT: usize = 4096;
/// A mensagem padrao e cortada aqui (antes do escape) para sobrar folga ao escape.
const DEFAULT_MESSAGE_LIMIT: usize = 3000;
/// Linhas por pagina na leitura do log de tras para frente.
const LOG_PAGE_LINES: i64 = 200;

/// Formato da mensagem do Telegram (`parse_mode` da API).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum ParseMode {
    #[default]
    Plain,
    Markdown,
    MarkdownV2,
    Html,
}

impl ParseMode {
    pub(crate) fn from_param(value: &str) -> Self {
        match value.trim() {
            "markdown" => Self::Markdown,
            "markdown_v2" => Self::MarkdownV2,
            "html" => Self::Html,
            _ => Self::Plain,
        }
    }

    pub(crate) fn api_value(self) -> Option<&'static str> {
        match self {
            Self::Plain => None,
            Self::Markdown => Some("Markdown"),
            Self::MarkdownV2 => Some("MarkdownV2"),
            Self::Html => Some("HTML"),
        }
    }

    /// Escapa texto comum (nao vale dentro de codigo, endereco de link ou atributo HTML).
    pub(crate) fn escape(self, text: &str) -> String {
        let mut out = String::with_capacity(text.len());
        for c in text.chars() {
            match self {
                Self::Plain => out.push(c),
                Self::Markdown => {
                    if matches!(c, '\\' | '_' | '*' | '`' | '[') {
                        out.push('\\');
                    }
                    out.push(c);
                }
                Self::MarkdownV2 => {
                    if "\\_*[]()~`>#+-=|{}.!".contains(c) {
                        out.push('\\');
                    }
                    out.push(c);
                }
                Self::Html => match c {
                    '&' => out.push_str("&amp;"),
                    '<' => out.push_str("&lt;"),
                    '>' => out.push_str("&gt;"),
                    '"' => out.push_str("&quot;"),
                    _ => out.push(c),
                },
            }
        }
        out
    }

    /// Escapa cada linha da mensagem padrao e poe a primeira em negrito (MarkdownV2 e HTML).
    /// Separa so por `\n` (sem `lines()`): em texto puro a mensagem sai identica a de antes.
    pub(crate) fn format_default(self, message: &str) -> String {
        message
            .split('\n')
            .enumerate()
            .map(|(index, line)| {
                let line = self.escape(line);
                match (index, self) {
                    (0, Self::MarkdownV2) => format!("*{line}*"),
                    (0, Self::Html) => format!("<b>{line}</b>"),
                    _ => line,
                }
            })
            .collect::<Vec<_>>()
            .join("\n")
    }
}

/// Qual log vai como arquivo depois da mensagem.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum AttachLog {
    #[default]
    None,
    FailedStep,
    Run,
}

impl AttachLog {
    fn from_param(value: &str) -> Self {
        match value.trim() {
            "failed_step" => Self::FailedStep,
            "run" => Self::Run,
            _ => Self::None,
        }
    }
}

/// Resultado de uma requisicao: status e corpo (so lido quando deu erro).
type Sent = Result<(reqwest::StatusCode, String), reqwest::Error>;

impl Runner {
    pub(super) async fn notify(
        &self,
        action: &Action,
        notification: &Notification,
        env: &HashMap<String, String>,
        log: &StepLog<'_>,
        signal: &Notify,
    ) -> Result<Option<i32>> {
        let Notification {
            url,
            token,
            chat_id,
            message,
            parse_mode,
            attach_log,
            ..
        } = notification;
        if let Some(error) = &notification.url_error {
            log.write("err", error)?;
            return Ok(Some(1));
        }
        let failed = env["DEPLOYER_STATUS"] == "failed";
        let missing_field = match action.kind {
            ActionKind::Teams if url.trim().is_empty() => Some("url"),
            ActionKind::Telegram if token.trim().is_empty() => Some("token"),
            ActionKind::Telegram if chat_id.trim().is_empty() => Some("chat_id"),
            _ => None,
        };
        if let Some(field) = missing_field {
            log.write("err", &format!("Campo obrigatorio ausente: {field}"))?;
            return Ok(Some(1));
        }

        let mut text = message.clone();
        if action.kind == ActionKind::Telegram && text.chars().count() > MESSAGE_LIMIT {
            if *parse_mode == ParseMode::Plain {
                text = text.chars().take(MESSAGE_LIMIT - 1).chain(['…']).collect();
            } else {
                // Cortar texto formatado quebraria as entidades.
                log.write(
                    "err",
                    "A mensagem passou de 4096 caracteres (limite do Telegram) depois de expandir as variaveis; encurte o texto",
                )?;
                return Ok(Some(1));
            }
        }
        let telegram_base = if url.trim().is_empty() {
            "https://api.telegram.org"
        } else {
            url.trim().trim_end_matches('/')
        };
        let (endpoint, payload) = match action.kind {
            ActionKind::Teams => {
                log.write("sys", "Enviando mensagem para o Teams")?;
                (
                    url.trim().to_owned(),
                    teams_payload(&text, &env["DEPLOYER_RUN_URL"], failed),
                )
            }
            ActionKind::Telegram => {
                log.write(
                    "sys",
                    &format!("Enviando mensagem para o Telegram (chat {chat_id})"),
                )?;
                let mut payload =
                    json!({"chat_id": chat_id, "text": text, "disable_web_page_preview": true});
                if let Some(mode) = parse_mode.api_value() {
                    payload["parse_mode"] = json!(mode);
                }
                (
                    format!("{telegram_base}/bot{}/sendMessage", token.trim()),
                    payload,
                )
            }
            _ => unreachable!("notify so trata Teams e Telegram"),
        };
        for line in log.mask(&text).lines() {
            log.write_masked("out", line)?;
        }

        let timeout = Duration::from_secs(action.timeout_secs.unwrap_or(30));
        let request = self.http.post(endpoint).timeout(timeout).json(&payload);
        let Some(result) = self.send_request(request, signal).await else {
            return Ok(None);
        };
        let hint = parse_mode
            .api_value()
            .map(|mode| format!("Confira a formatacao da mensagem ({mode}): o texto escrito na acao vai como esta; so os valores de ${{VAR}} sao escapados"));
        if !report(log, result, "Enviado", None, hint.as_deref())? {
            return Ok(Some(1));
        }
        if action.kind != ActionKind::Telegram || *attach_log == AttachLog::None {
            return Ok(Some(0));
        }
        self.send_log(notification, telegram_base, env, log, signal, timeout)
            .await
    }

    /// Envia a requisicao e le o corpo so quando deu erro. None = cancelado durante o envio.
    async fn send_request(
        &self,
        request: reqwest::RequestBuilder,
        signal: &Notify,
    ) -> Option<Sent> {
        tokio::select! {
            biased;
            _ = signal.notified() => None,
            result = async {
                let mut response = request.send().await?;
                let status = response.status();
                let body = if status.is_success() {
                    String::new()
                } else {
                    let mut body = Vec::new();
                    while body.len() < ERROR_BODY_LIMIT {
                        let Some(chunk) = response.chunk().await? else {
                            break;
                        };
                        let count = chunk.len().min(ERROR_BODY_LIMIT - body.len());
                        body.extend_from_slice(&chunk[..count]);
                    }
                    String::from_utf8_lossy(&body).into_owned()
                };
                Ok::<_, reqwest::Error>((status, body))
            } => Some(result),
        }
    }

    /// Anexa o log como documento (sendDocument), depois da mensagem enviada.
    async fn send_log(
        &self,
        notification: &Notification,
        base: &str,
        env: &HashMap<String, String>,
        log: &StepLog<'_>,
        signal: &Notify,
        timeout: Duration,
    ) -> Result<Option<i32>> {
        let mode = notification.attach_log;
        let failed_step = match (mode, notification.failed_step) {
            (AttachLog::FailedStep, None) => {
                log.write("sys", "Nenhum passo falhou nesta execucao: log nao anexado")?;
                return Ok(Some(0));
            }
            (_, step) => step,
        };
        let attachment =
            self.log_attachment(log, mode, failed_step, env, &notification.attach_secrets)?;
        let Some(attachment) = attachment else {
            if self.is_cancelled(log.run_id) {
                return Ok(None);
            }
            log.write("sys", "Log vazio: nada anexado")?;
            return Ok(Some(0));
        };
        let what = match (mode, failed_step) {
            (AttachLog::FailedStep, Some(step)) => format!(
                "Anexando o log do passo {} ({}): {} linha(s)",
                step + 1,
                attachment.step_name,
                attachment.lines
            ),
            _ => format!(
                "Anexando o log da execucao: {} passo(s), {} linha(s)",
                attachment.steps, attachment.lines
            ),
        };
        log.write("sys", &what)?;
        if attachment.omitted > 0 {
            log.write(
                "sys",
                &format!(
                    "Log maior que 1 MiB: enviadas so as ultimas linhas ({} linha(s) omitida(s))",
                    attachment.omitted
                ),
            )?;
        }
        let part = reqwest::multipart::Part::bytes(attachment.text.into_bytes())
            .file_name(attachment.name)
            .mime_str("text/plain; charset=utf-8")?;
        let form = reqwest::multipart::Form::new()
            .text("chat_id", notification.chat_id.clone())
            .text("caption", attachment.caption)
            .part("document", part);
        let request = self
            .http
            .post(format!(
                "{base}/bot{}/sendDocument",
                notification.token.trim()
            ))
            .timeout(timeout)
            .multipart(form);
        let Some(result) = self.send_request(request, signal).await else {
            return Ok(None);
        };
        let note = "Mensagem enviada, mas o envio do log falhou";
        let ok = report(log, result, "Log enviado", Some(note), None)?;
        Ok(Some(if ok { 0 } else { 1 }))
    }

    /// Monta o arquivo de log. None = sem linhas ou run cancelado durante a leitura.
    /// Le de tras para frente com orcamento de bytes: nunca traz mais que ~1 MiB + uma pagina.
    fn log_attachment(
        &self,
        log: &StepLog<'_>,
        mode: AttachLog,
        failed_step: Option<usize>,
        env: &HashMap<String, String>,
        secrets: &[String],
    ) -> Result<Option<Attachment>> {
        let run_id = log.run_id;
        let get = |key: &str| env.get(key).map(String::as_str).unwrap_or_default();
        let Some(run) = self.db.get_run(run_id)? else {
            return Ok(None);
        };
        let selected: Vec<&crate::runs::RunStep> = run
            .steps
            .iter()
            .filter(|step| match mode {
                AttachLog::FailedStep => Some(step.index) == failed_step,
                AttachLog::Run => step.index != log.step && step.status != Status::Queued,
                AttachLog::None => false,
            })
            .collect();

        // Leitura de tras para frente: do ultimo passo para o primeiro, parando quando enche.
        let mut bytes = 0usize;
        let mut full = false;
        let mut total = 0i64;
        let mut read = 0i64;
        let mut chunks: Vec<Vec<String>> = vec![Vec::new(); selected.len()];
        for (slot, step) in selected.iter().enumerate().rev() {
            total += self.db.count_log_lines(run_id, step.index)?;
            if full {
                continue;
            }
            let mut before = None;
            while !full {
                if self.is_cancelled(run_id) {
                    return Ok(None);
                }
                let page = self
                    .db
                    .get_log_page_desc(run_id, step.index, before, LOG_PAGE_LINES)?;
                let Some(last) = page.last() else { break };
                before = Some(last.seq);
                let short = (page.len() as i64) < LOG_PAGE_LINES;
                for line in page {
                    let text = strip_ansi(&line.text);
                    bytes += text.len() + 1;
                    read += 1;
                    chunks[slot].push(text);
                }
                if bytes > LOG_ATTACH_LIMIT {
                    full = true;
                }
                if short {
                    break;
                }
            }
        }
        if total == 0 {
            return Ok(None);
        }

        // Cada passo foi lido de tras para frente; o LogTail recebe tudo na ordem certa.
        let mut tail = LogTail::new(LOG_ATTACH_LIMIT);
        for (slot, lines) in chunks.into_iter().enumerate() {
            tail.begin_step(slot);
            for line in lines.into_iter().rev() {
                tail.push(line);
            }
        }
        let titles: Vec<String> = selected
            .iter()
            .map(|step| {
                format!(
                    "== Passo {}: {} ({}) - {} ==",
                    step.index + 1,
                    step.name,
                    step.group.label(),
                    step_status_label(step)
                )
            })
            .collect();
        let pipeline = get("DEPLOYER_PIPELINE");
        let number = get("DEPLOYER_RUN_NUMBER");
        let status = match get("DEPLOYER_STATUS") {
            "success" => "sucesso",
            "failed" => "falhou",
            "cancelled" => "cancelado",
            _ => "em andamento",
        };
        let head = format!(
            "{pipeline} #{number} - {status}\n{}\n",
            get("DEPLOYER_RUN_URL")
        );
        let unread = usize::try_from(total - read).unwrap_or(0);
        let (text, omitted) = attachment_text(&head, &titles, tail, unread);
        let text = log_mask(secrets, &text);
        let (name, caption) = match (mode, selected.first()) {
            (AttachLog::FailedStep, Some(step)) => (
                format!("execucao-{number}-passo-{}.txt", step.index + 1),
                format!("Log do passo \"{}\" - {pipeline} #{number}", step.name),
            ),
            _ => (
                format!("execucao-{number}.txt"),
                format!("Log da execucao {pipeline} #{number}"),
            ),
        };
        let caption = log_mask(secrets, &caption)
            .chars()
            .take(CAPTION_LIMIT)
            .collect();
        Ok(Some(Attachment {
            name,
            caption,
            text,
            omitted,
            steps: selected.len(),
            lines: total.max(0) as usize,
            step_name: selected
                .first()
                .map(|step| step.name.clone())
                .unwrap_or_default(),
        }))
    }
}

/// Mascara `secrets` (mais longos primeiro) em `text`.
fn log_mask(secrets: &[String], text: &str) -> String {
    secrets
        .iter()
        .filter(|secret| !secret.is_empty())
        .fold(text.to_owned(), |text, secret| {
            text.replace(secret.as_str(), "***")
        })
}

/// Escreve o resultado de uma requisicao no log do passo; true quando deu certo.
fn report(
    log: &StepLog<'_>,
    result: Sent,
    ok_label: &str,
    failure_note: Option<&str>,
    parse_hint: Option<&str>,
) -> Result<bool> {
    match result {
        Ok((status, _)) if status.is_success() => {
            log.write("sys", &format!("{ok_label} (HTTP {})", status.as_u16()))?;
            Ok(true)
        }
        Ok((status, body)) => {
            if let Some(note) = failure_note {
                log.write("sys", note)?;
            }
            let parse_error = body.contains("can't parse entities");
            let body: String = log.mask(&body).chars().take(300).collect();
            let prefix = log.mask(&format!("HTTP {}: ", status.as_u16()));
            log.write_masked("err", &format!("{prefix}{body}"))?;
            if let (true, Some(hint)) = (parse_error, parse_hint) {
                log.write("sys", hint)?;
            }
            Ok(false)
        }
        Err(error) => {
            if let Some(note) = failure_note {
                log.write("sys", note)?;
            }
            log.write("err", &error.without_url().to_string())?;
            Ok(false)
        }
    }
}

/// Status do passo no titulo do anexo (sem acento, como o resto do arquivo).
fn step_status_label(step: &crate::runs::RunStep) -> &'static str {
    if step.suppressed {
        return "falhou (erro ignorado)";
    }
    match step.status {
        Status::Success => "sucesso",
        Status::Failed => "falhou",
        Status::Cancelled => "cancelado",
        Status::Skipped => "pulado",
        Status::Running => "rodando",
        Status::Queued | Status::Waiting => "aguardando",
    }
}

/// Texto do arquivo: cabecalho, linha de corte (se houve) e, por passo, o titulo e as linhas
/// guardadas. Com corte, os passos anteriores ao primeiro que ainda tem linha guardada ficam de
/// fora (todas as linhas deles foram omitidas). Devolve o texto e o total de linhas omitidas.
fn attachment_text(head: &str, titles: &[String], tail: LogTail, unread: usize) -> (String, usize) {
    let omitted = unread + tail.omitted;
    let mut text = head.to_owned();
    if omitted > 0 {
        text.push_str(&format!(
            "[inicio do log cortado: {omitted} linha(s) omitida(s); limite de 1 MiB]\n"
        ));
    }
    let first = if omitted > 0 {
        tail.lines.front().map_or(0, |(step, _)| *step)
    } else {
        0
    };
    let mut lines = tail.lines.into_iter().peekable();
    for (slot, title) in titles.iter().enumerate().skip(first) {
        text.push('\n');
        text.push_str(title);
        text.push('\n');
        while let Some((_, line)) = lines.next_if(|(step, _)| *step == slot) {
            text.push_str(&line);
            text.push('\n');
        }
    }
    (text, omitted)
}

/// Arquivo de log pronto para o sendDocument.
struct Attachment {
    name: String,
    caption: String,
    text: String,
    omitted: usize,
    steps: usize,
    lines: usize,
    step_name: String,
}

/// Junta linhas guardando so as ultimas que cabem em `limit` bytes.
/// Os titulos dos passos ficam fora da conta: sao montados depois, em `attachment_text`.
pub(crate) struct LogTail {
    limit: usize,
    /// Linhas guardadas, cada uma com a posicao do passo de onde veio (ver `begin_step`).
    lines: VecDeque<(usize, String)>,
    bytes: usize,
    omitted: usize,
    step: usize,
}

impl LogTail {
    pub(crate) fn new(limit: usize) -> Self {
        Self {
            limit,
            lines: VecDeque::new(),
            bytes: 0,
            omitted: 0,
            step: 0,
        }
    }

    /// As proximas linhas sao do passo nesta posicao da lista do anexo.
    fn begin_step(&mut self, step: usize) {
        self.step = step;
    }

    pub(crate) fn push(&mut self, line: String) {
        let size = line.len() + 1;
        if size > self.limit {
            self.omitted += 1;
            return;
        }
        self.bytes += size;
        self.lines.push_back((self.step, line));
        while self.bytes > self.limit {
            let Some((_, old)) = self.lines.pop_front() else {
                break;
            };
            self.bytes -= old.len() + 1;
            self.omitted += 1;
        }
    }
}

/// Remove sequencias ANSI: `ESC [ ... letra final`, `ESC ] ... BEL` (ou ST) e `ESC` + um caractere.
pub(crate) fn strip_ansi(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '\x1b' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('[') => {
                for next in chars.by_ref() {
                    if ('\x40'..='\x7e').contains(&next) {
                        break;
                    }
                }
            }
            Some(']') => {
                while let Some(next) = chars.next() {
                    if next == '\x07' {
                        break;
                    }
                    if next == '\x1b' {
                        // ST = ESC \
                        chars.next();
                        break;
                    }
                }
            }
            _ => {}
        }
    }
    out
}

pub(crate) struct Notification {
    pub(super) url: String,
    pub(super) token: String,
    pub(super) chat_id: String,
    pub(super) message: String,
    pub(super) parse_mode: ParseMode,
    pub(super) attach_log: AttachLog,
    /// Preenchidos pelo runner so para Telegram.
    pub(super) failed_step: Option<usize>,
    pub(super) attach_secrets: Vec<String>,
    /// `url` cita ${VAR} inexistente ou vazia: o passo falha com esta mensagem sem enviar nada
    /// (vazia, a URL do Telegram cairia na API padrao e a do Teams na da integracao).
    pub(super) url_error: Option<String>,
}

/// Mensagem de erro se `url` nao tem a mesma origem (esquema, host e porta) da API do Telegram
/// da integracao (`api_url`, ou a API padrao quando vazia).
fn telegram_origin_error(url: &str, api_url: &str) -> Option<String> {
    let base = match api_url.trim() {
        "" => "https://api.telegram.org",
        base => base,
    };
    let same = match (reqwest::Url::parse(url.trim()), reqwest::Url::parse(base)) {
        (Ok(url), Ok(base)) => url.origin() == base.origin(),
        _ => false,
    };
    (!same).then(|| {
        "Recusado: a URL da API do Telegram na ação não está no mesmo servidor (esquema, host e \
         porta) da API da integração. O token da integração só vai para ela: deixe a URL vazia, \
         ajuste a integração ou informe o token na própria ação."
            .to_owned()
    })
}

/// Valor proprio da acao ou, se vazio, o da integracao.
fn own_or<'a>(own: &'a Option<String>, fallback: &'a str) -> &'a str {
    match own.as_deref() {
        Some(own) if !own.trim().is_empty() => own,
        _ => fallback,
    }
}

impl Notification {
    /// Campos vazios na acao vem da integracao (Teams: secret url; Telegram: secret token,
    /// settings chat_id e api_url).
    pub(crate) fn new(
        action: &Action,
        env: &HashMap<String, String>,
        integration: Option<&Integration>,
    ) -> Self {
        let field = |value: &Option<String>, fallback: &str| expand(own_or(value, fallback), env);
        let telegram = action.kind == ActionKind::Telegram;
        let param = |key: &str| action.params.get(key).map_or("", String::as_str);
        let (parse_mode, attach_log) = if telegram {
            (
                ParseMode::from_param(param(TELEGRAM_PARSE_MODE)),
                AttachLog::from_param(param(TELEGRAM_ATTACH_LOG)),
            )
        } else {
            (ParseMode::Plain, AttachLog::None)
        };
        let message = expand_with(&action.script, env, |value| parse_mode.escape(value));
        let (url, token, chat_id) = match integration {
            Some(i) if action.kind == ActionKind::Teams => (i.secret("url"), "", ""),
            Some(i) => (
                i.setting("api_url"),
                i.secret("token"),
                i.setting("chat_id"),
            ),
            None => ("", "", ""),
        };
        let message = if !message.trim().is_empty() {
            message
        } else if telegram {
            parse_mode.format_default(&cut_default(&default_message(env)))
        } else {
            default_message(env)
        };
        let (url, mut url_error) = match expand_required(own_or(&action.url, url), env, "url") {
            Ok(url) => (url, None),
            Err(error) => (String::new(), Some(error)),
        };
        // Telegram com o token da integracao: a URL propria da acao nao pode levar o token para
        // outro servidor que nao o da API configurada na integracao (ou a API padrao).
        if telegram
            && url_error.is_none()
            && let Some(integration) = integration
            && action
                .token
                .as_deref()
                .is_none_or(|own| own.trim().is_empty())
            && !url.trim().is_empty()
        {
            url_error = telegram_origin_error(&url, integration.setting("api_url"));
        }
        Self {
            url,
            token: field(&action.token, token),
            chat_id: field(&action.chat_id, chat_id),
            message,
            parse_mode,
            attach_log,
            failed_step: None,
            attach_secrets: Vec::new(),
            url_error,
        }
    }
}

/// Corta a mensagem padrao em linha inteira (maximo de 3000 caracteres, ja com a ultima linha de aviso).
pub(crate) fn cut_default(message: &str) -> String {
    const NOTE: &str = "… (mensagem cortada)";
    if message.chars().count() <= DEFAULT_MESSAGE_LIMIT {
        return message.to_owned();
    }
    let mut kept: Vec<&str> = Vec::new();
    let mut size = NOTE.chars().count();
    for line in message.lines() {
        let line_size = line.chars().count() + 1;
        if size + line_size > DEFAULT_MESSAGE_LIMIT {
            break;
        }
        size += line_size;
        kept.push(line);
    }
    kept.push(NOTE);
    kept.join("\n")
}

pub(crate) fn expand(input: &str, env: &HashMap<String, String>) -> String {
    expand_with(input, env, str::to_owned)
}

/// Nomes citados como `${VAR}` que nao existem no run ou estao vazios (na ordem, sem repetir).
pub(crate) fn missing_vars(mut input: &str, env: &HashMap<String, String>) -> Vec<String> {
    let mut missing: Vec<String> = Vec::new();
    while let Some((_, variable)) = input.split_once("${") {
        let Some((key, rest)) = variable.split_once('}') else {
            break;
        };
        if env.get(key).is_none_or(String::is_empty) && !missing.iter().any(|name| name == key) {
            missing.push(key.to_owned());
        }
        input = rest;
    }
    missing
}

/// `expand` para caminhos e URLs: `${VAR}` inexistente ou vazia vira erro (com `field` na
/// mensagem) em vez de sumir do texto, porque o vazio mudaria o alvo em silencio (ex.: origem
/// "${BUILD}" virando a pasta de trabalho inteira, ou a URL caindo no padrao).
pub(crate) fn expand_required(
    input: &str,
    env: &HashMap<String, String>,
    field: &str,
) -> Result<String, String> {
    let missing = missing_vars(input, env);
    if missing.is_empty() {
        return Ok(expand(input, env));
    }
    let names = missing
        .iter()
        .map(|name| format!("${{{name}}}"))
        .collect::<Vec<_>>()
        .join(", ");
    Err(if missing.len() == 1 {
        format!(
            "Em {field}, a variável {names} não existe ou está vazia: defina a variável no pipeline ou no projeto (o passo não roda com o campo incompleto)."
        )
    } else {
        format!(
            "Em {field}, as variáveis {names} não existem ou estão vazias: defina as variáveis no pipeline ou no projeto (o passo não roda com o campo incompleto)."
        )
    })
}

/// Expande `${VAR}`; `escape` trata cada valor (o texto em volta fica como esta).
pub(crate) fn expand_with(
    mut input: &str,
    env: &HashMap<String, String>,
    escape: impl Fn(&str) -> String,
) -> String {
    let mut output = String::new();
    while let Some((prefix, variable)) = input.split_once("${") {
        let Some((key, rest)) = variable.split_once('}') else {
            break;
        };
        output.push_str(prefix);
        if let Some(value) = env.get(key) {
            output.push_str(&escape(value));
        }
        input = rest;
    }
    output.push_str(input);
    output
}

pub(crate) fn default_message(env: &HashMap<String, String>) -> String {
    let get = |key: &str| env.get(key).map(String::as_str).unwrap_or_default();
    let pipeline = get("DEPLOYER_PIPELINE");
    let number = get("DEPLOYER_RUN_NUMBER");
    let mut lines = vec![match get("DEPLOYER_STATUS") {
        "success" => format!("✅ {pipeline} #{number} concluido com sucesso"),
        "failed" => format!("❌ {pipeline} #{number} falhou"),
        "cancelled" => format!("⏹ {pipeline} #{number} cancelado"),
        _ => format!("⏳ {pipeline} #{number} em andamento"),
    }];
    if get("DEPLOYER_TIMED_OUT") == "true" {
        lines.push("Motivo: tempo limite da execucao esgotado".into());
    }
    let failed_step = get("DEPLOYER_FAILED_STEP");
    if !failed_step.is_empty() {
        lines.push(format!("Passo que falhou: {failed_step}"));
    }
    let suppressed = get("DEPLOYER_SUPPRESSED_STEPS");
    if !suppressed.is_empty() {
        lines.push(format!("Erro ignorado em: {suppressed}"));
    }
    lines.push(format!("Branch: {}", get("DEPLOYER_BRANCH")));
    let commit = get("DEPLOYER_COMMIT");
    let message = get("DEPLOYER_COMMIT_MESSAGE");
    if !commit.is_empty() {
        lines.push(if message.is_empty() {
            format!("Commit: {commit}")
        } else {
            format!("Commit: {commit} - {message}")
        });
    }
    let author = get("DEPLOYER_TRIGGERED_BY");
    if !author.is_empty() {
        lines.push(format!("Disparado por: {author}"));
    }
    let comment = get("DEPLOYER_RUN_COMMENT");
    if !comment.is_empty() {
        lines.push(format!("Comentario: {comment}"));
    }
    let site = get("DEPLOYER_SITE_URL");
    if !site.is_empty() {
        lines.push(format!("Site: {site}"));
    }
    lines.extend(get("DEPLOYER_CHANGES_SUMMARY").lines().map(str::to_owned));
    lines.push(get("DEPLOYER_RUN_URL").to_owned());
    lines.join("\n")
}

pub(crate) fn teams_payload(message: &str, run_url: &str, failed: bool) -> serde_json::Value {
    let mut lines = message.lines();
    let mut body = vec![json!({
        "type": "TextBlock",
        "text": lines.next().unwrap_or(""),
        "weight": "Bolder",
        "size": "Medium",
        "color": if failed { "Attention" } else { "Good" },
        "wrap": true,
    })];
    // No TextBlock do Teams um "\n" sozinho e ignorado; "\n\n" quebra a linha.
    let rest = lines.collect::<Vec<_>>().join("\n\n");
    if !rest.is_empty() {
        body.push(json!({"type": "TextBlock", "text": rest, "wrap": true}));
    }
    json!({
        "type": "message",
        "attachments": [{
            "contentType": "application/vnd.microsoft.card.adaptive",
            "contentUrl": null,
            "content": {
                "$schema": "http://adaptivecards.io/schemas/adaptive-card.json",
                "type": "AdaptiveCard",
                "version": "1.4",
                "body": body,
                "actions": [{"type": "Action.OpenUrl", "title": "Abrir execucao", "url": run_url}],
            },
        }],
    })
}

#[cfg(test)]
mod unit {
    use super::*;

    #[test]
    fn default_message_mostra_erro_ignorado() {
        let mut env = HashMap::from([("DEPLOYER_STATUS".into(), "success".into())]);
        assert!(
            !default_message(&env)
                .lines()
                .any(|line| line.starts_with("Erro ignorado"))
        );
        env.insert("DEPLOYER_SUPPRESSED_STEPS".into(), "Testes".into());
        assert!(
            default_message(&env)
                .lines()
                .any(|line| line == "Erro ignorado em: Testes")
        );
    }

    #[test]
    fn default_message_mostra_tempo_limite() {
        let mut env = HashMap::from([
            ("DEPLOYER_PIPELINE".into(), "Loja".into()),
            ("DEPLOYER_RUN_NUMBER".into(), "3".into()),
            ("DEPLOYER_STATUS".into(), "failed".into()),
            ("DEPLOYER_FAILED_STEP".into(), "Publicar".into()),
            ("DEPLOYER_TIMED_OUT".into(), "true".into()),
        ]);
        let message = default_message(&env);
        let lines: Vec<_> = message.lines().collect();
        assert_eq!(lines[0], "❌ Loja #3 falhou");
        assert_eq!(lines[1], "Motivo: tempo limite da execucao esgotado");
        assert_eq!(lines[2], "Passo que falhou: Publicar");

        env.insert("DEPLOYER_TIMED_OUT".into(), String::new());
        assert!(
            !default_message(&env)
                .lines()
                .any(|line| line.starts_with("Motivo:"))
        );
        env.remove("DEPLOYER_TIMED_OUT");
        assert!(
            !default_message(&env)
                .lines()
                .any(|line| line.starts_with("Motivo:"))
        );
    }

    /// Env minimo que default_message le (os campos sem linha fixa ficam vazios).
    fn env(status: &str) -> HashMap<String, String> {
        [
            ("DEPLOYER_PIPELINE", "Site"),
            ("DEPLOYER_RUN_NUMBER", "7"),
            ("DEPLOYER_STATUS", status),
            ("DEPLOYER_FAILED_STEP", ""),
            ("DEPLOYER_BRANCH", "main"),
            ("DEPLOYER_COMMIT", ""),
            ("DEPLOYER_COMMIT_MESSAGE", ""),
            ("DEPLOYER_TRIGGERED_BY", ""),
            ("DEPLOYER_RUN_URL", "https://deployer.example/#/runs/1"),
        ]
        .into_iter()
        .map(|(key, value)| (key.to_owned(), value.to_owned()))
        .collect()
    }

    #[test]
    fn default_message_tells_each_status() {
        assert!(default_message(&env("success")).starts_with("✅ Site #7 concluido com sucesso"));
        assert!(default_message(&env("failed")).starts_with("❌ Site #7 falhou"));
        assert!(default_message(&env("cancelled")).starts_with("⏹ Site #7 cancelado"));
        assert!(default_message(&env("running")).starts_with("⏳ Site #7 em andamento"));
    }

    #[test]
    fn default_message_includes_optional_details_with_partial_env() {
        let env = HashMap::from([
            ("DEPLOYER_RUN_COMMENT".into(), "deploy da sprint".into()),
            ("DEPLOYER_SITE_URL".into(), "https://example.com".into()),
        ]);
        let message = default_message(&env);
        assert!(
            message
                .lines()
                .any(|line| line == "Comentario: deploy da sprint")
        );
        assert!(
            message
                .lines()
                .any(|line| line == "Site: https://example.com")
        );
    }

    #[test]
    fn telegram_escapa_cada_formato() {
        assert_eq!(ParseMode::Markdown.escape("a_b*c[d]"), "a\\_b\\*c\\[d]");
        assert_eq!(
            ParseMode::MarkdownV2.escape("loja-v2.1 (ok)! a\\b"),
            "loja\\-v2\\.1 \\(ok\\)\\! a\\\\b"
        );
        assert_eq!(
            ParseMode::Html.escape("<b>&\"x\""),
            "&lt;b&gt;&amp;&quot;x&quot;"
        );
        assert_eq!(ParseMode::Plain.escape("a_b<c>"), "a_b<c>");
    }

    #[test]
    fn telegram_mensagem_padrao_formatada() {
        let mut env = env("failed");
        env.insert("DEPLOYER_PIPELINE".into(), "Loja_<prod>".into());
        let message = default_message(&env);
        let markdown = ParseMode::Markdown.format_default(&message);
        assert!(markdown.starts_with("❌ Loja\\_<prod> #7 falhou\n"));
        let v2 = ParseMode::MarkdownV2.format_default(&message);
        assert!(v2.starts_with("*❌ Loja\\_<prod\\> \\#7 falhou*\n"));
        assert!(v2.contains("https://deployer\\.example/"));
        let html = ParseMode::Html.format_default(&message);
        assert!(html.starts_with("<b>❌ Loja_&lt;prod&gt; #7 falhou</b>\n"));
        // Texto puro: igual a mensagem de antes, inclusive a quebra final sem URL.
        env.insert("DEPLOYER_RUN_URL".into(), String::new());
        let message = default_message(&env);
        assert!(message.ends_with('\n'));
        assert_eq!(ParseMode::Plain.format_default(&message), message);
    }

    #[test]
    fn expand_with_escapa_so_os_valores() {
        let env = HashMap::from([("X".to_owned(), "a.b".to_owned())]);
        assert_eq!(
            expand_with("*Deploy* ${X}", &env, |v| ParseMode::MarkdownV2.escape(v)),
            "*Deploy* a\\.b"
        );
        assert_eq!(expand("*Deploy* ${X}", &env), "*Deploy* a.b");
    }

    #[test]
    fn expand_required_recusa_variavel_inexistente_ou_vazia() {
        let env = HashMap::from([
            ("HOST".to_owned(), "api.example".to_owned()),
            ("VAZIA".to_owned(), String::new()),
        ]);
        assert_eq!(
            expand_required("https://${HOST}/a/${HOST}", &env, "url"),
            Ok("https://api.example/a/api.example".to_owned())
        );
        // Texto sem variavel ou com "${" sem fecho fica como esta.
        assert_eq!(
            expand_required("/srv/app", &env, "workdir"),
            Ok("/srv/app".into())
        );
        assert_eq!(
            expand_required("a ${X", &env, "workdir"),
            Ok("a ${X".into())
        );
        assert_eq!(
            missing_vars("${NAO}/${VAZIA}/${HOST}/${NAO}", &env),
            ["NAO", "VAZIA"]
        );
        assert_eq!(
            expand_required("https://${NAO}/x", &env, "url").unwrap_err(),
            "Em url, a variável ${NAO} não existe ou está vazia: defina a variável no pipeline \
             ou no projeto (o passo não roda com o campo incompleto)."
        );
        // Teams/Telegram: `url` da acao com variavel faltando nao cai na URL da integracao.
        let integration = Integration {
            id: 1,
            project_id: None,
            kind: crate::integrations::IntegrationKind::Teams,
            name: "Canal".into(),
            settings: Default::default(),
            secrets: [("url".to_owned(), "https://canal.example/hook".to_owned())].into(),
            created_at: String::new(),
            updated_at: String::new(),
        };
        let teams = |url: Option<&str>| Action {
            kind: ActionKind::Teams,
            url: url.map(str::to_owned),
            ..Action::default()
        };
        let missing = Notification::new(&teams(Some("${VAZIA}")), &env, Some(&integration));
        assert!(
            missing
                .url_error
                .as_deref()
                .is_some_and(|error| error.starts_with("Em url, a variável ${VAZIA}"))
        );
        assert_eq!(missing.url, "");
        let fallback = Notification::new(&teams(None), &env, Some(&integration));
        assert_eq!(fallback.url_error, None);
        assert_eq!(fallback.url, "https://canal.example/hook");
        let own = Notification::new(&teams(Some("https://${HOST}/h")), &env, None);
        assert_eq!(own.url, "https://api.example/h");

        // Telegram: o token da integracao so vai para a API dela (ou a padrao).
        let bot = Integration {
            kind: crate::integrations::IntegrationKind::Telegram,
            secrets: [("token".to_owned(), "123:abc".to_owned())].into(),
            ..integration.clone()
        };
        let telegram = |url: Option<&str>, token: Option<&str>| Action {
            kind: ActionKind::Telegram,
            url: url.map(str::to_owned),
            token: token.map(str::to_owned),
            ..Action::default()
        };
        let other = Notification::new(
            &telegram(Some("https://outro.example"), None),
            &env,
            Some(&bot),
        );
        assert!(
            other
                .url_error
                .as_deref()
                .is_some_and(|error| error.starts_with("Recusado: a URL da API do Telegram"))
        );
        let same = Notification::new(
            &telegram(Some("https://api.telegram.org/"), None),
            &env,
            Some(&bot),
        );
        assert_eq!(same.url_error, None);
        // Token proprio da acao: a URL e escolha de quem configurou a acao.
        let own_token = Notification::new(
            &telegram(Some("https://outro.example"), Some("999:xyz")),
            &env,
            Some(&bot),
        );
        assert_eq!(own_token.url_error, None);

        let error = expand_required("${NAO}/${VAZIA}", &env, "target").unwrap_err();
        assert!(
            error.starts_with(
                "Em target, as variáveis ${NAO}, ${VAZIA} não existem ou estão vazias"
            ),
            "{error}"
        );
    }

    #[test]
    fn mensagem_padrao_cortada_antes_do_escape() {
        let long = (0..400)
            .map(|i| format!("linha.{i:04}"))
            .collect::<Vec<_>>()
            .join("\n");
        let cut = cut_default(&long);
        assert!(cut.chars().count() <= 3000);
        assert!(cut.ends_with("… (mensagem cortada)"));
        assert!(cut.lines().rev().nth(1).unwrap().starts_with("linha."));
        let escaped = ParseMode::MarkdownV2.format_default(&cut);
        assert!(escaped.contains("linha\\.0000"));
        assert_eq!(cut_default("curta"), "curta");
    }

    #[test]
    fn log_tail_guarda_o_final() {
        let mut tail = LogTail::new(10);
        for line in ["aaaa", "bbbb", "cccc"] {
            tail.push(line.into());
        }
        // Cada linha ocupa 5 bytes (com o \n): cabem duas.
        let kept: Vec<_> = tail.lines.iter().map(|(_, line)| line.as_str()).collect();
        assert_eq!(kept, ["bbbb", "cccc"]);
        assert_eq!(tail.omitted, 1);
        tail.push("linha-muito-maior-que-o-limite".into());
        assert_eq!(tail.omitted, 2);
        assert_eq!(tail.lines.len(), 2);
    }

    #[test]
    fn anexo_cortado_mantem_o_titulo_do_passo() {
        let titles = ["== Passo 1 ==".to_owned(), "== Passo 2 ==".to_owned()];
        let head = "Loja #1 - falhou\nhttps://loja.exemplo.com/#/runs/1\n";
        // Passo 1 inteiro e o comeco do passo 2 nao cabem: o titulo do passo 2 continua.
        let mut tail = LogTail::new(10);
        tail.begin_step(0);
        tail.push("um".into());
        tail.begin_step(1);
        for line in ["aaaa", "bbbb", "cccc"] {
            tail.push(line.into());
        }
        let (text, omitted) = attachment_text(head, &titles, tail, 3);
        assert_eq!(omitted, 5);
        assert_eq!(
            text,
            format!(
                "{head}[inicio do log cortado: 5 linha(s) omitida(s); limite de 1 MiB]\n\n== Passo 2 ==\nbbbb\ncccc\n"
            )
        );

        // Sem corte: todos os passos, inclusive o que nao tem linha.
        let mut tail = LogTail::new(100);
        tail.begin_step(1);
        tail.push("dois".into());
        let (text, omitted) = attachment_text(head, &titles, tail, 0);
        assert_eq!(omitted, 0);
        assert_eq!(
            text,
            format!("{head}\n== Passo 1 ==\n\n== Passo 2 ==\ndois\n")
        );
    }

    #[test]
    fn remove_ansi() {
        assert_eq!(
            strip_ansi("\x1b[31merro\x1b[0m \x1b]0;titulo\x07ok"),
            "erro ok"
        );
    }
}
