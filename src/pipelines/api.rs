//! Rotas de pipelines e o botao Executar.

use crate::infra::Id;
use crate::infra::db::Db;
use crate::infra::events::Event;
use crate::infra::http::{ApiError, ApiResult, AppState, write_lock};
use crate::integrations::IntegrationKind;
use crate::pipelines::env::{EnvScope, normalize_env};
use crate::pipelines::permissions::{self, effective_access};
use crate::pipelines::{
    ACTION_RESULTS, Action, ActionKind, Condition, ConditionKind, EnvVar, Pipeline, PipelineAccess,
    PipelineInput, TELEGRAM_ATTACH_LOG, TELEGRAM_PARSE_MODE, TriggerMode, parse_hour,
    parse_weekdays, schedule,
};
use crate::projects::api::{can_see_project, visible_project};
use crate::runs::runner::TriggerInfo;
use crate::runs::targets::DeployTarget;
use crate::runs::{Run, RunInput, RunVar};
use crate::users::api::require_admin;
use crate::users::{Role, User};
use anyhow::Result;
use axum::body::Bytes;
use axum::extract::rejection::{JsonRejection, PathRejection, QueryRejection};
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::http::header::{CONTENT_DISPOSITION, HeaderValue};
use axum::response::IntoResponse;
use axum::routing::{get, post};
use axum::{Extension, Json, Router};
use serde::Deserialize;
use serde::Serialize;
use serde_json::Value;
use std::collections::{BTreeMap, HashSet};

pub(crate) fn routes() -> Router<AppState> {
    Router::new()
        .merge(permissions::routes())
        .route("/pipelines", get(list_pipelines).post(create_pipeline))
        .route("/pipelines/schedule/preview", get(preview_schedule))
        .route(
            "/pipelines/{id}",
            get(get_pipeline)
                .put(update_pipeline)
                .delete(delete_pipeline),
        )
        .route("/pipelines/{id}/run", post(run_pipeline))
        .route("/pipelines/{id}/resume", post(resume_pipeline))
        .route("/pipelines/{id}/badge-key", post(regenerate_badge_key))
        .route("/pipelines/{id}/export", get(export_pipeline))
        .route("/pipelines/{id}/targets", get(list_targets))
        .route(
            "/pipelines/{id}/targets/{target}",
            axum::routing::delete(forget_target),
        )
        .route("/pipelines/import", post(import_pipeline))
}

/// Pipeline visivel para o usuario, com `access` preenchido. `masked` = versao para mostrar: env secreto vazio e,
/// para quem nao gerencia, as credenciais escritas nas acoes redigidas (ver `redact_for_viewer`). Sem `masked`
/// (executar e rodar de novo) volta tudo, para o runner.
pub(crate) fn pipeline(db: &Db, user: &User, id: Id, masked: bool) -> ApiResult<Pipeline> {
    let missing = || ApiError::not_found("Pipeline não encontrado");
    let mut pipeline = db.get_pipeline(id, masked)?.ok_or_else(missing)?;
    let access = effective_access(db, user, &pipeline)?;
    if access == PipelineAccess::None {
        return Err(missing());
    }
    pipeline.access = Some(access);
    if masked {
        redact_for_viewer(&mut pipeline);
    }
    Ok(pipeline)
}

/// Quem nao gerencia o pipeline (membro com Executar ou So ver) nao recebe as credenciais escritas direto nas
/// acoes: mesma redacao do export (token, URL do Teams/Slack/Discord/Telegram, usuario/senha e parametros
/// sensiveis da URL do webhook, cabecalhos de autenticacao). Quem gerencia recebe tudo, porque edita.
fn redact_for_viewer(pipeline: &mut Pipeline) {
    if pipeline.access == Some(PipelineAccess::Manage) {
        return;
    }
    let mut redacted = Vec::new();
    for (group, actions) in [
        ("actions", &mut pipeline.actions),
        ("on_failure", &mut pipeline.on_failure),
        ("on_success", &mut pipeline.on_success),
        ("on_recovery", &mut pipeline.on_recovery),
        ("on_cancel", &mut pipeline.on_cancel),
        ("on_waiting", &mut pipeline.on_waiting),
        ("on_suppressed", &mut pipeline.on_suppressed),
    ] {
        for (i, action) in actions.iter_mut().enumerate() {
            redact_action_secrets(group, i, action, &mut redacted);
        }
    }
}

pub(crate) fn can_see_pipeline(db: &Db, user: &User, pipeline: &Pipeline) -> ApiResult<bool> {
    Ok(effective_access(db, user, pipeline)? != PipelineAccess::None)
}

pub(crate) fn pipeline_changed(state: &AppState, pipeline_id: Id) {
    state.events.publish(Event::PipelineChanged { pipeline_id });
}

/// Preenche `badge_key` so para quem gerencia o pipeline (padrao invertido: a chave fica escondida
/// em todo caminho e entra apenas aqui).
fn with_badge_key(state: &AppState, pipeline: &mut Pipeline) -> ApiResult<()> {
    if pipeline.access == Some(PipelineAccess::Manage) {
        pipeline.badge_key = state.db.badge_key(pipeline.id)?;
    }
    Ok(())
}

fn mask_pipeline(mut pipeline: Pipeline) -> Pipeline {
    for var in pipeline.env.iter_mut().filter(|var| var.secret) {
        var.value.clear();
    }
    pipeline
}

fn pause_limit_error() -> ApiError {
    ApiError::field(
        "pause_after_failures",
        "Use de 0 a 100 falhas seguidas (0 desliga)",
    )
}

fn pipeline_input_error(error: JsonRejection) -> ApiError {
    // O Axum inclui o caminho do campo no erro de tipo (ex.: limite negativo para u32).
    if let JsonRejection::JsonDataError(data) = &error
        && std::error::Error::source(data)
            .is_some_and(|source| source.to_string().starts_with("pause_after_failures: "))
    {
        return pause_limit_error();
    }
    error.into()
}

fn validate_pipeline(db: &Db, input: &PipelineInput, previous_env: &[EnvVar]) -> ApiResult<()> {
    if input.name.trim().is_empty() {
        return Err(ApiError::field("name", "Informe o nome do pipeline"));
    }
    if db.get_project(input.project_id)?.is_none() {
        return Err(ApiError::field("project_id", "Projeto não encontrado"));
    }
    if let Some(schedule) = &input.schedule {
        schedule::validate(schedule).map_err(|e| ApiError::field("schedule", e))?;
    }
    if let Some(url) = &input.site_url {
        validate_site_url(url).map_err(|e| ApiError::field("site_url", e))?;
    }
    // 0 remove o limite; acima de 7 dias e recusado (mesmo teto do tempo limite das acoes).
    if input.timeout_secs.is_some_and(|secs| secs > 604800) {
        return Err(ApiError::field(
            "timeout_secs",
            "Tempo limite da execução deve ser de 1 a 604800 segundos (7 dias)",
        ));
    }
    if input.pause_after_failures.is_some_and(|limit| limit > 100) {
        return Err(pause_limit_error());
    }
    let mut keys = HashSet::new();
    for (i, var) in input.env.iter().enumerate() {
        let key = &var.key;
        let error = |msg| ApiError::field(format!("env.{i}.key"), msg);
        if key.trim().is_empty() {
            if var.value.is_empty() {
                continue;
            }
            return Err(error("Informe o nome da variável".into()));
        }
        let normalized = key.to_ascii_uppercase();
        if !previous_env.iter().any(|saved| saved.key == *key) {
            let mut bytes = key.bytes();
            if !bytes
                .next()
                .is_some_and(|b| b.is_ascii_alphabetic() || b == b'_')
                || !bytes.all(|b| b.is_ascii_alphanumeric() || b == b'_')
            {
                return Err(error(
                    "Nome inválido: use letras, números e _ (sem começar com número)".into(),
                ));
            }
            if normalized.starts_with("DEPLOYER_") {
                return Err(error(
                    "DEPLOYER_ é reservado para as variáveis do deployer".into(),
                ));
            }
        }
        if !keys.insert(normalized) {
            return Err(error(format!("Variável repetida: {key}")));
        }
    }
    for (group, actions) in [
        ("actions", &input.actions),
        ("on_failure", &input.on_failure),
        ("on_success", &input.on_success),
        ("on_recovery", &input.on_recovery),
        ("on_cancel", &input.on_cancel),
        ("on_waiting", &input.on_waiting),
        ("on_suppressed", &input.on_suppressed),
    ] {
        for (i, action) in actions.iter().enumerate() {
            let error = |field, msg| ApiError::field(format!("{group}.{i}.{field}"), msg);
            if action.name.trim().is_empty() {
                return Err(error("name", "Informe o nome da ação"));
            }
            if action
                .timeout_secs
                .is_some_and(|secs| !(1..=604800).contains(&secs))
            {
                return Err(error(
                    "timeout_secs",
                    "Tempo limite deve ser de 1 a 604800 segundos (7 dias)",
                ));
            }
            if action.retries > 10 {
                return Err(error(
                    "retries",
                    "Informe um número inteiro de tentativas extras entre 0 e 10",
                ));
            }
            if action.retry_interval_secs > 3600 {
                return Err(error(
                    "retry_interval_secs",
                    "Intervalo entre tentativas deve ser de 0 a 3600 segundos",
                ));
            }
            if action.kind == ActionKind::Telegram {
                let value = |key: &str| action.params.get(key).map_or("", |v| v.trim());
                if !matches!(
                    value(TELEGRAM_PARSE_MODE),
                    "" | "markdown" | "markdown_v2" | "html"
                ) {
                    return Err(error(
                        "params.parse_mode",
                        "Formato da mensagem inválido: use markdown, markdown_v2 ou html (vazio = texto puro).",
                    ));
                }
                if !matches!(value(TELEGRAM_ATTACH_LOG), "" | "failed_step" | "run") {
                    return Err(error(
                        "params.attach_log",
                        "Anexo de log inválido: use failed_step ou run (vazio = não anexar).",
                    ));
                }
            }
            for (j, condition) in action.conditions.iter().enumerate() {
                if let Err((field, message)) = validate_condition(condition) {
                    return Err(ApiError::field(
                        format!("{group}.{i}.conditions.{j}.{field}"),
                        format!("{message} na condição {}", j + 1),
                    ));
                }
            }
        }
    }
    Ok(())
}

