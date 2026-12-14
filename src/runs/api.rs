//! Rotas de execucoes: lista, detalhe, cancelar, aprovar, executar de novo, logs, mudancas, valores,
//! diff e eventos (SSE).
//!
//! POST /api/runs/{id}/approve  body ApproveInput {approve, comment?} -> 204; 409 se o run nao esta
//!                              esperando aprovacao. Mesma permissao de cancelar (quem ve o run).
//!                              Comentario: ate 500 caracteres, sem caractere de controle (400, campo comment).
//! POST /api/runs/{id}/retry    body opcional {comment?} -> 202 Run; 409 se o pipeline exige comentario e nem o
//!                              corpo nem a execucao original tem um.
//! GET  /api/runs/{id}/values   -> [RunValue] (aba Valores; secretos mascarados; run antigo -> []).

use crate::infra::Id;
use crate::infra::db::Db;
use crate::infra::events::Event;
use crate::infra::http::{ApiError, ApiResult, AppState};
use crate::pipelines::PipelineAccess;
use crate::pipelines::api::{can_see_pipeline, pipeline, retry_branch, validate_run_input};
use crate::pipelines::permissions::effective_access;
use crate::runs::changeset;
use crate::runs::runner::TriggerInfo;
use crate::runs::{Changeset, LogLine, Run, RunInput, RunValue};
use crate::users::password as auth;
use crate::users::session::cookie_token;
use crate::users::{Role, User};
use anyhow::Result;
use axum::body::Bytes;
use axum::extract::rejection::{JsonRejection, PathRejection, QueryRejection};
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::sse::{Event as SseEvent, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Extension, Json, Router};
use futures::{Stream, StreamExt};
use serde::Deserialize;
use std::{
    collections::HashMap,
    convert::Infallible,
    time::{Duration, Instant},
};
use tokio_stream::wrappers::{BroadcastStream, errors::BroadcastStreamRecvError};

pub(crate) fn routes() -> Router<AppState> {
    Router::new()
        .route("/runs", get(list_runs))
        .route("/runs/latest", get(latest_runs))
        .route("/runs/{id}", get(get_run))
        .route("/runs/{id}/cancel", post(cancel_run))
        .route("/runs/{id}/approve", post(approve_run))
        .route("/runs/{id}/retry", post(retry_run))
        .route("/runs/{id}/values", get(get_values))
        .route("/runs/{id}/steps/{step}/logs", get(get_logs))
        .route("/runs/{id}/changes", get(get_changes))
        .route("/runs/{id}/diff", get(get_diff))
        .route("/events", get(event_stream))
}

fn run(db: &Db, user: &User, id: Id) -> ApiResult<Run> {
    let missing = || ApiError::not_found("Execução não encontrada");
    let run = db.get_run(id)?.ok_or_else(missing)?;
    if user.role != Role::Admin
        && !db
            .get_pipeline(run.pipeline_id, true)?
            .map(|pipeline| can_see_pipeline(db, user, &pipeline))
            .transpose()?
            .unwrap_or(false)
    {
        return Err(missing());
    }
    Ok(run)
}

fn require_run_access(db: &Db, user: &User, run: &Run) -> ApiResult<()> {
    let missing = || ApiError::not_found("Execução não encontrada");
    let pipeline = db
        .get_pipeline(run.pipeline_id, true)?
        .ok_or_else(missing)?;
    match effective_access(db, user, &pipeline)? {
        PipelineAccess::Manage | PipelineAccess::Run => Ok(()),
        PipelineAccess::View => Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "Você só pode visualizar este pipeline".into(),
        )),
        PipelineAccess::None => Err(missing()),
    }
}

#[derive(Deserialize)]
struct RunsQuery {
    pipeline: Option<Id>,
    limit: Option<usize>,
}

async fn list_runs(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    query: Result<Query<RunsQuery>, QueryRejection>,
) -> ApiResult<Json<Vec<Run>>> {
    let Query(query) = query?;
    let limit = query.limit.unwrap_or(50).min(500);
    if let Some(id) = query.pipeline {
        pipeline(&state.db, &user, id, true)?;
        return Ok(Json(state.db.list_runs(Some(id), limit)?));
    }
    let ids = visible_pipeline_ids(&state.db, &user)?;
    let runs = match ids {
        Some(ids) => state.db.list_runs_for_pipelines(&ids, limit)?,
        None => state.db.list_runs(None, limit)?,
    };
    Ok(Json(runs))
}

async fn latest_runs(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
) -> ApiResult<Json<Vec<Run>>> {
    let ids = visible_pipeline_ids(&state.db, &user)?;
    Ok(Json(state.db.latest_runs(ids.as_deref())?))
}

