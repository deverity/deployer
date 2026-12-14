//! Badge de status do pipeline: `GET /badges/{chave}.svg[?branch=...]`, imagem SVG publica (sem
//! sessao) no estilo "flat" do shields.io. A chave e aleatoria (`Pipeline.badge_key`); o handler
//! so le o nome, o estado e o status do ultimo run, nunca variaveis nem acoes.

use crate::infra::http::{ApiError, ApiResult, AppState};
use crate::pipelines::store::BadgeInfo;
use crate::runs::Status;
use axum::extract::rejection::{PathRejection, QueryRejection};
use axum::extract::{Path, Query, State};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde::Deserialize;

/// Tamanho maximo do branch aceito no filtro (igual ao limite de branch do pipeline).
const MAX_BRANCH_CHARS: usize = 255;
/// Tamanho maximo do rotulo (nome do pipeline) no SVG.
const MAX_LABEL_CHARS: usize = 40;

#[derive(Deserialize, Default)]
pub(crate) struct BadgeQuery {
    #[serde(default)]
    branch: Option<String>,
}

/// `GET /badges/{chave}.svg`: imagem do ultimo resultado do pipeline, sem cache.
pub(crate) async fn pipeline_badge(
    State(state): State<AppState>,
    file: Result<Path<String>, PathRejection>,
    query: Result<Query<BadgeQuery>, QueryRejection>,
) -> ApiResult<Response> {
    let not_found = || ApiError::not_found("badge nao encontrado");
    let Path(file) = file.map_err(|_| not_found())?;
    // Formato invalido: 404 sem consultar o banco.
    let key = file
        .strip_suffix(".svg")
        .filter(|key| crate::infra::is_random_key(key))
        .ok_or_else(not_found)?;
    // Query malformada vale como sem filtro.
    let branch = query
        .ok()
        .and_then(|Query(query)| query.branch)
        .map(|branch| branch.trim().to_owned())
        .filter(|branch| !branch.is_empty());
    if branch
        .as_deref()
        .is_some_and(|branch| branch.chars().count() > MAX_BRANCH_CHARS)
    {
        return Err(ApiError::bad_request("branch invalido"));
    }
    let info = state.db.badge_info(key)?.ok_or_else(not_found)?;
    let last = state.db.badge_status(info.pipeline_id, branch.as_deref())?;
    let (message, color) = badge_state(&info, last);
    let svg = render(&truncate_label(&info.name), message, color);
    Ok((
        StatusCode::OK,
        [
            (header::CONTENT_TYPE, "image/svg+xml; charset=utf-8"),
            (
                header::CACHE_CONTROL,
                "no-cache, no-store, must-revalidate, max-age=0",
            ),
            (header::PRAGMA, "no-cache"),
            (header::EXPIRES, "Thu, 01 Jan 1970 00:00:00 GMT"),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
            (
                header::CONTENT_SECURITY_POLICY,
                "default-src 'none'; style-src 'unsafe-inline'",
            ),
        ],
        svg,
    )
        .into_response())
}

/// Nome com no maximo 40 caracteres (o excedente vira `…`).
fn truncate_label(name: &str) -> String {
    if name.chars().count() <= MAX_LABEL_CHARS {
        return name.to_owned();
    }
    let mut label: String = name.chars().take(MAX_LABEL_CHARS - 1).collect();
    label.push('…');
    label
}

/// Texto e cor do lado direito. `last` = status e "teve erro ignorado".
/// Prioridade: desligado, pausado, depois o status do ultimo run.
fn badge_state(info: &BadgeInfo, last: Option<(Status, bool)>) -> (&'static str, &'static str) {
    if info.disabled {
        return ("desligado", "#9f9f9f");
    }
    if info.paused {
        return ("pausado", "#fe7d37");
    }
    match last {
        None => ("sem execuções", "#9f9f9f"),
        Some((Status::Success, true)) => ("sucesso com aviso", "#a4a61d"),
        Some((Status::Success, false)) => ("sucesso", "#4c1"),
        Some((Status::Failed, _)) => ("falhou", "#e05d44"),
        Some((Status::Running, _)) => ("executando", "#007ec6"),
        Some((Status::Waiting, _)) => ("aguardando aprovação", "#dfb317"),
        Some((Status::Queued, _)) => ("na fila", "#9f9f9f"),
        // Skipped nao chega aqui (a consulta os exclui); tratado como cancelado por seguranca.
        Some((Status::Cancelled | Status::Skipped, _)) => ("cancelado", "#9f9f9f"),
    }
}