fn validate_condition(condition: &Condition) -> Result<(), (&'static str, &'static str)> {
    let key_empty = condition.key.trim().is_empty();
    match condition.kind {
        ConditionKind::TriggeredBy => {
            if condition.value.trim().is_empty() {
                return Err(("value", "Informe quem disparou a execução"));
            }
        }
        ConditionKind::ChangedFiles => {
            if key_empty {
                return Err(("key", "Informe os padrões de arquivos"));
            }
        }
        ConditionKind::VarIs | ConditionKind::VarIsNot | ConditionKind::VarContains => {
            if key_empty {
                return Err(("key", "Informe o nome da variável"));
            }
        }
        ConditionKind::Weekday => {
            parse_weekdays(&condition.value).map_err(|message| ("value", message))?;
        }
        ConditionKind::HourRange => {
            let start = parse_hour(&condition.key)
                .ok_or(("key", "Informe a hora inicial no formato HH:MM"))?;
            let end = parse_hour(&condition.value)
                .ok_or(("value", "Informe a hora final no formato HH:MM"))?;
            if start == end {
                return Err(("value", "A hora final precisa ser diferente da inicial"));
            }
        }
        ConditionKind::ActionStatus => {
            if key_empty {
                return Err(("key", "Informe o nome da ação"));
            }
            if !ACTION_RESULTS.contains(&condition.value.as_str()) {
                return Err(("value", "Escolha o resultado esperado da ação"));
            }
        }
    }
    Ok(())
}

/// Link do site: vazio, ou http/https com host, sem usuario/senha, sem espacos/controles e sem ${VAR}.
fn validate_site_url(url: &str) -> Result<(), String> {
    let url = url.trim();
    if url.is_empty() {
        return Ok(());
    }
    let invalid =
        || "Link do site inválido: use http:// ou https:// e o endereço do site".to_owned();
    if url.len() > 500
        || url.chars().any(|c| c.is_control() || c.is_whitespace())
        || url.contains("${")
    {
        return Err(invalid());
    }
    let parsed = reqwest::Url::parse(url).map_err(|_| invalid())?;
    if !matches!(parsed.scheme(), "http" | "https")
        || parsed.host_str().is_none_or(str::is_empty)
        || !parsed.username().is_empty()
        || parsed.password().is_some()
    {
        return Err(invalid());
    }
    Ok(())
}

#[derive(Deserialize)]
struct PipelinesQuery {
    project: Option<Id>,
}

#[derive(Deserialize)]
struct ScheduleQuery {
    expr: String,
}

#[derive(Serialize)]
struct SchedulePreview {
    next: Vec<String>,
}

async fn preview_schedule(
    Extension(_user): Extension<User>,
    query: Result<Query<ScheduleQuery>, QueryRejection>,
) -> ApiResult<Json<SchedulePreview>> {
    let Query(query) = query?;
    let mut next = Vec::new();
    if !query.expr.trim().is_empty() {
        let cron = schedule::parse(&query.expr).map_err(|e| ApiError::field("schedule", e))?;
        let mut after = chrono::Local::now();
        for _ in 0..5 {
            let Some(occurrence) = schedule::next_occurrence(&cron, after) else {
                break;
            };
            next.push(occurrence.to_rfc3339());
            after = occurrence;
        }
    }
    Ok(Json(SchedulePreview { next }))
}

async fn list_pipelines(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    query: Result<Query<PipelinesQuery>, QueryRejection>,
) -> ApiResult<Json<Vec<Pipeline>>> {
    let Query(query) = query?;
    if let Some(id) = query.project {
        visible_project(&state.db, &user, id)?;
    }
    let projects = if user.role == Role::Admin {
        None
    } else {
        Some(
            state
                .db
                .list_projects()?
                .into_iter()
                .filter(|project| can_see_project(&user, project))
                .map(|project| project.id)
                .collect::<std::collections::HashSet<_>>(),
        )
    };
    let badge_keys = if user.role == Role::Admin {
        state.db.badge_keys()?
    } else {
        Default::default()
    };
    let mut pipelines = Vec::new();
    for mut pipeline in state.db.list_pipelines(true)? {
        if query.project.is_some_and(|id| pipeline.project_id != id)
            || projects
                .as_ref()
                .is_some_and(|ids| !ids.contains(&pipeline.project_id))
        {
            continue;
        }
        let access = effective_access(&state.db, &user, &pipeline)?;
        if access == PipelineAccess::None {
            continue;
        }
        pipeline.access = Some(access);
        if access == PipelineAccess::Manage {
            pipeline.badge_key = badge_keys.get(&pipeline.id).cloned();
        }
        redact_for_viewer(&mut pipeline);
        pipelines.push(pipeline);
    }
    Ok(Json(pipelines))
}

async fn create_pipeline(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    input: Result<Json<PipelineInput>, JsonRejection>,
) -> ApiResult<(StatusCode, Json<Pipeline>)> {
    require_admin(&user)?;
    let Json(input) = input.map_err(pipeline_input_error)?;
    let _guard = write_lock()?;
    Ok((StatusCode::CREATED, Json(save_new_pipeline(&state, input)?)))
}

fn save_new_pipeline(state: &AppState, mut input: PipelineInput) -> ApiResult<Pipeline> {
    input.branch = input.branch.trim().to_owned();
    validate_pipeline(&state.db, &input, &[])?;
    normalize_env(&mut input.env, &[], EnvScope::Pipeline)?;
    validate_branch(&input, None)?;
    input.env.retain(|var| !var.key.trim().is_empty());
    for var in &mut input.env {
        var.persist_rev = 0;
        var.persisted_at = None;
    }
    let mut created = state.db.create_pipeline(&input)?;
    pipeline_changed(state, created.id);
    created.access = Some(PipelineAccess::Manage);
    with_badge_key(state, &mut created)?;
    Ok(mask_pipeline(created))
}

fn validate_branch(input: &PipelineInput, previous: Option<&Pipeline>) -> ApiResult<()> {
    if previous.is_none_or(|pipeline| input.branch != pipeline.branch) {
        super::branch::validate_spec(&input.branch)
            .map_err(|message| ApiError::field("branch", message))?;
    }
    let schedule = input
        .schedule
        .as_deref()
        .or_else(|| previous.and_then(|pipeline| pipeline.schedule.as_deref()));
    if super::branch::is_pattern(&input.branch)
        && schedule.is_some_and(|expr| !expr.trim().is_empty())
    {
        return Err(ApiError::field(
            "schedule",
            "O agendamento precisa de um branch fixo: troque o padrão do branch por um nome",
        ));
    }
    Ok(())
}

