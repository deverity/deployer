//! Rotas do assistente de configuracao inicial e da administracao da maquina.

use super::config::{self, Effective, FileConfig, MASK, resolve};
use super::{jobs, service, tools};
use crate::infra::http::{ApiError, ApiResult, AppState, method_not_allowed, write_lock};
use crate::infra::proxy::IpNet;
use crate::users::{
    api::require_admin,
    session::{resolve_identity, tokens_match},
};
use axum::extract::{Path as RoutePath, State, rejection::JsonRejection};
use axum::http::{HeaderMap, Method, StatusCode, header};
use axum::routing::{get, post};
use axum::{Extension, Json, Router};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::HashSet;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};

pub(crate) fn routes() -> Router<AppState> {
    Router::new()
        .route(
            "/setup/status",
            get(status).fallback(setup_method_not_allowed),
        )
        .route(
            "/setup/config",
            get(get_config)
                .put(put_config)
                .fallback(setup_method_not_allowed),
        )
        .route(
            "/setup/tools",
            get(get_tools).fallback(setup_method_not_allowed),
        )
        .route(
            "/setup/tools/{id}/install",
            post(install).fallback(setup_method_not_allowed),
        )
        .route(
            "/setup/jobs/{job}",
            get(get_job).fallback(setup_method_not_allowed),
        )
        .route(
            "/setup/service",
            get(get_service).fallback(setup_method_not_allowed),
        )
        .layer(Extension(jobs::Jobs::default()))
        .method_not_allowed_fallback(method_not_allowed)
}

fn require_setup_code(state: &AppState, headers: &HeaderMap) -> ApiResult<()> {
    let supplied = headers
        .get("x-setup-code")
        .and_then(|value| value.to_str().ok());
    if state
        .setup_code
        .as_deref()
        .zip(supplied)
        .is_some_and(|(expected, supplied)| {
            let normalized: String = supplied
                .chars()
                .filter(|ch| *ch != '-' && !ch.is_ascii_whitespace())
                .map(|ch| ch.to_ascii_uppercase())
                .collect();
            tokens_match(expected, &normalized)
        })
    {
        return Ok(());
    }
    Err(ApiError(
        StatusCode::FORBIDDEN,
        "codigo de instalacao invalido".into(),
        Some("setup_code".into()),
    ))
}

pub(crate) fn setup_guard(
    state: &AppState,
    headers: &HeaderMap,
    needs_setup: bool,
) -> ApiResult<()> {
    if needs_setup {
        require_setup_code(state, headers)
    } else {
        require_admin(&resolve_identity(state, headers, true)?)
    }
}

fn require_json(headers: &HeaderMap) -> ApiResult<()> {
    let mut types = headers.get_all(header::CONTENT_TYPE).iter();
    let is_json = types
        .next()
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| {
            value
                .split(';')
                .next()
                .unwrap_or_default()
                .trim()
                .eq_ignore_ascii_case("application/json")
        });
    if is_json && types.next().is_none() {
        return Ok(());
    }
    Err(ApiError::new(
        StatusCode::UNSUPPORTED_MEDIA_TYPE,
        "Content-Type deve ser application/json".into(),
    ))
}

async fn status(State(state): State<AppState>, headers: HeaderMap) -> ApiResult<Json<Value>> {
    let needs_setup = state.db.count_users()? == 0;
    // Publica: sem caminhos da maquina. O caminho completo do codigo sai so no log.
    let mut body = json!({ "needs_setup": needs_setup });
    match setup_guard(&state, &headers, needs_setup) {
        Ok(()) => {
            let host =
                tools::Host::detect(&tools::process_dirs(&state.running.extra_path.value)).await;
            body["platform"] = json!(std::env::consts::OS);
            body["package_manager"] = json!(host.manager);
            body["can_elevate"] = json!(host.can_elevate);
            body["data_dir"] = json!(&state.data_dir);
            body["config_path"] = json!(config::config_path(&state.data_dir));
            body["version"] = json!(env!("CARGO_PKG_VERSION"));
        }
        Err(error) if matches!(error.0, StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN) => {}
        Err(error) => return Err(error),
    }
    Ok(Json(body))
}

