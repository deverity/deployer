//! Rotas da aba Atualizacoes (Maquina). Todas so para admin; contrato em ui/src/api/types.ts.
//!
//! GET  /api/update            -> UpdateInfo (nao consulta o GitHub)
//! POST /api/update/check      -> UpdateInfo (consulta agora; a falha vai em `check_error`)
//! PUT  /api/update/settings   body {repo, token} -> UpdateInfo | 400
//!                              token "********" mantem o salvo, "" apaga; repo "" volta ao padrao.
//! POST /api/update/install    body {version} -> 202 UpdateInfo | 400 | 409 | 502
//! POST /api/update/rollback   body {restore_db} -> 202 UpdateInfo | 409
//!
//! Depois do 202 a troca segue em segundo plano (`job`); o processo reinicia no fim e a interface
//! percebe pelo `process_started_at` novo.

use super::{Info, Updater};
use crate::infra::http::{ApiResult, AppState};
use crate::users::User;
use crate::users::api::require_admin;
use axum::extract::rejection::JsonRejection;
use axum::http::StatusCode;
use axum::routing::{get, post, put};
use axum::{Extension, Json, Router};
use serde::Deserialize;

pub(crate) fn routes() -> Router<AppState> {
    Router::new()
        .route("/update", get(info))
        .route("/update/check", post(check))
        .route("/update/settings", put(settings))
        .route("/update/install", post(install))
        .route("/update/rollback", post(rollback))
}

async fn info(
    Extension(user): Extension<User>,
    Extension(updater): Extension<Updater>,
) -> ApiResult<Json<Info>> {
    require_admin(&user)?;
    Ok(Json(updater.info()?))
}

async fn check(
    Extension(user): Extension<User>,
    Extension(updater): Extension<Updater>,
) -> ApiResult<Json<Info>> {
    require_admin(&user)?;
    // A falha fica em `check_error`, para a interface mostrar junto do resto.
    let _ = updater.check().await;
    Ok(Json(updater.info()?))
}

#[derive(Deserialize)]
struct SettingsInput {
    #[serde(default)]
    repo: String,
    #[serde(default)]
    token: String,
}

async fn settings(
    Extension(user): Extension<User>,
    Extension(updater): Extension<Updater>,
    input: Result<Json<SettingsInput>, JsonRejection>,
) -> ApiResult<Json<Info>> {
    require_admin(&user)?;
    let Json(input) = input?;
    updater.save_settings(&input.repo, &input.token)?;
    Ok(Json(updater.info()?))
}

#[derive(Deserialize)]
struct InstallInput {
    version: String,
}

async fn install(
    Extension(user): Extension<User>,
    Extension(updater): Extension<Updater>,
    input: Result<Json<InstallInput>, JsonRejection>,
) -> ApiResult<(StatusCode, Json<Info>)> {
    require_admin(&user)?;
    let Json(input) = input?;
    updater.start_install(&input.version).await?;
    tracing::warn!(
        user = %user.username,
        "Instalação da versão {} iniciada",
        input.version.trim()
    );
    Ok((StatusCode::ACCEPTED, Json(updater.info()?)))
}

#[derive(Deserialize)]
struct RollbackInput {
    #[serde(default)]
    restore_db: bool,
}

async fn rollback(
    Extension(user): Extension<User>,
    Extension(updater): Extension<Updater>,
    input: Result<Json<RollbackInput>, JsonRejection>,
) -> ApiResult<(StatusCode, Json<Info>)> {
    require_admin(&user)?;
    let Json(input) = input?;
    updater.start_rollback(input.restore_db)?;
    tracing::warn!(
        user = %user.username,
        restore_db = input.restore_db,
        "Volta para a versão anterior iniciada"
    );
    Ok((StatusCode::ACCEPTED, Json(updater.info()?)))
}