const EXPORT_FORMAT: &str = "deployer-pipeline";
const EXPORT_VERSION: u32 = 1;

#[derive(Serialize, Deserialize)]
struct IntegrationRef {
    kind: IntegrationKind,
    name: String,
}

#[derive(Serialize, Deserialize)]
struct PipelineDocument {
    format: String,
    version: u32,
    #[serde(default)]
    exported_at: String,
    pipeline: Value,
    #[serde(default)]
    integrations: BTreeMap<String, IntegrationRef>,
    #[serde(default)]
    redacted: Vec<String>,
}

#[derive(Deserialize)]
struct ImportRequest {
    project_id: Id,
    name: Option<String>,
    #[serde(default)]
    document: Value,
}

#[derive(Serialize)]
struct ImportResult {
    pipeline: Pipeline,
    warnings: Vec<String>,
}

fn action_groups(input: &mut PipelineInput) -> [(&'static str, &mut [Action]); 7] {
    [
        ("actions", &mut input.actions),
        ("on_failure", &mut input.on_failure),
        ("on_success", &mut input.on_success),
        ("on_recovery", &mut input.on_recovery),
        ("on_cancel", &mut input.on_cancel),
        ("on_waiting", &mut input.on_waiting),
        ("on_suppressed", &mut input.on_suppressed),
    ]
}

fn contains_sensitive_name(name: &str, include_signature: bool) -> bool {
    let name = name.to_ascii_lowercase();
    ["token", "secret", "key", "password", "auth"]
        .iter()
        .any(|needle| name.contains(needle))
        || (include_signature && (name.contains("signature") || name.contains("sig")))
}

fn redact_webhook_url(url: &mut String) -> bool {
    let Ok(mut parsed) = reqwest::Url::parse(url) else {
        return false;
    };
    let mut changed = false;
    if !parsed.username().is_empty() {
        let _ = parsed.set_username("");
        changed = true;
    }
    if parsed.password().is_some() {
        let _ = parsed.set_password(None);
        changed = true;
    }
    let query = parsed
        .query_pairs()
        .map(|(name, value)| {
            let redact = contains_sensitive_name(&name, true) && !value.is_empty();
            changed |= redact;
            (
                name.into_owned(),
                if redact {
                    String::new()
                } else {
                    value.into_owned()
                },
            )
        })
        .collect::<Vec<_>>();
    if changed {
        if parsed.query().is_some() {
            parsed.set_query(None);
            parsed
                .query_pairs_mut()
                .extend_pairs(query.iter().map(|(name, value)| (name, value)));
        }
        *url = parsed.into();
    }
    changed
}

fn redact_webhook_headers(
    headers: &mut String,
    group: &str,
    index: usize,
    redacted: &mut Vec<String>,
) {
    let mut sanitized = String::with_capacity(headers.len());
    for line in headers.split_inclusive('\n') {
        let (content, ending) = line
            .strip_suffix('\n')
            .map_or((line, ""), |content| (content, "\n"));
        let (content, carriage_return) = content
            .strip_suffix('\r')
            .map_or((content, ""), |content| (content, "\r"));
        if let Some((name, value)) = content.split_once(':') {
            let header_name = name.trim();
            let sensitive = header_name.eq_ignore_ascii_case("authorization")
                || header_name.eq_ignore_ascii_case("proxy-authorization")
                || header_name.eq_ignore_ascii_case("cookie")
                || contains_sensitive_name(header_name, false);
            if sensitive && !value.trim().is_empty() {
                redacted.push(format!("{group}.{index}.params.headers:{header_name}"));
                sanitized.push_str(name);
                sanitized.push_str(": ");
            } else {
                sanitized.push_str(content);
            }
        } else {
            sanitized.push_str(content);
        }
        sanitized.push_str(carriage_return);
        sanitized.push_str(ending);
    }
    *headers = sanitized;
}

fn redact_action_secrets(
    group: &str,
    index: usize,
    action: &mut Action,
    redacted: &mut Vec<String>,
) {
    if action
        .token
        .as_deref()
        .is_some_and(|token| !token.is_empty())
    {
        action.token = Some(String::new());
        redacted.push(format!("{group}.{index}.token"));
    }

    match action.kind {
        ActionKind::Teams | ActionKind::Discord | ActionKind::Slack | ActionKind::Telegram => {
            if action.url.as_deref().is_some_and(|url| !url.is_empty()) {
                action.url = Some(String::new());
                redacted.push(format!("{group}.{index}.url"));
            }
        }
        ActionKind::Webhook => {
            if let Some(url) = action.url.as_mut()
                && redact_webhook_url(url)
            {
                redacted.push(format!("{group}.{index}.url"));
            }
            if let Some(headers) = action.params.get_mut("headers") {
                redact_webhook_headers(headers, group, index, redacted);
            }
        }
        _ => {}
    }
}

fn action_group_label(group: &str) -> &'static str {
    match group {
        "actions" => "Ações",
        "on_failure" => "Em caso de falha",
        "on_success" => "Em caso de sucesso",
        "on_recovery" => "Ao voltar ao normal",
        "on_cancel" => "Ao cancelar",
        "on_waiting" => "Aguardando aprovação",
        "on_suppressed" => "Ao ignorar erro",
        _ => "grupo desconhecido",
    }
}

fn redaction_warning(path: &str, input: &PipelineInput) -> String {
    let mut parts = path.splitn(3, '.');
    let group = parts.next().unwrap_or_default();
    let index = parts.next().and_then(|index| index.parse::<usize>().ok());
    let field = parts.next().unwrap_or_default();
    let action_name = index
        .and_then(|index| {
            let actions = match group {
                "actions" => &input.actions,
                "on_failure" => &input.on_failure,
                "on_success" => &input.on_success,
                "on_recovery" => &input.on_recovery,
                "on_cancel" => &input.on_cancel,
                "on_waiting" => &input.on_waiting,
                "on_suppressed" => &input.on_suppressed,
                _ => return None,
            };
            actions.get(index).map(|action| action.name.as_str())
        })
        .unwrap_or("ação");
    let group_label = action_group_label(group);
    if field == "token" {
        format!("Preencha o token da ação \"{action_name}\" (grupo {group_label}).")
    } else if field == "url" {
        format!("Preencha a URL da ação \"{action_name}\" (grupo {group_label}).")
    } else if let Some(header) = field.strip_prefix("params.headers:") {
        format!(
            "Preencha o cabeçalho \"{header}\" da ação \"{action_name}\" (grupo {group_label})."
        )
    } else {
        format!("Revise o valor redigido da ação \"{action_name}\" (grupo {group_label}).")
    }
}

/// Destinos de envio do pipeline (SFTP e Copiar arquivos rastreados), o mais recente primeiro.
async fn list_targets(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    id: Result<Path<Id>, PathRejection>,
) -> ApiResult<Json<Vec<DeployTarget>>> {
    let Path(id) = id?;
    pipeline(&state.db, &user, id, true)?;
    Ok(Json(state.db.list_targets(id)?))
}

/// "Enviar tudo na proxima": esquece o que foi enviado para o destino.
async fn forget_target(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    ids: Result<Path<(Id, Id)>, PathRejection>,
) -> ApiResult<StatusCode> {
    let Path((id, target)) = ids?;
    let _guard = write_lock()?;
    pipeline(&state.db, &user, id, true)?;
    require_admin(&user)?;
    if !state.db.forget_target(id, target)? {
        return Err(ApiError::not_found("Destino não encontrado"));
    }
    Ok(StatusCode::NO_CONTENT)
}

