//! Variáveis de ambiente de projeto e da instalação.

use crate::infra::db::Db;
use crate::infra::http::{ApiError, ApiResult, AppState, write_lock};
use crate::integrations::SECRET_MASK;
use crate::pipelines::EnvVar;
use crate::pipelines::env::{
    EnvScope, keep_persisted, normalize_env, retained_env, retained_value,
};
use crate::users::{User, api::require_admin};
use anyhow::Result;
use axum::extract::{State, rejection::JsonRejection};
use axum::routing::get;
use axum::{Extension, Json, Router};
use rusqlite::OptionalExtension;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;

#[derive(Deserialize, Serialize)]
struct EnvSettings {
    env: Vec<EnvVar>,
}

pub(super) fn routes() -> Router<AppState> {
    Router::new().route("/settings/env", get(get_env).put(put_env))
}

async fn get_env(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
) -> ApiResult<Json<EnvSettings>> {
    require_admin(&user)?;
    let mut env = state.db.global_env()?;
    mask_env(&mut env);
    Ok(Json(EnvSettings { env }))
}

async fn put_env(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    input: Result<Json<EnvSettings>, JsonRejection>,
) -> ApiResult<Json<EnvSettings>> {
    require_admin(&user)?;
    let Json(input) = input?;
    let _guard = write_lock()?;
    let mut env = prepare_env(input.env, &state.db.global_env()?, EnvScope::Global)?;
    state.db.set_global_env(&env)?;
    mask_env(&mut env);
    Ok(Json(EnvSettings { env }))
}

impl Db {
    pub(crate) fn global_env(&self) -> Result<Vec<EnvVar>> {
        let stored: Option<String> = self
            .lock()?
            .query_row(
                "SELECT value FROM settings WHERE key = 'global_env'",
                [],
                |row| row.get(0),
            )
            .optional()?;
        Ok(serde_json::from_str(stored.as_deref().unwrap_or("[]"))?)
    }

    pub(crate) fn set_global_env(&self, env: &[EnvVar]) -> Result<()> {
        self.lock()?.execute(
            "INSERT INTO settings (key, value) VALUES ('global_env', ?1)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            [serde_json::to_string(env)?],
        )?;
        Ok(())
    }
}

pub(super) fn mask_env(env: &mut [EnvVar]) {
    for var in env.iter_mut().filter(|var| var.secret) {
        var.value = SECRET_MASK.into();
    }
}