/// SVG "flat" (altura 20, cantos 3). Todo texto passa por `escape_xml`.
pub(crate) fn render(label: &str, message: &str, color: &str) -> String {
    let lw = text_width(label) + 10;
    let mw = text_width(message) + 10;
    let w = lw + mw;
    let label = escape_xml(label);
    let message = escape_xml(message);
    let color = escape_xml(color);
    let lx = format!("{:.1}", f64::from(lw) / 2.0);
    let mx = format!("{:.1}", f64::from(lw) + f64::from(mw) / 2.0);
    format!(
        concat!(
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="{w}" height="20" role="img" aria-label="{label}: {message}">"##,
            "\n<title>{label}: {message}</title>\n",
            r##"<linearGradient id="s" x2="0" y2="100%"><stop offset="0" stop-color="#bbb" stop-opacity=".1"/><stop offset="1" stop-opacity=".1"/></linearGradient>"##,
            "\n",
            r##"<clipPath id="r"><rect width="{w}" height="20" rx="3" fill="#fff"/></clipPath>"##,
            "\n",
            r##"<g clip-path="url(#r)"><rect width="{lw}" height="20" fill="#555"/><rect x="{lw}" width="{mw}" height="20" fill="{color}"/><rect width="{w}" height="20" fill="url(#s)"/></g>"##,
            "\n",
            r##"<g fill="#fff" text-anchor="middle" font-family="Verdana,Geneva,DejaVu Sans,sans-serif" font-size="11">"##,
            "\n",
            r##"<text x="{lx}" y="15" fill="#010101" fill-opacity=".3">{label}</text><text x="{lx}" y="14">{label}</text>"##,
            "\n",
            r##"<text x="{mx}" y="15" fill="#010101" fill-opacity=".3">{message}</text><text x="{mx}" y="14">{message}</text>"##,
            "\n</g></svg>"
        ),
        w = w,
        lw = lw,
        mw = mw,
        lx = lx,
        mx = mx,
        label = label,
        message = message,
        color = color,
    )
}

/// Largura aproximada em pixels (Verdana 11px) de um texto.
fn text_width(text: &str) -> u32 {
    text.chars()
        .map(|c| match c {
            'i' | 'l' | 'j' | '!' | '|' | '.' | ',' | ':' | ';' | '\'' => 4,
            'f' | 'r' | 't' | 'I' | '(' | ')' | '[' | ']' | ' ' => 5,
            'm' | 'w' | 'M' | 'W' => 11,
            c if c.is_uppercase() => 8,
            _ => 7,
        })
        .sum()
}

/// Escapa para XML. Antes, troca por espaco os controles U+0000 a U+001F (inclusive tab e quebras
/// de linha, porque o rotulo e uma linha so), U+007F e os nao-caracteres U+FFFE/U+FFFF, que o
/// XML 1.0 nao aceita; sem isso o SVG ficaria invalido.
fn escape_xml(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '\u{0}'..='\u{1f}' | '\u{7f}' | '\u{fffe}' | '\u{ffff}' => out.push(' '),
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            c => out.push(c),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn info(disabled: bool, paused: bool) -> BadgeInfo {
        BadgeInfo {
            pipeline_id: 1,
            name: "Loja".into(),
            disabled,
            paused,
        }
    }

    #[test]
    fn render_escapa_o_rotulo() {
        let svg = render("Loja <dev> & \"teste\"", "sucesso", "#4c1");
        assert!(!svg.contains("<dev>"));
        assert!(svg.contains("&lt;dev&gt; &amp; &quot;teste&quot;"));
        assert!(svg.starts_with("<svg"));
        assert!(svg.ends_with("</svg>"));
    }

    #[test]
    fn escape_xml_remove_caracteres_invalidos() {
        assert_eq!(escape_xml("a\u{0}b\u{1b}c\nd"), "a b c d");
        assert_eq!(escape_xml("caf\u{e9} \u{1F680}"), "caf\u{e9} \u{1F680}");
        assert_eq!(escape_xml("a\u{7f}b\u{fffe}c\u{ffff}"), "a b c ");
        assert_eq!(escape_xml("'"), "&apos;");
    }

    #[test]
    fn largura_cresce_com_o_texto() {
        assert!(text_width("sucesso") < text_width("aguardando aprovação"));
        assert!(text_width("iii") < text_width("MMM"));
    }

    #[test]
    fn rotulo_longo_e_cortado() {
        let name = "a".repeat(60);
        let label = truncate_label(&name);
        assert_eq!(label.chars().count(), 40);
        assert!(label.ends_with('…'));
        assert_eq!(truncate_label("Loja"), "Loja");
    }

    #[test]
    fn estado_do_badge() {
        let ok = info(false, false);
        assert_eq!(badge_state(&ok, None), ("sem execuções", "#9f9f9f"));
        assert_eq!(
            badge_state(&ok, Some((Status::Success, false))),
            ("sucesso", "#4c1")
        );
        assert_eq!(
            badge_state(&ok, Some((Status::Success, true))),
            ("sucesso com aviso", "#a4a61d")
        );
        assert_eq!(
            badge_state(&ok, Some((Status::Failed, false))),
            ("falhou", "#e05d44")
        );
        assert_eq!(
            badge_state(&ok, Some((Status::Running, false))),
            ("executando", "#007ec6")
        );
        assert_eq!(
            badge_state(&ok, Some((Status::Waiting, false))),
            ("aguardando aprovação", "#dfb317")
        );
        assert_eq!(
            badge_state(&ok, Some((Status::Queued, false))),
            ("na fila", "#9f9f9f")
        );
        assert_eq!(
            badge_state(&ok, Some((Status::Cancelled, false))),
            ("cancelado", "#9f9f9f")
        );
        let failed = Some((Status::Failed, false));
        assert_eq!(
            badge_state(&info(false, true), failed),
            ("pausado", "#fe7d37")
        );
        assert_eq!(
            badge_state(&info(true, true), failed),
            ("desligado", "#9f9f9f")
        );
    }
}