async fn export_pipeline(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    id: Result<Path<Id>, PathRejection>,
) -> ApiResult<impl IntoResponse> {
    let Path(id) = id?;
    let _guard = write_lock()?;
    let source = pipeline(&state.db, &user, id, true)?;
    require_admin(&user)?;
    let slug = source
        .name
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join("-")
        .to_ascii_lowercase();
    let slug = if slug.is_empty() {
        id.to_string()
    } else {
        slug
    };
    let disposition =
        HeaderValue::from_str(&format!("attachment; filename=\"pipeline-{slug}.json\""))
            .map_err(anyhow::Error::from)?;
    let mut input = PipelineInput {
        project_id: source.project_id,
        name: source.name,
        branch: source.branch,
        trigger: source.trigger,
        workdir: source.workdir,
        env: source.env,
        actions: source.actions,
        on_failure: source.on_failure,
        on_success: source.on_success,
        on_recovery: source.on_recovery,
        on_cancel: source.on_cancel,
        on_waiting: source.on_waiting,
        on_suppressed: source.on_suppressed,
        site_url: source.site_url,
        disabled: Some(source.disabled),
        require_comment: Some(source.require_comment),
        skip_queued: Some(source.skip_queued),
        schedule: source.schedule,
        timeout_secs: source.timeout_secs,
        pause_after_failures: Some(source.pause_after_failures),
    };
    for var in &mut input.env {
        var.persist_rev = 0;
        var.persisted_at = None;
    }
    let mut integrations = BTreeMap::new();
    let mut redacted = Vec::new();
    for (group, actions) in action_groups(&mut input) {
        for (i, action) in actions.iter_mut().enumerate() {
            redact_action_secrets(group, i, action, &mut redacted);
            if let Some(id) = action.integration_id
                && let Some(integration) = state.db.get_integration(id)?
            {
                integrations.insert(
                    format!("{group}.{i}"),
                    IntegrationRef {
                        kind: integration.kind,
                        name: integration.name,
                    },
                );
            }
        }
    }
    let mut data = serde_json::to_value(input).map_err(anyhow::Error::from)?;
    if let Some(fields) = data.as_object_mut() {
        fields.remove("project_id");
    }
    Ok((
        [(CONTENT_DISPOSITION, disposition)],
        Json(PipelineDocument {
            format: EXPORT_FORMAT.into(),
            version: EXPORT_VERSION,
            exported_at: chrono::Utc::now().to_rfc3339(),
            pipeline: data,
            integrations,
            redacted,
        }),
    ))
}

async fn import_pipeline(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    request: Result<Json<ImportRequest>, JsonRejection>,
) -> ApiResult<(StatusCode, Json<ImportResult>)> {
    require_admin(&user)?;
    let Json(request) =
        request.map_err(|_| ApiError::field("document", "JSON de importação inválido"))?;
    let invalid = |_| ApiError::field("document", "Documento de pipeline inválido");
    let document: PipelineDocument = serde_json::from_value(request.document).map_err(invalid)?;
    if document.format != EXPORT_FORMAT || document.version != EXPORT_VERSION {
        return Err(ApiError::field(
            "document",
            "Formato ou versão de pipeline incompatível",
        ));
    }
    let redacted = document.redacted;
    let mut data = document.pipeline;
    let fields = data
        .as_object_mut()
        .ok_or_else(|| ApiError::field("document", "Documento de pipeline inválido"))?;
    fields.insert("project_id".into(), Value::from(request.project_id));
    if let Some(name) = request.name {
        fields.insert("name".into(), Value::from(name));
    }
    let mut input: PipelineInput = serde_json::from_value(data).map_err(invalid)?;
    let automatic = input.trigger == TriggerMode::OnPush
        || input
            .schedule
            .as_deref()
            .is_some_and(|expr| !expr.trim().is_empty());
    if automatic {
        input.disabled = Some(true);
    }
    let mut warnings = Vec::new();
    if automatic {
        warnings.push("Pipeline importado desligado por ter disparo automático. Revise a configuração antes de ligá-lo.".into());
    }
    for var in &input.env {
        if var.secret && var.value.is_empty() && !var.key.trim().is_empty() {
            warnings.push(format!("Preencha o valor da variável secreta {}", var.key));
        }
    }
    warnings.extend(redacted.iter().map(|path| redaction_warning(path, &input)));

    let _guard = write_lock()?;
    let available = state.db.list_integrations()?;
    for (group, actions) in action_groups(&mut input) {
        for (i, action) in actions.iter_mut().enumerate() {
            let path = format!("{group}.{i}");
            let reference = document.integrations.get(&path);
            // IDs da origem podem apontar para outra integração no servidor de destino.
            let source_id = action.integration_id.take();
            if let Some(reference) = reference {
                action.integration_id = available
                    .iter()
                    .filter(|item| {
                        item.kind == reference.kind
                            && action.kind.integration_kind() == Some(item.kind)
                            && item.name == reference.name
                            && (item.project_id.is_none()
                                || item.project_id == Some(request.project_id))
                    })
                    .max_by_key(|item| item.project_id.is_some())
                    .map(|item| item.id);
                if action.integration_id.is_none() {
                    warnings.push(format!(
                        "Integração {} ({}) indisponível para a ação {}.",
                        reference.name,
                        reference.kind.as_str(),
                        action.name
                    ));
                }
            } else if let Some(id) = source_id {
                warnings.push(format!(
                    "Integração {id} sem referência para a ação {}.",
                    action.name
                ));
            }
        }
    }
    let pipeline = save_new_pipeline(&state, input)?;
    Ok((
        StatusCode::CREATED,
        Json(ImportResult { pipeline, warnings }),
    ))
}

async fn get_pipeline(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    id: Result<Path<Id>, PathRejection>,
) -> ApiResult<Json<Pipeline>> {
    let Path(id) = id?;
    let mut found = pipeline(&state.db, &user, id, true)?;
    with_badge_key(&state, &mut found)?;
    Ok(Json(found))
}

async fn regenerate_badge_key(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    id: Result<Path<Id>, PathRejection>,
) -> ApiResult<Json<Value>> {
    let Path(id) = id?;
    let _guard = write_lock()?;
    pipeline(&state.db, &user, id, true)?;
    require_admin(&user)?;
    let key = state
        .db
        .regenerate_badge_key(id)?
        .ok_or_else(|| ApiError::not_found("Pipeline não encontrado"))?;
    pipeline_changed(&state, id);
    Ok(Json(serde_json::json!({ "badge_key": key })))
}

async fn update_pipeline(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    id: Result<Path<Id>, PathRejection>,
    input: Result<Json<PipelineInput>, JsonRejection>,
) -> ApiResult<Json<Pipeline>> {
    let Path(id) = id?;
    let _guard = write_lock()?;
    let previous = pipeline(&state.db, &user, id, true)?;
    require_admin(&user)?;
    let Json(mut input) = input.map_err(pipeline_input_error)?;
    input.branch = input.branch.trim().to_owned();
    validate_pipeline(&state.db, &input, &previous.env)?;
    let saved_env = state
        .db
        .get_pipeline(id, false)?
        .map_or_else(Vec::new, |p| p.env);
    normalize_env(&mut input.env, &saved_env, EnvScope::Pipeline)?;
    validate_branch(&input, Some(&previous))?;
    input.env.retain(|var| !var.key.trim().is_empty());
    let mut updated = state
        .db
        .update_pipeline(id, &input)?
        .ok_or_else(|| ApiError::not_found("Pipeline não encontrado"))?;
    pipeline_changed(&state, id);
    updated.access = Some(PipelineAccess::Manage);
    with_badge_key(&state, &mut updated)?;
    Ok(Json(mask_pipeline(updated)))
}

async fn resume_pipeline(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    id: Result<Path<Id>, PathRejection>,
) -> ApiResult<Json<Pipeline>> {
    let Path(id) = id?;
    let _guard = write_lock()?;
    pipeline(&state.db, &user, id, true)?;
    require_admin(&user)?;
    if !state.db.resume_pipeline(id)? {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "O disparo automático deste pipeline não está pausado".into(),
        ));
    }
    pipeline_changed(&state, id);
    let mut resumed = state
        .db
        .get_pipeline(id, true)?
        .ok_or_else(|| ApiError::not_found("Pipeline não encontrado"))?;
    resumed.access = Some(PipelineAccess::Manage);
    with_badge_key(&state, &mut resumed)?;
    Ok(Json(mask_pipeline(resumed)))
}

