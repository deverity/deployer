//! Rotas de integracoes (so admin; o token de automacao age como admin). Segredos nunca saem
//! daqui: toda resposta usa `Integration::masked()`.

use crate::infra::Id;
use crate::infra::http::{ApiError, ApiResult, AppState, write_lock};
use crate::integrations::{
    FieldError, Integration, IntegrationInput, TestResult, check_kept_secrets, keep_host_key,
    validate_input,
};
use crate::projects::api::{can_see_project, visible_project};
use crate::users::api::{conflict, require_admin};
use crate::users::{Role, User};
use axum::extract::rejection::{JsonRejection, PathRejection, QueryRejection};
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::routing::{get, post};
use axum::{Extension, Json, Router};
use serde::Deserialize;

pub(crate) fn routes() -> Router<AppState> {
    Router::new()
        .route(
            "/integrations",
            get(list_integrations).post(create_integration),
        )
        .route("/integrations/test", post(test_draft))
        .route(
            "/integrations/{id}",
            get(get_integration)
                .put(update_integration)
                .delete(delete_integration),
        )
        .route("/integrations/{id}/test", post(test_saved))
}

#[derive(Deserialize)]
struct ListQuery {
    project_id: Option<Id>,
}

/// Corpo do teste de rascunho: a entrada normal mais o `id` opcional da integracao salva e o
/// mesmo `forget_host_key` do PUT.
#[derive(Deserialize)]
struct DraftInput {
    #[serde(default)]
    id: Option<Id>,
    #[serde(default)]
    forget_host_key: bool,
    #[serde(flatten)]
    input: IntegrationInput,
}

/// Corpo do PUT: a entrada normal mais o pedido explicito de esquecer a chave SSH guardada
/// (botao "Esquecer chave"); sem ele, `host_key` vazio mantem a chave.
#[derive(Deserialize)]
struct UpdateInput {
    #[serde(default)]
    forget_host_key: bool,
    #[serde(flatten)]
    input: IntegrationInput,
}

/// Regras da edicao sobre a integracao guardada: segredos so voltam ao mesmo destino e a chave
/// SSH guardada fica, salvo pedido explicito.
fn edited(
    current: &Integration,
    mut input: IntegrationInput,
    forget_host_key: bool,
) -> ApiResult<IntegrationInput> {
    check_kept_secrets(current, &input).map_err(bad_field)?;
    keep_host_key(&mut input, current, forget_host_key);
    Ok(input)
}

/// Erro de validacao da entrada vira 400 apontando o campo do formulario.
fn bad_field(error: FieldError) -> ApiError {
    ApiError::field(error.field, error.message)
}

fn existing(state: &AppState, id: Id) -> ApiResult<Integration> {
    state
        .db
        .get_integration(id)?
        .ok_or_else(|| ApiError::not_found("Integração não encontrada"))
}

/// Integracao que o usuario pode enxergar. Administrador ve todas; membro so as dos projetos
/// em que participa. Integracao global e de outro projeto nao existem para o membro: 404.
/// A permissao para a acao em si (criar, editar, apagar, testar) continua separada.
fn visible_integration(state: &AppState, user: &User, id: Id) -> ApiResult<Integration> {
    let integration = existing(state, id)?;
    if user.role == Role::Admin {
        return Ok(integration);
    }
    let visible = match integration.project_id {
        Some(project_id) => state
            .db
            .get_project(project_id)?
            .is_some_and(|project| can_see_project(user, &project)),
        None => false,
    };
    if !visible {
        return Err(ApiError::not_found("Integração não encontrada"));
    }
    Ok(integration)
}

fn check_project(state: &AppState, input: &IntegrationInput) -> ApiResult<()> {
    if let Some(project_id) = input.project_id
        && state.db.get_project(project_id)?.is_none()
    {
        return Err(ApiError::bad_request("projeto não encontrado"));
    }
    Ok(())
}

async fn list_integrations(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    query: Result<Query<ListQuery>, QueryRejection>,
) -> ApiResult<Json<Vec<Integration>>> {
    let Query(query) = query?;
    // Membro filtrando por um projeto fora do alcance recebe 404 (nao revela que existe).
    if user.role != Role::Admin
        && let Some(project_id) = query.project_id
    {
        visible_project(&state.db, &user, project_id)?;
    }
    require_admin(&user)?;
    let list = state
        .db
        .list_integrations()?
        .into_iter()
        .filter(|item| {
            query
                .project_id
                .is_none_or(|id| item.project_id.is_none() || item.project_id == Some(id))
        })
        .map(|item| item.masked())
        .collect();
    Ok(Json(list))
}