pub(super) fn prepare_env(
    mut env: Vec<EnvVar>,
    previous: &[EnvVar],
    scope: EnvScope,
) -> ApiResult<Vec<EnvVar>> {
    normalize_env(&mut env, previous, scope)?;
    let mut keys = HashSet::new();
    for (i, var) in env.iter_mut().enumerate() {
        let error = |msg: String| ApiError::field(format!("env.{i}.key"), msg);
        if var.key.trim().is_empty() {
            if var.value.is_empty() {
                continue;
            }
            return Err(error("Informe o nome da variável".into()));
        }
        let normalized = var.key.to_ascii_uppercase();
        let saved = previous
            .iter()
            .find(|saved| saved.key.eq_ignore_ascii_case(&var.key));
        if saved.is_none() {
            let mut bytes = var.key.bytes();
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
            return Err(error(format!("Variável repetida: {}", var.key)));
        }
        if let Some(saved) = retained_env(var, previous, scope) {
            var.value = retained_value(var, saved);
        }
        keep_persisted(var, saved.filter(|_| scope != EnvScope::Global));
    }
    env.retain(|var| !var.key.trim().is_empty());
    Ok(env)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::infra::db::test_support::{test_db, user_input};
    use crate::infra::events::Events;
    use crate::infra::http::router;
    use crate::runs::runner::Runner;
    use crate::users::password::token_hash;
    use reqwest::Method;
    use serde_json::{Value, json};

    #[tokio::test]
    async fn settings_env_requires_admin_and_preserves_secrets() {
        let db = test_db();
        let member = db
            .create_user(&user_input("member", "Membro"), "hash")
            .unwrap();
        db.create_session(
            member.id,
            &token_hash("member-session"),
            "2999-01-01T00:00:00Z",
        )
        .unwrap();
        let events = Events::new();
        let app = router(AppState {
            db: db.clone(),
            runner: Runner::new(db.clone(), events.clone()),
            events,
            token: Some("admin-token".into()),
            data_dir: Default::default(),
            setup_code: None,
            running: Default::default(),
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}/api", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let http = reqwest::Client::new();
        let admin = |method, path: &str| {
            http.request(method, format!("{base}{path}"))
                .bearer_auth("admin-token")
        };
        let path = "/settings/env";
        for method in [Method::GET, Method::PUT] {
            let member = http
                .request(method, format!("{base}{path}"))
                .header("Cookie", "deployer_session=member-session")
                .json(&json!({"env": []}))
                .send()
                .await
                .unwrap();
            assert_eq!(member.status(), 403);
        }

        let initial = admin(Method::GET, path).send().await.unwrap();
        assert_eq!(initial.status(), 200);
        assert_eq!(initial.json::<Value>().await.unwrap(), json!({"env": []}));

        let bad = admin(Method::PUT, path)
            .json(&json!({"env": [
                {"key": "", "value": "", "secret": false},
                {"key": "deployer_RESERVED", "value": "x", "secret": false}
            ]}))
            .send()
            .await
            .unwrap();
        assert_eq!(bad.status(), 400);
        assert_eq!(bad.json::<Value>().await.unwrap()["field"], "env.1.key");

        let input = json!({"env": [{"key": "TOKEN", "value": "segredo-salvo", "secret": true}]});
        let saved = admin(Method::PUT, path).json(&input).send().await.unwrap();
        assert_eq!(saved.status(), 200);
        let masked = saved.json::<Value>().await.unwrap();
        assert_eq!(masked["env"][0]["value"], SECRET_MASK);
        let fetched = admin(Method::GET, path).send().await.unwrap();
        assert_eq!(fetched.json::<Value>().await.unwrap(), masked);
        let updated = admin(Method::PUT, path).json(&masked).send().await.unwrap();
        assert_eq!(updated.status(), 200);
        assert_eq!(db.global_env().unwrap()[0].value, "segredo-salvo");
        let renamed = admin(Method::PUT, path)
            .json(&json!({"env": [{
                "key": "token",
                "value": SECRET_MASK,
                "secret": true
            }]}))
            .send()
            .await
            .unwrap();
        assert_eq!(renamed.status(), 200);
        assert_eq!(db.global_env().unwrap()[0].key, "token");
        assert_eq!(db.global_env().unwrap()[0].value, "segredo-salvo");

        let project = admin(Method::POST, "/projects")
            .json(&json!({"name": "Projeto", "env": input["env"]}))
            .send()
            .await
            .unwrap();
        assert_eq!(project.status(), 201);
        let project = project.json::<Value>().await.unwrap();
        assert_eq!(project["env"][0]["value"], SECRET_MASK);
        let id = project["id"].as_i64().unwrap();
        let path = format!("/projects/{id}");
        let updated = admin(Method::PUT, &path)
            .json(&json!({"name": "Renomeado"}))
            .send()
            .await
            .unwrap();
        assert_eq!(updated.status(), 200);
        assert_eq!(
            updated.json::<Value>().await.unwrap()["env"],
            project["env"]
        );
        assert_eq!(
            db.get_project(id).unwrap().unwrap().env[0].value,
            "segredo-salvo"
        );
        let listed = admin(Method::GET, "/projects").send().await.unwrap();
        assert_eq!(
            listed.json::<Value>().await.unwrap()[0]["env"],
            project["env"]
        );
        server.abort();
    }
}