fn visible_pipeline_ids(db: &Db, user: &User) -> ApiResult<Option<Vec<Id>>> {
    if user.role == Role::Admin {
        return Ok(None);
    }
    let mut ids = Vec::new();
    for pipeline in db.list_pipelines(true)? {
        if can_see_pipeline(db, user, &pipeline)? {
            ids.push(pipeline.id);
        }
    }
    Ok(Some(ids))
}

async fn get_run(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    id: Result<Path<Id>, PathRejection>,
) -> ApiResult<Json<Run>> {
    let Path(id) = id?;
    Ok(Json(run(&state.db, &user, id)?))
}

async fn cancel_run(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    id: Result<Path<Id>, PathRejection>,
) -> ApiResult<StatusCode> {
    let Path(id) = id?;
    let run = run(&state.db, &user, id)?;
    require_run_access(&state.db, &user, &run)?;
    if !state.runner.cancel(id).await? {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "Execução já está finalizando ou terminou".into(),
        ));
    }
    Ok(StatusCode::NO_CONTENT)
}

/// Corpo de POST /api/runs/{id}/approve (ApproveInput em ui/src/api/types.ts).
#[derive(Deserialize)]
struct ApproveInput {
    approve: bool,
    #[serde(default)]
    comment: Option<String>,
}

/// Comentario da aprovacao: vai numa linha do log ("Aprovado por X: ..."), entao ate 500 caracteres e sem
/// nenhum caractere de controle (quebra de linha, `\r` e escapes ANSI forjariam linhas). Vazio = sem comentario.
fn approval_comment(comment: Option<String>) -> ApiResult<Option<String>> {
    let Some(comment) = comment else {
        return Ok(None);
    };
    if comment.chars().any(char::is_control) {
        return Err(ApiError::field(
            "comment",
            "Comentário com caractere inválido (sem quebra de linha)",
        ));
    }
    let comment = comment.trim();
    if comment.chars().count() > 500 {
        return Err(ApiError::field(
            "comment",
            "O comentário deve ter no máximo 500 caracteres",
        ));
    }
    Ok(Some(comment.to_owned()).filter(|comment| !comment.is_empty()))
}

#[cfg(test)]
#[test]
fn comentario_da_aprovacao() {
    assert_eq!(approval_comment(None).unwrap(), None);
    assert_eq!(approval_comment(Some("   ".into())).unwrap(), None);
    assert_eq!(
        approval_comment(Some(" Pode publicar ".into())).unwrap(),
        Some("Pode publicar".into())
    );
    assert_eq!(
        approval_comment(Some("á".repeat(500))).unwrap(),
        Some("á".repeat(500))
    );
    for comment in [
        "ok\nAprovado por Admin",
        "ok\r[sys] falso",
        "\u{1b}[31mvermelho",
        "\u{9b}31m",
        "a\0b",
        "a\tb",
    ] {
        let error = approval_comment(Some(comment.into())).unwrap_err();
        assert_eq!(error.0, StatusCode::BAD_REQUEST);
        assert_eq!(error.2.as_deref(), Some("comment"), "{comment:?}");
    }
    let error = approval_comment(Some("á".repeat(501))).unwrap_err();
    assert_eq!(error.1, "O comentário deve ter no máximo 500 caracteres");
    assert_eq!(error.2.as_deref(), Some("comment"));
}

async fn approve_run(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    id: Result<Path<Id>, PathRejection>,
    input: Result<Json<ApproveInput>, JsonRejection>,
) -> ApiResult<StatusCode> {
    let Path(id) = id?;
    let run = run(&state.db, &user, id)?;
    require_run_access(&state.db, &user, &run)?;
    let Json(input) = input?;
    let comment = approval_comment(input.comment)?;
    if !state
        .runner
        .approve(id, input.approve, &user.name, comment)
        .await?
    {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "Execução não está aguardando aprovação".into(),
        ));
    }
    Ok(StatusCode::NO_CONTENT)
}

async fn get_values(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    id: Result<Path<Id>, PathRejection>,
) -> ApiResult<Json<Vec<RunValue>>> {
    let Path(id) = id?;
    run(&state.db, &user, id)?;
    Ok(Json(state.db.get_run_values(id)?))
}

/// Corpo opcional de POST /api/runs/{id}/retry: comentario novo (vence o da execucao original).
#[derive(Default, Deserialize)]
struct RetryInput {
    #[serde(default)]
    comment: Option<String>,
}