async fn delete_pipeline(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    id: Result<Path<Id>, PathRejection>,
) -> ApiResult<StatusCode> {
    let Path(id) = id?;
    let _guard = write_lock()?;
    pipeline(&state.db, &user, id, true)?;
    require_admin(&user)?;
    let mut conn = state.db.lock()?;
    let tx = conn
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .map_err(anyhow::Error::from)?;
    let active: bool = tx
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM runs WHERE pipeline_id = ?1
                       AND status IN ('queued', 'running', 'waiting'))",
            [id],
            |row| row.get(0),
        )
        .map_err(anyhow::Error::from)?;
    if active {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "Há execução em andamento neste pipeline: cancele antes de excluir".into(),
        ));
    }
    // As chaves estrangeiras removem o historico, os passos e os logs.
    tx.execute(
        "DELETE FROM pipeline_permissions WHERE pipeline_id = ?1",
        [id],
    )
    .map_err(anyhow::Error::from)?;
    if tx
        .execute("DELETE FROM pipelines WHERE id = ?1", [id])
        .map_err(anyhow::Error::from)?
        == 0
    {
        return Err(ApiError::not_found("Pipeline não encontrado"));
    }
    tx.commit().map_err(anyhow::Error::from)?;
    drop(conn);
    pipeline_changed(&state, id);
    Ok(StatusCode::NO_CONTENT)
}

/// Comentario da execucao (DEPLOYER_RUN_COMMENT e log): CRLF vira LF; `\r` solto, escapes ANSI e os demais
/// caracteres de controle sao recusados (quebra de linha e tabulacao continuam).
fn run_comment_text(comment: Option<&str>) -> ApiResult<Option<String>> {
    let Some(comment) = comment else {
        return Ok(None);
    };
    let comment = comment.replace("\r\n", "\n");
    if comment
        .chars()
        .any(|c| c.is_control() && !matches!(c, '\n' | '\t'))
    {
        return Err(ApiError::field(
            "comment",
            "Comentário com caractere inválido",
        ));
    }
    Ok(Some(comment))
}

/// Valida comentario e variaveis de Executar com opcoes (e de Rodar de novo). Quem gerencia o pipeline
/// (`pipeline.access` = Manage) troca qualquer variavel de texto nao secreta do pipeline; os demais so as marcadas
/// como "Pode ser alterada ao executar" (`EnvVar::editable`). Sem `access`, vale a regra do membro.
pub(crate) fn validate_run_input(
    pipeline: &Pipeline,
    input: &RunInput,
    require_comment: bool,
) -> ApiResult<(Option<String>, Vec<RunVar>)> {
    let manage = pipeline.access == Some(PipelineAccess::Manage);
    let comment = run_comment_text(input.comment.as_deref())?;
    let comment = comment.as_deref().map(str::trim).filter(|s| !s.is_empty());
    if require_comment && comment.is_none() {
        return Err(ApiError::field("comment", "Comentário obrigatório"));
    }
    if comment.is_some_and(|s| s.chars().count() > 500) {
        return Err(ApiError::field(
            "comment",
            "O comentário deve ter no máximo 500 caracteres",
        ));
    }
    if input.vars.len() > 20 {
        return Err(ApiError::field("vars", "Informe no máximo 20 variáveis"));
    }
    let mut vars: Vec<RunVar> = Vec::with_capacity(input.vars.len());
    for (i, var) in input.vars.iter().enumerate() {
        let key_error = |msg| ApiError::field(format!("vars.{i}.key"), msg);
        if var.key.to_ascii_uppercase().starts_with("DEPLOYER_") {
            return Err(key_error(format!("Variável reservada: {}", var.key)));
        }
        let Some(configured) = pipeline
            .env
            .iter()
            .rev()
            .find(|v| v.key.eq_ignore_ascii_case(&var.key))
        else {
            return Err(key_error(format!(
                "Variável inexistente no pipeline: {}",
                var.key
            )));
        };
        if !configured.kind.is_text() {
            return Err(key_error(format!(
                "Variável do tipo arquivo não pode ser trocada na execução: {}",
                configured.key
            )));
        }
        if pipeline
            .env
            .iter()
            .any(|v| v.secret && v.key.eq_ignore_ascii_case(&var.key))
        {
            return Err(key_error(format!("Variável secreta: {}", configured.key)));
        }
        if !manage && !configured.editable {
            return Err(key_error(format!(
                "Variável não pode ser alterada ao executar: {}",
                configured.key
            )));
        }
        if vars.iter().any(|v| v.key == configured.key) {
            return Err(key_error(format!("Variável repetida: {}", configured.key)));
        }
        if var.value.len() > 4096 || var.value.chars().any(|c| c.is_control() && c != '\t') {
            return Err(ApiError::field(
                format!("vars.{i}.value"),
                format!("Valor inválido para a variável {}", configured.key),
            ));
        }
        vars.push(RunVar {
            key: configured.key.clone(),
            value: var.value.clone(),
        });
    }
    Ok((comment.map(str::to_owned), vars))
}

/// Resolve o branch real de uma execucao manual.
pub(crate) fn resolve_run_branch(
    pipeline: &Pipeline,
    requested: Option<&str>,
) -> ApiResult<String> {
    let spec = pipeline.branch.trim();
    let requested = requested.map(str::trim).filter(|name| !name.is_empty());
    if !pipeline.has_branch_pattern() {
        if requested.is_some_and(|name| name != spec) {
            return Err(ApiError::field(
                "branch",
                format!("Este pipeline roda só o branch {spec}"),
            ));
        }
        if !spec.is_empty() {
            super::branch::validate_name(spec)
                .map_err(|message| ApiError::field("branch", message))?;
        }
        return Ok(spec.to_owned());
    }
    let name = requested.ok_or_else(|| {
        ApiError::field(
            "branch",
            format!("Informe o branch desta execução (o pipeline aceita {spec})"),
        )
    })?;
    super::branch::validate_name(name).map_err(|message| ApiError::field("branch", message))?;
    if !pipeline.branch_matches(name) {
        return Err(ApiError::field(
            "branch",
            format!("O branch {name} não casa com {spec}"),
        ));
    }
    Ok(name.to_owned())
}

/// Reusa o branch do run original se ainda casar; pipeline exato usa o branch atual.
/// O branch vale de novo a regra de nome seguro (runs antigos podem ter gravado qualquer coisa).
pub(crate) fn retry_branch(pipeline: &Pipeline, original: Option<&str>) -> ApiResult<String> {
    if let Some(name) = original.filter(|name| pipeline.branch_matches(name)) {
        if super::branch::validate_name(name).is_err() {
            return Err(ApiError::new(
                StatusCode::CONFLICT,
                "O branch da execução original tem caracteres não permitidos. Use Executar com opções."
                    .into(),
            ));
        }
        return Ok(name.to_owned());
    }
    let spec = pipeline.branch.trim();
    if !pipeline.has_branch_pattern() {
        if !spec.is_empty() {
            super::branch::validate_name(spec)
                .map_err(|message| ApiError::field("branch", message))?;
        }
        return Ok(spec.to_owned());
    }
    let message = match original {
        Some(name) => format!(
            "O branch {name} da execução original não casa mais com {spec}. Use Executar com opções."
        ),
        None => "A execução original não tem branch registrado. Use Executar com opções.".into(),
    };
    Err(ApiError::new(StatusCode::CONFLICT, message))
}

