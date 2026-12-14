//! Permissoes individuais por pipeline para membros de projetos.

use crate::infra::Id;
use crate::infra::db::Db;
use crate::infra::events::Event;
use crate::infra::http::{ApiError, ApiResult, AppState, write_lock};
use crate::pipelines::{MemberAccess, Pipeline, PipelineAccess};
use crate::users::api::require_admin;
use crate::users::{Role, User};
use axum::extract::rejection::{JsonRejection, PathRejection};
use axum::extract::{Path, State};
use axum::routing::get;
use axum::{Extension, Json, Router};
use rusqlite::OptionalExtension;
use serde::Serialize;
use serde_json::Value;
use std::collections::HashSet;

#[derive(Debug, Clone, Serialize)]
pub struct PermissionUser {
    pub user_id: Id,
    pub name: String,
    pub username: String,
    pub level: Option<MemberAccess>,
}

#[derive(Debug, Clone, Serialize)]
pub struct PermissionsResponse {
    pub member_access: MemberAccess,
    pub users: Vec<PermissionUser>,
}

pub(crate) fn routes() -> Router<AppState> {
    Router::new().route(
        "/pipelines/{id}/permissions",
        get(get_permissions).put(put_permissions),
    )
}

/// Retorna o nivel efetivo do usuario, considerando o projeto e a excecao direta.
pub(crate) fn effective_access(
    db: &Db,
    user: &User,
    pipeline: &Pipeline,
) -> anyhow::Result<PipelineAccess> {
    if user.role == Role::Admin {
        return Ok(PipelineAccess::Manage);
    }
    let Some(project) = db.get_project(pipeline.project_id)? else {
        return Ok(PipelineAccess::None);
    };
    if !project.members.contains(&user.id) {
        return Ok(PipelineAccess::None);
    }

    let conn = db.lock()?;
    let override_level: Option<String> = conn
        .query_row(
            "SELECT level FROM pipeline_permissions
             WHERE pipeline_id = ?1 AND user_id = ?2",
            rusqlite::params![pipeline.id, user.id],
            |row| row.get(0),
        )
        .optional()?;
    let level = override_level
        .as_deref()
        .and_then(MemberAccess::parse)
        .unwrap_or(pipeline.member_access);
    Ok(match level {
        MemberAccess::Run => PipelineAccess::Run,
        MemberAccess::View => PipelineAccess::View,
        MemberAccess::None => PipelineAccess::None,
    })
}

fn permissions_response(db: &Db, pipeline: &Pipeline) -> anyhow::Result<PermissionsResponse> {
    let conn = db.lock()?;
    let mut stmt = conn.prepare(
        "SELECT u.id, u.name, u.username, pp.level
           FROM project_members pm
           JOIN users u ON u.id = pm.user_id
           LEFT JOIN pipeline_permissions pp
             ON pp.pipeline_id = ?1 AND pp.user_id = u.id
          WHERE pm.project_id = ?2 AND u.role <> 'admin' AND u.active <> 0
          ORDER BY u.name COLLATE NOCASE, u.username COLLATE NOCASE, u.id",
    )?;
    let rows = stmt.query_map(rusqlite::params![pipeline.id, pipeline.project_id], |row| {
        let level: Option<String> = row.get(3)?;
        Ok(PermissionUser {
            user_id: row.get(0)?,
            name: row.get(1)?,
            username: row.get(2)?,
            level: level.as_deref().and_then(MemberAccess::parse),
        })
    })?;
    let users = rows.collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(PermissionsResponse {
        member_access: pipeline.member_access,
        users,
    })
}

async fn get_permissions(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    id: Result<Path<Id>, PathRejection>,
) -> ApiResult<Json<PermissionsResponse>> {
    require_admin(&user)?;
    let Path(id) = id?;
    let pipeline = state
        .db
        .get_pipeline(id, true)?
        .ok_or_else(|| ApiError::not_found("Pipeline não encontrado"))?;
    Ok(Json(permissions_response(&state.db, &pipeline)?))
}

async fn put_permissions(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    id: Result<Path<Id>, PathRejection>,
    input: Result<Json<Value>, JsonRejection>,
) -> ApiResult<Json<PermissionsResponse>> {
    require_admin(&user)?;
    let Path(id) = id?;
    let _guard = write_lock()?;
    let input = input?.0;
    let pipeline = state
        .db
        .get_pipeline(id, true)?
        .ok_or_else(|| ApiError::not_found("Pipeline não encontrado"))?;

    let member_access = input
        .get("member_access")
        .and_then(Value::as_str)
        .and_then(MemberAccess::parse)
        .ok_or_else(|| {
            ApiError::field(
                "member_access",
                "Informe run, view ou none para o acesso dos membros",
            )
        })?;
    let overrides = input
        .get("overrides")
        .and_then(Value::as_array)
        .ok_or_else(|| ApiError::field("overrides", "Informe uma lista de exceções"))?;

    let mut seen = HashSet::new();
    let mut parsed = Vec::with_capacity(overrides.len());
    for (index, item) in overrides.iter().enumerate() {
        let user_id = item
            .get("user_id")
            .and_then(Value::as_i64)
            .ok_or_else(|| ApiError::field(format!("overrides.{index}.user_id"), "ID inválido"))?;
        if !seen.insert(user_id) {
            return Err(ApiError::field(
                format!("overrides.{index}.user_id"),
                "Usuário repetido",
            ));
        }
        let level = item
            .get("level")
            .and_then(Value::as_str)
            .and_then(MemberAccess::parse)
            .ok_or_else(|| {
                ApiError::field(
                    format!("overrides.{index}.level"),
                    "Informe run, view ou none",
                )
            })?;
        let valid_member: bool = state
            .db
            .lock()?
            .query_row(
                "SELECT EXISTS(
                 SELECT 1 FROM users u
                 JOIN project_members pm ON pm.user_id = u.id
                 WHERE u.id = ?1 AND pm.project_id = ?2 AND u.role <> 'admin'
             )",
                rusqlite::params![user_id, pipeline.project_id],
                |row| row.get(0),
            )
            .map_err(anyhow::Error::from)?;
        if !valid_member {
            return Err(ApiError::field(
                format!("overrides.{index}.user_id"),
                "Usuário não é membro do projeto",
            ));
        }
        parsed.push((user_id, level));
    }

    {
        let mut conn = state.db.lock()?;
        let tx = conn.transaction().map_err(anyhow::Error::from)?;
        tx.execute(
            "UPDATE pipelines SET member_access = ?1 WHERE id = ?2",
            rusqlite::params![member_access.as_str(), id],
        )
        .map_err(anyhow::Error::from)?;
        tx.execute(
            "DELETE FROM pipeline_permissions WHERE pipeline_id = ?1",
            [id],
        )
        .map_err(anyhow::Error::from)?;
        for (user_id, level) in parsed {
            tx.execute(
                "INSERT INTO pipeline_permissions (pipeline_id, user_id, level)
                 VALUES (?1, ?2, ?3)",
                rusqlite::params![id, user_id, level.as_str()],
            )
            .map_err(anyhow::Error::from)?;
        }
        tx.commit().map_err(anyhow::Error::from)?;
    }

    let pipeline = state
        .db
        .get_pipeline(id, true)?
        .ok_or_else(|| ApiError::not_found("Pipeline não encontrado"))?;
    state
        .events
        .publish(Event::PipelineChanged { pipeline_id: id });
    Ok(Json(permissions_response(&state.db, &pipeline)?))
}
