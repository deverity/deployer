//! Rotas de projetos. Membro ve so os projetos dele; criar/editar/apagar e so admin.

use crate::infra::Id;
use crate::infra::db::Db;
use crate::infra::http::{ApiError, ApiResult, AppState, write_lock};
use crate::integrations::SECRET_MASK;
use crate::pipelines::EnvVar;
use crate::pipelines::env::EnvScope;
use crate::projects::env::{mask_env, prepare_env};
use crate::projects::store::DeleteProject;
use crate::projects::{Project, ProjectInput};
use crate::users::api::{conflict, require_admin};
use crate::users::{Role, User};
use anyhow::Result;
use axum::extract::rejection::{JsonRejection, PathRejection};
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::routing::get;
use axum::{Extension, Json, Router};

#[derive(serde::Deserialize)]
struct ProjectEnvInput {
    #[serde(flatten)]
    project: ProjectInput,
    env: Option<Vec<EnvVar>>,
}

/// Corpo do PUT: campo ausente mantem o valor salvo (um PUT so com `name` nao apaga membros, descricao nem repo).
/// `repo: null` ou "" apaga o repositorio, como a interface manda.
#[derive(serde::Deserialize)]
struct ProjectUpdateInput {
    name: String,
    #[serde(default)]
    description: Option<String>,
    #[serde(default, deserialize_with = "present")]
    repo: Option<Option<String>>,
    #[serde(default)]
    members: Option<Vec<Id>>,
    #[serde(default)]
    webhook_secret: Option<String>,
    #[serde(default)]
    env: Option<Vec<EnvVar>>,
}

/// Campo presente (mesmo `null`) vira Some; ausente fica no `default` (None).
fn present<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: serde::Deserialize<'de>,
{
    T::deserialize(deserializer).map(Some)
}

fn validate_name(name: &str) -> ApiResult<()> {
    if name.trim().is_empty() {
        return Err(ApiError::field("name", "Informe o nome do projeto"));
    }
    Ok(())
}

/// Segredos mascarados; a chave da URL do webhook so vai para administradores.
fn mask_project(mut project: Project, user: &User) -> Project {
    mask_env(&mut project.env);
    if project.webhook_secret.is_some() {
        project.webhook_secret = Some(SECRET_MASK.into());
    }
    if user.role != Role::Admin {
        project.webhook_key = None;
    }
    project
}

/// Segredo do webhook vindo do formulario: ausente ou `SECRET_MASK` mantem o guardado (None),
/// "" apaga e um valor novo precisa de 16+ caracteres sem espacos.
fn webhook_secret_input(value: Option<String>) -> ApiResult<Option<String>> {
    match value {
        None => Ok(None),
        Some(value) if value == SECRET_MASK => Ok(None),
        Some(value) if value.is_empty() => Ok(Some(value)),
        Some(value) if value.chars().any(char::is_whitespace) => Err(ApiError::field(
            "webhook_secret",
            "O segredo não pode ter espaços",
        )),
        Some(value) if value.chars().count() < 16 => Err(ApiError::field(
            "webhook_secret",
            "Use pelo menos 16 caracteres",
        )),
        Some(value) => Ok(Some(value)),
    }
}

pub(crate) fn routes() -> Router<AppState> {
    Router::new()
        .merge(super::env::routes())
        .route("/projects", get(list_projects).post(create_project))
        .route(
            "/projects/{id}",
            get(get_project).put(update_project).delete(delete_project),
        )
}

pub(crate) fn can_see_project(user: &User, project: &Project) -> bool {
    user.role == Role::Admin || project.members.contains(&user.id)
}

pub(crate) fn visible_project(db: &Db, user: &User, id: Id) -> ApiResult<Project> {
    db.get_project(id)?
        .filter(|project| can_see_project(user, project))
        .ok_or_else(|| ApiError::not_found("projeto nao encontrado"))
}

async fn list_projects(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
) -> ApiResult<Json<Vec<Project>>> {
    let projects = if user.role == Role::Admin {
        state.db.list_projects()?
    } else {
        state.db.list_projects_for_member(user.id)?
    };
    Ok(Json(
        projects
            .into_iter()
            .map(|project| mask_project(project, &user))
            .collect(),
    ))
}

async fn get_project(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    id: Result<Path<Id>, PathRejection>,
) -> ApiResult<Json<Project>> {
    let Path(id) = id?;
    Ok(Json(mask_project(
        visible_project(&state.db, &user, id)?,
        &user,
    )))
}

async fn create_project(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    input: Result<Json<ProjectEnvInput>, JsonRejection>,
) -> ApiResult<(StatusCode, Json<Project>)> {
    require_admin(&user)?;
    let Json(mut input) = input?;
    validate_name(&input.project.name)?;
    input.project.webhook_secret = webhook_secret_input(input.project.webhook_secret)?;
    let env = prepare_env(input.env.unwrap_or_default(), &[], EnvScope::Project)?;
    let project = state.db.create_project_with_env(&input.project, &env)?;
    Ok((StatusCode::CREATED, Json(mask_project(project, &user))))
}

async fn update_project(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    id: Result<Path<Id>, PathRejection>,
    input: Result<Json<ProjectUpdateInput>, JsonRejection>,
) -> ApiResult<Json<Project>> {
    let Path(id) = id?;
    let _guard = write_lock()?;
    let previous = visible_project(&state.db, &user, id)?;
    require_admin(&user)?;
    let Json(input) = input?;
    validate_name(&input.name)?;
    let project = ProjectInput {
        name: input.name,
        description: input.description.unwrap_or(previous.description),
        repo: input.repo.unwrap_or(previous.repo),
        members: input.members.unwrap_or(previous.members),
        webhook_secret: webhook_secret_input(input.webhook_secret)?,
    };
    let env = input
        .env
        .map(|env| prepare_env(env, &previous.env, EnvScope::Project))
        .transpose()?;
    let updated = state
        .db
        .update_project_with_env(id, &project, env.as_deref())?
        .ok_or_else(|| ApiError::not_found("projeto nao encontrado"))?;
    Ok(Json(mask_project(updated, &user)))
}

async fn delete_project(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    id: Result<Path<Id>, PathRejection>,
) -> ApiResult<StatusCode> {
    let Path(id) = id?;
    let _guard = write_lock()?;
    visible_project(&state.db, &user, id)?;
    require_admin(&user)?;
    match state.db.delete_project(id)? {
        DeleteProject::Deleted => Ok(StatusCode::NO_CONTENT),
        DeleteProject::Missing => Err(ApiError::not_found("projeto nao encontrado")),
        DeleteProject::HasPipelines => Err(conflict("projeto ainda tem pipelines")),
        DeleteProject::HasIntegrations => Err(conflict(
            "Remova as integrações do projeto antes de excluí-lo",
        )),
    }
}