/// Executar de novo: repete branch, comentario e variaveis da execucao original, validados com a configuracao e o
/// acesso atuais. Pipeline que exige comentario e execucao original sem comentario: 409 sem `comment` no corpo.
async fn retry_run(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    id: Result<Path<Id>, PathRejection>,
    body: Bytes,
) -> ApiResult<(StatusCode, Json<Run>)> {
    let Path(id) = id?;
    let original = run(&state.db, &user, id)?;
    let pipeline = pipeline(&state.db, &user, original.pipeline_id, false)?;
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
    let retry = if body.iter().all(u8::is_ascii_whitespace) {
        RetryInput::default()
    } else {
        serde_json::from_slice(&body).map_err(|_| ApiError::bad_request("JSON inválido"))?
    };
    let filled =
        |comment: &Option<String>| comment.as_deref().is_some_and(|s| !s.trim().is_empty());
    let comment = if filled(&retry.comment) {
        retry.comment
    } else {
        original.comment
    };
    if pipeline.require_comment && !filled(&comment) {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "Este pipeline exige comentário e a execução original não tem. Informe o comentário ou use Executar com opções."
                .into(),
        ));
    }
    let input = RunInput {
        branch: None,
        comment,
        vars: original.run_vars,
    };
    let (comment, vars) = validate_run_input(&pipeline, &input, pipeline.require_comment).map_err(
        |error| match error.2.as_deref() {
            // O comentario pode ter vindo no corpo: mantem o campo para a tela marcar.
            Some("comment") => error,
            _ => ApiError::bad_request(&format!(
                "Não dá para repetir os valores da execução original: {}. Use Executar com opções.",
                error.1
            )),
        },
    )?;
    let branch = retry_branch(&pipeline, original.branch.as_deref())?;
    let run = state
        .runner
        .start(
            pipeline,
            TriggerInfo {
                trigger: "retry".into(),
                triggered_by: Some(user.name),
                commit: original.commit,
                commit_message: original.commit_message,
                branch: Some(branch),
                comment,
                vars,
            },
        )
        .await?;
    Ok((StatusCode::ACCEPTED, Json(run)))
}

async fn get_changes(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    id: Result<Path<Id>, PathRejection>,
) -> ApiResult<Json<Option<Changeset>>> {
    let Path(id) = id?;
    run(&state.db, &user, id)?;
    Ok(Json(state.db.get_run_changes(id)?))
}

#[derive(Deserialize)]
struct DiffQuery {
    path: String,
}

async fn get_diff(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    id: Result<Path<Id>, PathRejection>,
    query: Result<Query<DiffQuery>, QueryRejection>,
) -> ApiResult<Response> {
    let Path(id) = id?;
    let Query(query) = query?;
    let run = run(&state.db, &user, id)?;
    let missing = || ApiError::not_found("Arquivo fora das mudanças desta execução");
    let changes = state.db.get_run_changes(id)?.ok_or_else(missing)?;
    let file = changes
        .files
        .iter()
        .find(|file| file.path == query.path)
        .ok_or_else(missing)?;
    let pipeline = pipeline(&state.db, &user, run.pipeline_id, true)?;
    let text = changeset::diff(std::path::Path::new(&pipeline.workdir), &changes, file)
        .await
        .map_err(|error| {
            ApiError::new(StatusCode::CONFLICT, format!("Diff indisponível: {error}"))
        })?;
    Ok(([(header::CONTENT_TYPE, "text/plain; charset=utf-8")], text).into_response())
}

#[derive(Deserialize)]
struct LogsQuery {
    #[serde(default)]
    from: i64,
    limit: Option<i64>,
}

impl LogsQuery {
    fn page_limit(&self) -> i64 {
        self.limit.unwrap_or(5000).clamp(1, 5000)
    }
}

async fn get_logs(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    path: Result<Path<(Id, usize)>, PathRejection>,
    query: Result<Query<LogsQuery>, QueryRejection>,
) -> ApiResult<Json<Vec<LogLine>>> {
    let Path((id, step)) = path?;
    let Query(query) = query?;
    tokio::task::spawn_blocking(move || {
        run(&state.db, &user, id)?;
        Ok(Json(state.db.get_log_page(
            id,
            step,
            query.from,
            query.page_limit(),
        )?))
    })
    .await
    .map_err(anyhow::Error::from)?
}

#[cfg(test)]
#[test]
fn limite_da_pagina_de_logs() {
    for (limit, expected) in [
        (None, 5000),
        (Some(12000), 5000),
        (Some(0), 1),
        (Some(25), 25),
    ] {
        assert_eq!(LogsQuery { from: 0, limit }.page_limit(), expected);
    }
}