async fn get_tools(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> ApiResult<Json<Vec<tools::ToolInfo>>> {
    setup_guard(&state, &headers, state.db.count_users()? == 0)?;
    Ok(Json(
        tools::detect(&tools::process_dirs(&state.running.extra_path.value)).await,
    ))
}

async fn install(
    State(state): State<AppState>,
    Extension(jobs): Extension<jobs::Jobs>,
    RoutePath(id): RoutePath<String>,
    headers: HeaderMap,
    input: Result<Json<Value>, JsonRejection>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    setup_guard(&state, &headers, state.db.count_users()? == 0)?;
    require_json(&headers)?;
    let Json(input) = input?;
    if !input.as_object().is_some_and(serde_json::Map::is_empty) {
        return Err(ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "informe um objeto JSON vazio".into(),
        ));
    }
    let tool = tools::CATALOG
        .iter()
        .find(|tool| tool.id == id)
        .ok_or_else(|| ApiError::not_found("ferramenta desconhecida"))?;
    let host = tools::Host::detect(&tools::process_dirs(&state.running.extra_path.value)).await;
    let conflict = |message: &str| ApiError::new(StatusCode::CONFLICT, message.into());
    let manager = host
        .manager
        .ok_or_else(|| conflict("nenhum gerenciador de pacotes encontrado"))?;
    let steps = host
        .steps(tool)
        .ok_or_else(|| conflict("a ferramenta requer instalacao manual"))?;
    if !host.can_elevate {
        return Err(conflict(
            "instalacao requer permissao de administrador ou root sem senha",
        ));
    }
    let _guard = write_lock()?;
    setup_guard(&state, &headers, state.db.count_users()? == 0)?;
    let job = jobs.start(
        tool.id,
        steps,
        matches!(manager, tools::Manager::Apt),
        jobs::TIMEOUT,
    )?;
    Ok((StatusCode::ACCEPTED, Json(json!({ "job": job }))))
}

async fn get_job(
    State(state): State<AppState>,
    Extension(jobs): Extension<jobs::Jobs>,
    RoutePath(id): RoutePath<String>,
    headers: HeaderMap,
) -> ApiResult<Json<jobs::Job>> {
    setup_guard(&state, &headers, state.db.count_users()? == 0)?;
    jobs.get(&id)
        .map(Json)
        .ok_or_else(|| ApiError::not_found("job desconhecido"))
}