async fn get_integration(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    id: Result<Path<Id>, PathRejection>,
) -> ApiResult<Json<Integration>> {
    let Path(id) = id?;
    let integration = visible_integration(&state, &user, id)?;
    require_admin(&user)?;
    Ok(Json(integration.masked()))
}

async fn create_integration(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    input: Result<Json<IntegrationInput>, JsonRejection>,
) -> ApiResult<(StatusCode, Json<Integration>)> {
    require_admin(&user)?;
    let Json(input) = input?;
    let _guard = write_lock()?;
    let (input, _) = validate_input(&input, &Default::default()).map_err(bad_field)?;
    check_project(&state, &input)?;
    let created = state.db.create_integration(&input)?;
    Ok((StatusCode::CREATED, Json(created.masked())))
}

async fn update_integration(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    id: Result<Path<Id>, PathRejection>,
    input: Result<Json<UpdateInput>, JsonRejection>,
) -> ApiResult<Json<Integration>> {
    let Path(id) = id?;
    visible_integration(&state, &user, id)?;
    require_admin(&user)?;
    let Json(body) = input?;
    let _guard = write_lock()?;
    // Relido sob a trava: um run pode ter acabado de gravar a chave do servidor.
    let current = existing(&state, id)?;
    let (input, _) = validate_input(&body.input, &current.secrets).map_err(bad_field)?;
    let input = edited(&current, input, body.forget_host_key)?;
    check_project(&state, &input)?;
    let updated = state
        .db
        .update_integration(id, &input)?
        .ok_or_else(|| ApiError::not_found("Integração não encontrada"))?;
    Ok(Json(updated.masked()))
}

async fn delete_integration(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    id: Result<Path<Id>, PathRejection>,
) -> ApiResult<StatusCode> {
    let Path(id) = id?;
    visible_integration(&state, &user, id)?;
    require_admin(&user)?;
    let _guard = write_lock()?;
    let mut users: Vec<String> = state
        .db
        .list_pipelines(true)?
        .into_iter()
        .filter(|pipeline| {
            pipeline
                .all_steps()
                .iter()
                .any(|(_, action)| action.integration_id == Some(id))
        })
        .map(|pipeline| pipeline.name)
        .collect();
    if !users.is_empty() {
        users.sort();
        users.dedup();
        return Err(conflict(&format!(
            "A integração está em uso pelos pipelines: {}.",
            users.join(", ")
        )));
    }
    state.db.delete_integration(id)?;
    Ok(StatusCode::NO_CONTENT)
}

/// Erro interno do teste vira resultado "falhou", nao erro HTTP.
async fn run_test(state: &AppState, integration: &Integration) -> TestResult {
    match state.runner.test_integration(integration).await {
        Ok(result) => result,
        Err(error) => TestResult {
            ok: false,
            message: format!("{error:#}"),
            host_key: None,
        },
    }
}

async fn test_saved(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    id: Result<Path<Id>, PathRejection>,
) -> ApiResult<Json<TestResult>> {
    let Path(id) = id?;
    // Membro nunca pode usar o teste (regra mantida), mas o que esta fora do alcance e 404.
    let integration = visible_integration(&state, &user, id)?;
    require_admin(&user)?;
    Ok(Json(run_test(&state, &integration).await))
}

/// Testa antes de salvar. Nada e gravado; com `id`, segredos mascarados/ausentes vem do banco.
async fn test_draft(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    input: Result<Json<DraftInput>, JsonRejection>,
) -> ApiResult<Json<TestResult>> {
    let Json(draft) = input?;
    // Antes de negar a acao, um membro so pode enxergar o que esta no alcance dele.
    if user.role != Role::Admin {
        if let Some(id) = draft.id {
            visible_integration(&state, &user, id)?;
        }
        if let Some(project_id) = draft.input.project_id {
            visible_project(&state.db, &user, project_id)?;
        }
    }
    require_admin(&user)?;
    let current = match draft.id {
        Some(id) => Some(existing(&state, id)?),
        None => None,
    };
    let stored = current
        .as_ref()
        .map(|current| current.secrets.clone())
        .unwrap_or_default();
    let (input, secrets) = validate_input(&draft.input, &stored).map_err(bad_field)?;
    let input = match &current {
        Some(current) => edited(current, input, draft.forget_host_key)?,
        None => input,
    };
    check_project(&state, &input)?;
    let integration = Integration {
        id: draft.id.unwrap_or(0),
        project_id: input.project_id,
        kind: input.kind,
        name: input.name,
        settings: input.settings,
        secrets,
        created_at: String::new(),
        updated_at: String::new(),
    };
    Ok(Json(run_test(&state, &integration).await))
}