async fn event_stream(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    headers: HeaderMap,
) -> Sse<impl Stream<Item = Result<SseEvent, Infallible>>> {
    const CACHE_TTL: Duration = Duration::from_secs(5);
    let session_hash = cookie_token(&headers).map(auth::token_hash);
    let mut session: Option<(Option<User>, Instant)> = None;
    let mut visibility: HashMap<Id, (bool, Instant)> = HashMap::new();
    let mut run_pipelines = HashMap::new();
    let events = BroadcastStream::new(state.events.subscribe()).filter_map(move |event| {
        let db = &state.db;
        let data = (|| {
            let current = if user.id == 0 {
                &user
            } else {
                if session
                    .as_ref()
                    .is_none_or(|(_, checked)| checked.elapsed() >= CACHE_TTL)
                {
                    let current = session_hash
                        .as_deref()
                        .and_then(|hash| db.session_user(hash).ok().flatten())
                        .filter(|current| current.id == user.id);
                    let previous = session.as_ref().and_then(|(user, _)| user.as_ref());
                    if previous.map(|user| user.role) != current.as_ref().map(|user| user.role) {
                        visibility.clear();
                    }
                    session = Some((current, Instant::now()));
                }
                session.as_ref()?.0.as_ref()?
            };
            let event = match event {
                Ok(event) => event,
                Err(BroadcastStreamRecvError::Lagged(_)) => {
                    return Some(r#"{"type":"resync"}"#.to_owned());
                }
            };
            if current.id != 0 && current.role != Role::Admin {
                let pipeline_id = event_pipeline(db, &event, &mut run_pipelines)?;
                let entry = visibility
                    .entry(pipeline_id)
                    .and_modify(|(allowed, checked)| {
                        if checked.elapsed() >= CACHE_TTL {
                            *allowed = can_see_event_pipeline(db, current, pipeline_id);
                            *checked = Instant::now();
                        }
                    })
                    .or_insert_with(|| {
                        (
                            can_see_event_pipeline(db, current, pipeline_id),
                            Instant::now(),
                        )
                    });
                if !entry.0 {
                    return None;
                }
            }
            serde_json::to_string(&event).ok()
        })();
        async move { data.map(|data| Ok(SseEvent::default().data(data))) }
    });
    Sse::new(events).keep_alive(KeepAlive::new().interval(Duration::from_secs(15)))
}

#[tokio::test]
async fn sse_envia_resync_quando_atrasado() {
    use crate::infra::db::test_support::test_db;
    use crate::infra::events::Events;
    use crate::runs::runner::Runner;

    let db = test_db();
    let events = Events::new();
    let state = AppState {
        runner: Runner::new(db.clone(), events.clone()),
        db,
        events: events.clone(),
        token: None,
        data_dir: Default::default(),
        setup_code: None,
        running: Default::default(),
    };
    let user = User {
        id: 0,
        username: "api".into(),
        name: "API".into(),
        role: Role::Admin,
        active: true,
        created_at: String::new(),
    };
    let response = event_stream(State(state), Extension(user), HeaderMap::new())
        .await
        .into_response();
    for _ in 0..8192 {
        events.publish(Event::PipelineChanged { pipeline_id: 1 });
    }
    let mut body = response.into_body().into_data_stream();
    let data = body.next().await.unwrap().unwrap();
    assert_eq!(data.as_ref(), b"data: {\"type\":\"resync\"}\n\n");
}

fn can_see_event_pipeline(db: &Db, user: &User, pipeline_id: Id) -> bool {
    db.get_pipeline(pipeline_id, true)
        .ok()
        .flatten()
        .is_some_and(|pipeline| can_see_pipeline(db, user, &pipeline).unwrap_or(false))
}

fn event_pipeline(db: &Db, event: &Event, cache: &mut HashMap<Id, Id>) -> Option<Id> {
    let run_id = match event {
        Event::RunCreated { run } => return Some(run.pipeline_id),
        // O filtro do SSE so sabe checar pipeline: membros nao recebem (a tela recarrega sozinha).
        Event::ActivityAdded { .. } => return None,
        Event::RunStatus { pipeline_id, .. } | Event::PipelineChanged { pipeline_id } => {
            return Some(*pipeline_id);
        }
        Event::StepStatus { run_id, .. } | Event::RunChanges { run_id } => *run_id,
        Event::Log { line } => line.run_id,
    };
    if let Some(&id) = cache.get(&run_id) {
        return Some(id);
    }
    let id = db.get_run(run_id).ok().flatten()?.pipeline_id;
    if cache.len() >= 1024 {
        cache.clear();
    }
    cache.insert(run_id, id);
    Some(id)
}