async fn get_service(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> ApiResult<Json<service::Service>> {
    setup_guard(&state, &headers, state.db.count_users()? == 0)?;
    Ok(Json(service::generate(&state.data_dir).await?))
}

#[derive(Deserialize, Serialize)]
struct ConfigForm {
    addr: String,
    public_url: String,
    token: String,
    extra_path: Vec<String>,
    /// Ausente (cliente antigo) mantem o valor salvo.
    #[serde(default)]
    trusted_proxies: Option<Vec<String>>,
}

impl ConfigForm {
    fn from_file(file: &FileConfig) -> Self {
        let mut values = resolve(file, &|_| None);
        values.mask_secrets();
        Self {
            addr: values.addr.value,
            public_url: values.public_url.value,
            token: values.token.value,
            extra_path: values.extra_path.value,
            trusted_proxies: Some(values.trusted_proxies.value),
        }
    }

    fn validate(self, previous: FileConfig) -> ApiResult<FileConfig> {
        self.addr
            .parse::<SocketAddr>()
            .map_err(|_| ApiError::field("addr", "endereco de escuta invalido"))?;
        let public_url = config::normalize_public_url(&self.public_url);
        let url = &public_url;
        if !url.is_empty()
            && (url.chars().any(char::is_whitespace)
                || !["http://", "https://"]
                    .iter()
                    .any(|prefix| url.starts_with(prefix))
                || !reqwest::Url::parse(url).is_ok_and(|parsed| parsed.has_host()))
        {
            return Err(ApiError::field(
                "public_url",
                "informe uma URL http:// ou https:// sem espacos",
            ));
        }
        let token = secret("token", self.token, previous.token)?;
        let mut extra_path = Vec::new();
        let mut seen = HashSet::new();
        for (index, item) in self.extra_path.iter().enumerate() {
            let item = item.trim();
            if item.is_empty() {
                continue;
            }
            if !Path::new(item).is_dir() {
                return Err(ApiError::field(
                    format!("extra_path.{index}"),
                    "pasta inexistente",
                ));
            }
            if std::env::join_paths([item]).is_err() || (cfg!(windows) && item.contains(';')) {
                return Err(ApiError::field(
                    format!("extra_path.{index}"),
                    "pasta com separador de PATH nao suportada",
                ));
            }
            let key = if cfg!(windows) {
                item.to_lowercase()
            } else {
                item.to_owned()
            };
            if seen.insert(key) {
                extra_path.push(item.to_owned());
            }
        }
        let trusted_proxies = match self.trusted_proxies {
            Some(items) => Some(trusted_proxies(&items)?),
            None => previous.trusted_proxies,
        };
        Ok(FileConfig {
            addr: Some(self.addr),
            public_url: Some(public_url),
            token,
            extra_path: Some(extra_path),
            trusted_proxies,
            // Editados na aba Atualizacoes (update/api.rs).
            update_repo: previous.update_repo,
            update_token: previous.update_token,
        })
    }
}

/// IPs ou faixas CIDR validos, sem vazios nem repetidos.
fn trusted_proxies(items: &[String]) -> ApiResult<Vec<String>> {
    let mut valid = Vec::new();
    let mut seen = HashSet::new();
    for (index, item) in items.iter().enumerate() {
        let item = item.trim();
        if item.is_empty() {
            continue;
        }
        let net = IpNet::parse(item).ok_or_else(|| {
            ApiError::field(
                format!("trusted_proxies.{index}"),
                "informe um IP ou uma faixa CIDR (ex.: 127.0.0.1 ou 10.0.0.0/8)",
            )
        })?;
        if seen.insert(net) {
            valid.push(item.to_owned());
        }
    }
    Ok(valid)
}

fn secret(field: &str, value: String, previous: Option<String>) -> ApiResult<Option<String>> {
    if value == MASK {
        return Ok(previous);
    }
    if !value.is_empty() && value.chars().take(16).count() < 16 {
        return Err(ApiError::field(field, "use pelo menos 16 caracteres"));
    }
    Ok(Some(value))
}

#[derive(Serialize)]
struct ConfigResponse {
    file: ConfigForm,
    effective: Effective,
    restart_needed: bool,
    config_path: PathBuf,
}

fn config_response(state: &AppState, file: &FileConfig) -> Json<ConfigResponse> {
    let mut effective = resolve(file, &config::process_env);
    let restart_needed = !effective.same_values(&state.running);
    effective.mask_secrets();
    Json(ConfigResponse {
        file: ConfigForm::from_file(file),
        effective,
        restart_needed,
        config_path: config::config_path(&state.data_dir),
    })
}

async fn get_config(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> ApiResult<Json<ConfigResponse>> {
    setup_guard(&state, &headers, state.db.count_users()? == 0)?;
    Ok(config_response(&state, &config::load(&state.data_dir)?))
}

async fn put_config(
    State(state): State<AppState>,
    headers: HeaderMap,
    input: Result<Json<ConfigForm>, JsonRejection>,
) -> ApiResult<Json<ConfigResponse>> {
    let _guard = write_lock()?;
    setup_guard(&state, &headers, state.db.count_users()? == 0)?;
    require_json(&headers)?;
    let Json(input) = input?;
    let file = config::update(&state.data_dir, |previous| input.validate(previous))?;
    Ok(config_response(&state, &file))
}

async fn setup_method_not_allowed(
    State(state): State<AppState>,
    method: Method,
    headers: HeaderMap,
) -> ApiResult<ApiError> {
    setup_guard(&state, &headers, state.db.count_users()? == 0)?;
    if matches!(method, Method::POST | Method::PUT) {
        require_json(&headers)?;
    }
    Ok(method_not_allowed().await)
}