async fn run_pipeline(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    id: Result<Path<Id>, PathRejection>,
    body: Bytes,
) -> ApiResult<(StatusCode, Json<Run>)> {
    let Path(id) = id?;
    let pipeline = pipeline(&state.db, &user, id, false)?;
    if pipeline.access == Some(PipelineAccess::View) {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "Você só pode visualizar este pipeline".into(),
        ));
    }
    if pipeline.disabled {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "Pipeline desligado".into(),
        ));
    }
    let input = if body.iter().all(u8::is_ascii_whitespace) {
        RunInput::default()
    } else {
        serde_json::from_slice(&body).map_err(|_| ApiError::bad_request("JSON inválido"))?
    };
    let (comment, vars) = validate_run_input(&pipeline, &input, pipeline.require_comment)?;
    let branch = resolve_run_branch(&pipeline, input.branch.as_deref())?;
    let run = state
        .runner
        .start(
            pipeline,
            TriggerInfo {
                trigger: "manual".into(),
                triggered_by: Some(user.name),
                commit: None,
                commit_message: None,
                branch: Some(branch),
                comment,
                vars,
            },
        )
        .await?;
    Ok((StatusCode::ACCEPTED, Json(run)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::infra::db::test_support::{action, pipeline_input, project_input, test_db};
    use crate::infra::events::Events;

    #[test]
    fn resolve_run_branch_exato_e_padrao() {
        let db = test_db();
        let mut pipeline = db.create_pipeline(&pipeline_input("Loja")).unwrap();
        pipeline.branch = " develop ".into();
        for requested in [None, Some(" "), Some(" develop ")] {
            assert_eq!(resolve_run_branch(&pipeline, requested).unwrap(), "develop");
        }
        let error = resolve_run_branch(&pipeline, Some("main")).unwrap_err();
        assert_eq!(error.0, StatusCode::BAD_REQUEST);
        assert_eq!(error.1, "Este pipeline roda só o branch develop");
        assert_eq!(error.2.as_deref(), Some("branch"));
        pipeline.branch.clear();
        assert_eq!(resolve_run_branch(&pipeline, None).unwrap(), "");

        for invalid in ["a//b".to_owned(), "x".repeat(256)] {
            pipeline.branch = invalid.clone();
            let error = resolve_run_branch(&pipeline, None).unwrap_err();
            assert_eq!(error.0, StatusCode::BAD_REQUEST);
            assert_eq!(error.1, format!("Nome de branch inválido: \"{invalid}\""));
            assert_eq!(error.2.as_deref(), Some("branch"));
        }

        pipeline.branch = "release/*".into();
        for (requested, message) in [
            (
                None,
                "Informe o branch desta execução (o pipeline aceita release/*)",
            ),
            (
                Some(" "),
                "Informe o branch desta execução (o pipeline aceita release/*)",
            ),
            (Some("release/*"), "Nome de branch inválido: \"release/*\""),
            (Some("main"), "O branch main não casa com release/*"),
        ] {
            let error = resolve_run_branch(&pipeline, requested).unwrap_err();
            assert_eq!(error.0, StatusCode::BAD_REQUEST);
            assert_eq!(error.1, message);
            assert_eq!(error.2.as_deref(), Some("branch"));
        }
        assert_eq!(
            resolve_run_branch(&pipeline, Some(" release/1.2 ")).unwrap(),
            "release/1.2"
        );
    }

    #[test]
    fn retry_branch_mantem_ou_recusa() {
        let db = test_db();
        let mut pipeline = db.create_pipeline(&pipeline_input("Loja")).unwrap();
        pipeline.branch = "release/*".into();
        assert_eq!(
            retry_branch(&pipeline, Some("release/1")).unwrap(),
            "release/1"
        );
        for (original, message) in [
            (
                Some("main"),
                "O branch main da execução original não casa mais com release/*. Use Executar com opções.",
            ),
            (
                None,
                "A execução original não tem branch registrado. Use Executar com opções.",
            ),
        ] {
            let error = retry_branch(&pipeline, original).unwrap_err();
            assert_eq!(error.0, StatusCode::CONFLICT);
            assert_eq!(error.1, message);
        }
        pipeline.branch = " main ".into();
        for original in [None, Some("release/1"), Some("main")] {
            assert_eq!(retry_branch(&pipeline, original).unwrap(), "main");
        }
    }

    #[test]
    fn valida_branch_e_agendamento() {
        let db = test_db();
        let mut input = pipeline_input("Loja");
        input.schedule = Some("0 3 * * *".into());
        let pipeline = db.create_pipeline(&input).unwrap();
        input.branch = "release/*".into();
        let error = validate_branch(&input, None).unwrap_err();
        assert_eq!(error.2.as_deref(), Some("schedule"));
        input.schedule = None;
        let error = validate_branch(&input, Some(&pipeline)).unwrap_err();
        assert_eq!(error.2.as_deref(), Some("schedule"));
        input.schedule = Some(String::new());
        assert!(validate_branch(&input, Some(&pipeline)).is_ok());

        input.branch = "a//b".into();
        db.lock()
            .unwrap()
            .execute(
                "UPDATE pipelines SET branch = ?1 WHERE id = ?2",
                (&input.branch, pipeline.id),
            )
            .unwrap();
        let previous = db.get_pipeline(pipeline.id, true).unwrap().unwrap();
        assert!(validate_branch(&input, Some(&previous)).is_ok());
        assert_eq!(
            validate_branch(&input, None).unwrap_err().2.as_deref(),
            Some("branch")
        );
    }
    use crate::pipelines::{Condition, EnvVar};
    use crate::runs::{Status, runner::Runner};

    fn assert_field<T>(result: ApiResult<T>, field: &str, message: &str) {
        let ApiError(status, actual, path) = result.err().expect("erro de validação");
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(path.as_deref(), Some(field));
        assert_eq!(actual, message);
    }

    fn fixture() -> (Db, PipelineInput) {
        let db = test_db();
        let project = db
            .create_project(&project_input("Projeto", vec![]))
            .unwrap();
        let mut input = pipeline_input("Deploy");
        input.project_id = project.id;
        (db, input)
    }

    fn env(key: &str, value: &str) -> EnvVar {
        EnvVar {
            key: key.into(),
            value: value.into(),
            secret: false,
            ..Default::default()
        }
    }

    #[test]
    fn valida_pause_after_failures() {
        let (db, mut input) = fixture();
        input.pause_after_failures = Some(101);
        assert_field(
            validate_pipeline(&db, &input, &[]),
            "pause_after_failures",
            "Use de 0 a 100 falhas seguidas (0 desliga)",
        );
        for limit in [0, 100] {
            input.pause_after_failures = Some(limit);
            assert!(validate_pipeline(&db, &input, &[]).is_ok());
        }
    }

    #[test]
    fn valida_campos_do_pipeline() {
        let (db, mut input) = fixture();
        input.name = " ".into();
        assert_field(
            validate_pipeline(&db, &input, &[]),
            "name",
            "Informe o nome do pipeline",
        );
        input.name = "Deploy".into();
        let project_id = input.project_id;
        input.project_id = -1;
        assert_field(
            validate_pipeline(&db, &input, &[]),
            "project_id",
            "Projeto não encontrado",
        );
        input.project_id = project_id;
        input.schedule = Some("0 25 * * *".into());
        assert_field(
            validate_pipeline(&db, &input, &[]),
            "schedule",
            &schedule::parse("0 25 * * *").unwrap_err(),
        );
        input.schedule = Some("0 3 * * *".into());
        for url in [
            "ftp://example.org",
            "https://user@example.org",
            "https://example.org/${VAR}",
        ] {
            input.site_url = Some(url.into());
            assert_field(
                validate_pipeline(&db, &input, &[]),
                "site_url",
                "Link do site inválido: use http:// ou https:// e o endereço do site",
            );
        }
        input.site_url = Some("https://example.org".into());
        input.env.push(env(" ", ""));
        assert!(validate_pipeline(&db, &input, &[]).is_ok());
        for (key, message) in [
            (" ", "Informe o nome da variável"),
            (
                "9X",
                "Nome inválido: use letras, números e _ (sem começar com número)",
            ),
            (
                "Á",
                "Nome inválido: use letras, números e _ (sem começar com número)",
            ),
            (
                "deployer_x",
                "DEPLOYER_ é reservado para as variáveis do deployer",
            ),
            ("plain", "Variável repetida: plain"),
        ] {
            input.env[1] = env(key, "2");
            assert_field(validate_pipeline(&db, &input, &[]), "env.1.key", message);
        }
        input.env[1] = env("_VAR_2", "2");
        assert!(validate_pipeline(&db, &input, &[]).is_ok());
    }

    #[test]
    fn valida_tempo_limite_do_pipeline() {
        let (db, mut input) = fixture();
        input.timeout_secs = Some(604801);
        assert_field(
            validate_pipeline(&db, &input, &[]),
            "timeout_secs",
            "Tempo limite da execução deve ser de 1 a 604800 segundos (7 dias)",
        );
        for secs in [Some(0), Some(1), Some(604800), None] {
            input.timeout_secs = secs;
            assert!(validate_pipeline(&db, &input, &[]).is_ok(), "{secs:?}");
        }
    }

    #[test]
    fn valida_parametros_do_telegram() {
        let (db, mut input) = fixture();
        let telegram = |key: &str, value: &str, kind: ActionKind| Action {
            name: "Avisar".into(),
            kind,
            params: BTreeMap::from([(key.to_owned(), value.to_owned())]),
            ..Action::default()
        };
        input.on_failure = vec![telegram("parse_mode", "xml", ActionKind::Telegram)];
        assert_field(
            validate_pipeline(&db, &input, &[]),
            "on_failure.0.params.parse_mode",
            "Formato da mensagem inválido: use markdown, markdown_v2 ou html (vazio = texto puro).",
        );
        input.on_failure[0] = telegram("attach_log", "tudo", ActionKind::Telegram);
        assert_field(
            validate_pipeline(&db, &input, &[]),
            "on_failure.0.params.attach_log",
            "Anexo de log inválido: use failed_step ou run (vazio = não anexar).",
        );
        for (key, value) in [
            ("parse_mode", ""),
            ("parse_mode", "markdown"),
            ("parse_mode", "markdown_v2"),
            ("parse_mode", "html"),
            ("attach_log", ""),
            ("attach_log", "failed_step"),
            ("attach_log", "run"),
        ] {
            input.on_failure[0] = telegram(key, value, ActionKind::Telegram);
            assert!(validate_pipeline(&db, &input, &[]).is_ok());
        }
        // Em outro tipo de acao as chaves sao ignoradas.
        input.on_failure[0] = telegram("parse_mode", "xml", ActionKind::Shell);
        assert!(validate_pipeline(&db, &input, &[]).is_ok());
        input.on_failure[0] = telegram("attach_log", "tudo", ActionKind::Shell);
        assert!(validate_pipeline(&db, &input, &[]).is_ok());
    }

    #[test]
    fn pipeline_input_antigo_sem_on_waiting_e_compativel() {
        let input: PipelineInput = serde_json::from_value(serde_json::json!({
            "project_id": 1,
            "name": "Antigo",
            "branch": "main",
            "trigger": "manual",
            "workdir": ".",
            "actions": []
        }))
        .unwrap();
        assert!(input.on_waiting.is_empty());
        assert!(input.on_suppressed.is_empty());
        assert_eq!(input.timeout_secs, None);
    }

    #[test]
    fn valida_acoes_de_todos_os_grupos() {
        let (db, input) = fixture();
        for group in [
            "actions",
            "on_failure",
            "on_success",
            "on_recovery",
            "on_cancel",
            "on_waiting",
            "on_suppressed",
        ] {
            let mut input = input.clone();
            let check = |input: &PipelineInput, field: &str, msg: &str| {
                assert_field(
                    validate_pipeline(&db, input, &[]),
                    &format!("{group}.1.{field}"),
                    msg,
                )
            };
            let set_action = |input: &mut PipelineInput, second| {
                let actions = match group {
                    "actions" => &mut input.actions,
                    "on_failure" => &mut input.on_failure,
                    "on_success" => &mut input.on_success,
                    "on_recovery" => &mut input.on_recovery,
                    "on_cancel" => &mut input.on_cancel,
                    "on_waiting" => &mut input.on_waiting,
                    "on_suppressed" => &mut input.on_suppressed,
                    _ => unreachable!(),
                };
                *actions = vec![action("primeira"), second];
            };
            set_action(&mut input, action(" "));
            check(&input, "name", "Informe o nome da ação");
            let mut second = action("segunda");
            for timeout in [0, 604801] {
                second.timeout_secs = Some(timeout);
                set_action(&mut input, second.clone());
                check(
                    &input,
                    "timeout_secs",
                    "Tempo limite deve ser de 1 a 604800 segundos (7 dias)",
                );
            }
            second.timeout_secs = Some(604800);
            second.retries = 11;
            set_action(&mut input, second.clone());
            check(
                &input,
                "retries",
                "Informe um número inteiro de tentativas extras entre 0 e 10",
            );
            second.retries = 10;
            second.retry_interval_secs = 3601;
            set_action(&mut input, second.clone());
            check(
                &input,
                "retry_interval_secs",
                "Intervalo entre tentativas deve ser de 0 a 3600 segundos",
            );
            second.retry_interval_secs = 3600;
            second.conditions.push(Condition {
                kind: ConditionKind::TriggeredBy,
                key: "".into(),
                value: "Operador".into(),
            });
            set_action(&mut input, second.clone());
            assert!(validate_pipeline(&db, &input, &[]).is_ok());
            for (kind, field, message) in [
                (
                    ConditionKind::ChangedFiles,
                    "key",
                    "Informe os padrões de arquivos na condição 2",
                ),
                (
                    ConditionKind::VarIs,
                    "key",
                    "Informe o nome da variável na condição 2",
                ),
                (
                    ConditionKind::VarIsNot,
                    "key",
                    "Informe o nome da variável na condição 2",
                ),
                (
                    ConditionKind::VarContains,
                    "key",
                    "Informe o nome da variável na condição 2",
                ),
                (
                    ConditionKind::TriggeredBy,
                    "value",
                    "Informe quem disparou a execução na condição 2",
                ),
            ] {
                let mut invalid = second.clone();
                invalid.conditions.push(Condition {
                    kind,
                    key: " ".into(),
                    value: " ".into(),
                });
                set_action(&mut input, invalid);
                check(&input, &format!("conditions.1.{field}"), message);
            }
        }
    }

    #[test]
    fn valida_condicoes_novas() {
        let (db, mut input) = fixture();
        use ConditionKind::{ActionStatus, HourRange, Weekday};
        for (kind, key, value, field, message) in [
            (
                Weekday,
                "",
                " , ",
                "value",
                "Escolha pelo menos um dia da semana",
            ),
            (
                Weekday,
                "",
                "7",
                "value",
                "Dia da semana inválido: use 0 (domingo) a 6 (sábado)",
            ),
            (
                HourRange,
                "24:00",
                "06:00",
                "key",
                "Informe a hora inicial no formato HH:MM",
            ),
            (
                HourRange,
                "22:00",
                "06:60",
                "value",
                "Informe a hora final no formato HH:MM",
            ),
            (
                HourRange,
                "8:00",
                "08:00",
                "value",
                "A hora final precisa ser diferente da inicial",
            ),
            (ActionStatus, " ", "failed", "key", "Informe o nome da ação"),
            (
                ActionStatus,
                "Publicar",
                "unknown",
                "value",
                "Escolha o resultado esperado da ação",
            ),
        ] {
            input.actions = vec![Action {
                conditions: vec![Condition {
                    kind,
                    key: key.into(),
                    value: value.into(),
                }],
                ..action("Loja")
            }];
            assert_field(
                validate_pipeline(&db, &input, &[]),
                &format!("actions.0.conditions.0.{field}"),
                &format!("{message} na condição 1"),
            );
        }
        input.actions[0].conditions = [
            (Weekday, "", "1,5"),
            (HourRange, "22:00", "06:00"),
            (ActionStatus, "Publicar", "suppressed"),
        ]
        .into_iter()
        .map(|(kind, key, value)| Condition {
            kind,
            key: key.into(),
            value: value.into(),
        })
        .collect();
        assert!(validate_pipeline(&db, &input, &[]).is_ok());
    }

    #[test]
    fn valida_comentario_e_vars_do_run() {
        let (db, mut input) = fixture();
        input.env.push(EnvVar {
            secret: true,
            ..env("SECRET", "s")
        });
        let mut pipeline = db.create_pipeline(&input).unwrap();
        pipeline.access = Some(PipelineAccess::Manage);
        let mut input = RunInput::default();
        assert_field(
            validate_run_input(&pipeline, &input, true),
            "comment",
            "Comentário obrigatório",
        );
        for (comment, message) in [
            ("\0".into(), "Comentário com caractere inválido"),
            // `\r` solto e escape ANSI forjariam linhas no log.
            (
                "ok\r[sys] falso".into(),
                "Comentário com caractere inválido",
            ),
            (
                "\u{1b}[31mvermelho".into(),
                "Comentário com caractere inválido",
            ),
            ("\u{9b}31m".into(), "Comentário com caractere inválido"),
            (
                "á".repeat(501),
                "O comentário deve ter no máximo 500 caracteres",
            ),
        ] {
            input.comment = Some(comment);
            assert_field(
                validate_run_input(&pipeline, &input, false),
                "comment",
                message,
            );
        }
        // CRLF vira LF; quebra de linha e tabulacao continuam valendo.
        input.comment = Some(" linha 1\r\nlinha\t2 ".into());
        let Ok((comment, _)) = validate_run_input(&pipeline, &input, true) else {
            panic!("comentário com quebra de linha");
        };
        assert_eq!(comment.as_deref(), Some("linha 1\nlinha\t2"));
        input.comment = Some(" Teste ".into());
        let var = RunVar {
            key: "plain".into(),
            value: "ok".into(),
        };
        input.vars = vec![var.clone(); 21];
        assert_field(
            validate_run_input(&pipeline, &input, true),
            "vars",
            "Informe no máximo 20 variáveis",
        );
        for (key, value, path, message) in [
            (
                "DEPLOYER_X",
                "",
                "vars.0.key",
                "Variável reservada: DEPLOYER_X",
            ),
            (
                "MISSING",
                "",
                "vars.0.key",
                "Variável inexistente no pipeline: MISSING",
            ),
            ("secret", "", "vars.0.key", "Variável secreta: SECRET"),
            (
                "plain",
                "\n",
                "vars.0.value",
                "Valor inválido para a variável PLAIN",
            ),
        ] {
            input.vars = vec![RunVar {
                key: key.into(),
                value: value.into(),
            }];
            assert_field(validate_run_input(&pipeline, &input, true), path, message);
        }
        input.vars = vec![RunVar {
            value: "x".repeat(4097),
            ..var.clone()
        }];
        assert_field(
            validate_run_input(&pipeline, &input, true),
            "vars.0.value",
            "Valor inválido para a variável PLAIN",
        );
        input.vars = vec![var.clone(), var.clone()];
        assert_field(
            validate_run_input(&pipeline, &input, true),
            "vars.1.key",
            "Variável repetida: PLAIN",
        );
        input.vars = vec![var];
        let Ok((comment, vars)) = validate_run_input(&pipeline, &input, true) else {
            panic!("entrada válida");
        };
        assert_eq!(comment.as_deref(), Some("Teste"));
        assert_eq!(vars[0].key, "PLAIN");
    }

    #[test]
    fn membro_so_troca_variavel_alteravel_ao_executar() {
        let (db, mut input) = fixture();
        input.env.push(EnvVar {
            editable: true,
            ..env("VERSAO", "1")
        });
        let mut pipeline = db.create_pipeline(&input).unwrap();
        let run_input = |key: &str| RunInput {
            vars: vec![RunVar {
                key: key.into(),
                value: "2".into(),
            }],
            ..Default::default()
        };
        // Membro (Executar) e pipeline sem acesso preenchido: so a alteravel.
        for access in [Some(PipelineAccess::Run), None] {
            pipeline.access = access;
            assert_field(
                validate_run_input(&pipeline, &run_input("plain"), false),
                "vars.0.key",
                "Variável não pode ser alterada ao executar: PLAIN",
            );
            let Ok((_, vars)) = validate_run_input(&pipeline, &run_input("versao"), false) else {
                panic!("variável alterável");
            };
            assert_eq!(vars[0].key, "VERSAO");
        }
        // Quem gerencia troca qualquer variavel de texto nao secreta.
        pipeline.access = Some(PipelineAccess::Manage);
        for key in ["plain", "versao"] {
            assert!(validate_run_input(&pipeline, &run_input(key), false).is_ok());
        }
    }

    #[test]
    fn membro_nao_recebe_credenciais_das_acoes() {
        let (db, mut input) = fixture();
        input.actions = vec![
            Action {
                name: "Telegram".into(),
                kind: ActionKind::Telegram,
                token: Some("123:segredo".into()),
                url: Some("https://proxy.exemplo/bot".into()),
                chat_id: Some("42".into()),
                ..Action::default()
            },
            Action {
                name: "Webhook".into(),
                kind: ActionKind::Webhook,
                url: Some("https://user:senha@api.exemplo/deploy?token=abc&x=1".into()),
                params: BTreeMap::from([(
                    "headers".to_owned(),
                    "Authorization: Bearer abc\nX-Api-Key: k\nAccept: application/json".to_owned(),
                )]),
                ..Action::default()
            },
        ];
        input.on_failure = vec![Action {
            name: "Teams".into(),
            kind: ActionKind::Teams,
            url: Some("https://teams.exemplo/hook/segredo".into()),
            ..Action::default()
        }];
        let original = db.create_pipeline(&input).unwrap();
        for access in [PipelineAccess::Run, PipelineAccess::View] {
            let mut pipeline = original.clone();
            pipeline.access = Some(access);
            redact_for_viewer(&mut pipeline);
            let telegram = &pipeline.actions[0];
            assert_eq!(telegram.token.as_deref(), Some(""));
            assert_eq!(telegram.url.as_deref(), Some(""));
            assert_eq!(telegram.chat_id.as_deref(), Some("42"));
            let webhook = &pipeline.actions[1];
            let url = webhook.url.as_deref().unwrap();
            assert!(!url.contains("senha") && !url.contains("user@"), "{url}");
            assert!(url.contains("token=&x=1"), "{url}");
            assert_eq!(
                webhook.params["headers"],
                "Authorization: \nX-Api-Key: \nAccept: application/json"
            );
            assert_eq!(pipeline.on_failure[0].url.as_deref(), Some(""));
            assert_eq!(pipeline.actions[0].name, "Telegram");
        }
        // Quem gerencia edita: recebe tudo.
        let mut pipeline = original.clone();
        pipeline.access = Some(PipelineAccess::Manage);
        redact_for_viewer(&mut pipeline);
        assert_eq!(pipeline.actions, original.actions);
        assert_eq!(pipeline.on_failure, original.on_failure);
    }

    fn user(role: Role) -> User {
        User {
            id: 1,
            username: "operador".into(),
            name: "Operador".into(),
            role,
            active: true,
            created_at: String::new(),
        }
    }

    #[tokio::test]
    async fn previa_do_agendamento_para_membro() {
        let preview = |expr: &str| {
            preview_schedule(
                Extension(user(Role::Member)),
                Ok(Query(ScheduleQuery { expr: expr.into() })),
            )
        };
        let Ok(Json(empty)) = preview(" ").await else {
            panic!("agendamento vazio")
        };
        assert!(empty.next.is_empty());
        assert_field(
            preview("@daily").await,
            "schedule",
            &schedule::parse("@daily").unwrap_err(),
        );
        let Ok(Json(preview)) = preview("* * * * *").await else {
            panic!("agendamento válido")
        };
        assert_eq!(preview.next.len(), 5);
        let times: Vec<_> = preview
            .next
            .iter()
            .map(|time| chrono::DateTime::parse_from_rfc3339(time).unwrap())
            .collect();
        for pair in times.windows(2) {
            assert_eq!(pair[1] - pair[0], chrono::Duration::minutes(1));
        }
    }

    #[tokio::test]
    async fn impede_exclusao_enquanto_existe_run_ativo() {
        let (db, input) = fixture();
        let pipeline = db.create_pipeline(&input).unwrap();
        let run = db
            .create_run(&pipeline, "manual", None, None, None)
            .unwrap();
        let recent = db
            .create_run(&pipeline, "manual", None, None, None)
            .unwrap();
        db.set_run_status(recent.id, Status::Success).unwrap();
        let events = Events::new();
        let state = AppState {
            db: db.clone(),
            events: events.clone(),
            runner: Runner::new(db.clone(), events),
            token: None,
            data_dir: Default::default(),
            setup_code: None,
            running: Default::default(),
        };
        let delete = || {
            delete_pipeline(
                State(state.clone()),
                Extension(user(Role::Admin)),
                Ok(Path(pipeline.id)),
            )
        };
        for status in [Status::Queued, Status::Running, Status::Waiting] {
            db.set_run_status(run.id, status).unwrap();
            let ApiError(status, message, field) = delete().await.expect_err("exclusão bloqueada");
            assert_eq!(status, StatusCode::CONFLICT);
            assert_eq!(
                message,
                "Há execução em andamento neste pipeline: cancele antes de excluir"
            );
            assert_eq!(field, None);
            assert!(db.get_run(run.id).unwrap().is_some());
        }
        db.set_run_status(run.id, Status::Cancelled).unwrap();
        assert!(matches!(delete().await, Ok(StatusCode::NO_CONTENT)));
        assert!(db.get_pipeline(pipeline.id, true).unwrap().is_none());
        assert!(db.get_run(run.id).unwrap().is_none());
        assert!(db.get_run(recent.id).unwrap().is_none());
        assert!(
            db.create_run(&pipeline, "manual", None, None, None)
                .is_err()
        );
    }
}
