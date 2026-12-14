//! API HTTP + interface embutida. Contrato com a interface em ui/src (tipos em ui/src/api/types.ts).
//!
//! ESTATICOS (publicos): GET / (ui/dist/index.html) e /assets/* (ui/dist/assets, cache longo). Fonte em ui/src (Vue).
//!
//! LOGIN (publicas, sem sessao):
//! GET  /api/auth/status           -> { needs_setup: bool, user: User | null }  (needs_setup = nenhum usuario)
//! POST /api/auth/setup            body {username, name, password} -> User (201) + cookie de sessao.
//!                                    Exige X-Setup-Code. So quando nao ha usuarios (senao 409).
//! POST /api/auth/login            body {username, password} -> User + Set-Cookie
//!                                    `deployer_session=<token>; HttpOnly; SameSite=Lax; Path=/; Max-Age=<30d>`.
//!                                    Usuario inexistente, inativo ou senha errada -> 401
//!                                    "Usuario ou senha invalidos" depois de ~1s de espera (dificulta chute).
//!                                    429 acima de 5 falhas por nome e IP, 50 por nome ou 30 por IP em
//!                                    5 min, igual para nome existente ou nao. O IP vem do
//!                                    X-Forwarded-For so quando quem conecta esta em `trusted_proxies`.
//! POST /api/auth/logout           -> 204; apaga a sessao no banco e expira o cookie.
//! POST /api/auth/password         body {current, new} -> 204 (sessao obrigatoria; derruba as OUTRAS sessoes)
//!
//! CONFIGURACAO DA MAQUINA (codigo de instalacao no primeiro acesso; depois, admin):
//! GET  /api/setup/status          -> {needs_setup} (publica, sem caminhos); detalhes se autorizado.
//! GET  /api/setup/config          -> {file, effective, restart_needed, config_path}; segredos mascarados.
//! PUT  /api/setup/config          body file completo em JSON -> mesma resposta do GET; vale apos reiniciar.
//! GET  /api/setup/tools           -> catalogo, deteccao, versoes e opcoes de instalacao.
//! POST /api/setup/tools/{id}/install body {} em JSON -> {job} (202).
//! GET  /api/setup/jobs/{job}      -> status e log da instalacao.
//! GET  /api/setup/service         -> texto e instrucoes de instalacao do servico.
//!
//! ATUALIZACAO (admin; veja update/api.rs): GET /api/update, POST /api/update/check,
//! PUT /api/update/settings, POST /api/update/install, POST /api/update/rollback.
//!
//! AUTENTICACAO das demais rotas /api: cookie `deployer_session` (sessao valida e usuario ativo) OU
//! `Authorization: Bearer <DEPLOYER_TOKEN>` (token de automacao; age como admin, nome "api").
//! Sem nada valido -> 401. Logado sem permissao -> 403 "Sem permissao".
//! Admin: tudo. Membro: so os projetos em `Project.members` (e os pipelines/execucoes deles);
//! membro so le e executa (run, cancel, retry); criar/editar/apagar e so admin.
//!
//! USUARIOS (admin):
//! GET    /api/users               -> [User]
//! POST   /api/users               body UserInput (password obrigatoria) -> User (201)
//! PUT    /api/users/{id}          body UserInput (password vazia mantem) -> User | 404
//! DELETE /api/users/{id}          -> 204 | 404
//!   Regras: nao pode apagar a si mesmo nem deixar o sistema sem admin ativo (409); username
//!   normalizado por auth::normalize_username (400 se invalido; 409 se ja existe); senha validada
//!   por auth::validate_password (400).
//!
//! PROJETOS:
//! GET    /api/projects            -> [Project] (membro: so os seus)
//! POST   /api/projects            (admin) body ProjectInput -> Project (201)
//! GET    /api/projects/{id}       -> Project | 404 (membro de fora: 404)
//! PUT    /api/projects/{id}       (admin) body ProjectInput (description, repo, members e env ausentes
//!                                    mantem o valor salvo) -> Project | 404
//! DELETE /api/projects/{id}       (admin) -> 204 | 404 | 409 se ainda tiver pipelines
//! GET    /api/projects/{id}/activity?before=&limit=&kind=  -> {items, next_before} (pushes do webhook e execucoes; membro so ve o que tem acesso)
//!
//! PIPELINES E EXECUCOES (como antes, agora filtrados por projeto):
//! GET    /api/pipelines?project={id}    -> [Pipeline] (env secreto mascarado; so dos projetos visiveis)
//! POST   /api/pipelines                 (admin) body PipelineInput -> Pipeline (201); project_id inexistente -> 400
//! GET    /api/pipelines/{id}            -> Pipeline | 404
//! PUT    /api/pipelines/{id}            (admin) body PipelineInput -> Pipeline | 404
//! DELETE /api/pipelines/{id}            (admin) -> 204 | 404
//! POST   /api/pipelines/{id}/badge-key  (admin) -> {badge_key} (a URL antiga deixa de valer)
//! POST   /api/pipelines/{id}/resume     (admin) -> Pipeline | 404 | 409 (retoma o disparo automatico pausado)
//! POST   /api/pipelines/{id}/run        -> Run (202)  (trigger "manual", triggered_by = User.name)
//! GET    /api/pipelines/{id}/targets    -> [DeployTarget] (destinos SFTP/Copiar e o ultimo envio)
//! DELETE /api/pipelines/{id}/targets/{t} (admin) -> 204 | 404 ("Enviar tudo na proxima")
//! GET    /api/runs?pipeline={id}&limit= -> [Run] (mais recentes primeiro; limit padrao 50; so visiveis)
//! GET    /api/runs/latest               -> [Run] (mais recente de cada pipeline visivel)
//! GET    /api/runs/{id}                 -> Run | 404
//! POST   /api/runs/{id}/cancel          -> 204 | 404
//! POST   /api/runs/{id}/retry           -> Run (202)  (nova execucao do mesmo pipeline, trigger "retry")
//! GET    /api/runs/{id}/steps/{step}/logs?from={seq} -> [LogLine]
//! GET    /api/runs/{id}/changes         -> Changeset | null (null = pasta sem git ou run ainda nao rodou)
//! GET    /api/runs/{id}/diff?path={p}   -> text/plain com o diff do arquivo `p`; so arquivos que estao
//!                                          no changeset do run (404 nos outros); git roda na pasta do pipeline.
//! GET    /api/events                    -> SSE; cada evento `data: <Event em JSON>`; keep-alive 15s.
//!                                          Membro so recebe eventos de pipelines visiveis (para Log,
//!                                          descobrir o pipeline pelo run_id, com cache por conexao).
//! Recursos de projeto fora do alcance do membro respondem 404 (nao revelam que existem).
//!
//! WEBHOOK (publico, protegido por assinatura):
//! POST   /hooks/{key}            webhook de push do projeto (GitHub, GitLab, Gitea), achado pela chave
//!                                aleatoria `Project.webhook_key` (chave invalida ou desconhecida: 404
//!                                sem ler o corpo). Autentica com `Project.webhook_secret` (HMAC do
//!                                corpo ou `X-Gitlab-Token`, veja pipelines::webhook); sem segredo
//!                                responde 403. Le
//!                                `ref` (refs/heads/<branch>), `after`, `head_commit.message`,
//!                                `pusher.login`, `repository.full_name`; se o projeto define `repo` e o
//!                                push e de outro repositorio, responde 400. Dispara os pipelines OnPush
//!                                daquele branch so desse projeto e responde 200 com as execucoes.
//!
//! BADGE (publico, achado pela chave aleatoria):
//! GET    /badges/{key}.svg?branch=  SVG do ultimo resultado (sem cache); chave invalida ou desconhecida: 404
//!
//! Erros: JSON `{ "error": "mensagem" }` com o status HTTP adequado.
//!
//! SEGURANCA: toda resposta leva `X-Frame-Options: DENY`, `Content-Security-Policy: frame-ancestors
//! 'none'` (o badge mantem a CSP propria), `X-Content-Type-Options: nosniff` e `Referrer-Policy:
//! same-origin`. Em /api, metodo que altera algo vindo de outra origem (`Sec-Fetch-Site` diferente de
//! `same-origin`/`none`, ou `Origin` que nao bate com o Host nem com `public_url`) responde 403;
//! sem esses cabecalhos (curl, Bearer) passa. /hooks e /badges ficam fora dessa checagem.
//!
//! Cada dominio declara as proprias rotas em `<dominio>/api.rs` (`routes()`); aqui elas sao juntadas
//! com o middleware de sessao, os arquivos da interface e o webhook.

use crate::infra::db::Db;
use crate::infra::events::Events;
use crate::runs::runner::Runner;
use crate::{activity, integrations, pipelines, projects, runs, setup, update, users};
use anyhow::Result;
use axum::extract::rejection::{BytesRejection, JsonRejection, PathRejection, QueryRejection};
use axum::extract::{Request, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, Uri, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use reqwest::Url;
use serde_json::json;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

#[derive(Clone)]
pub struct AppState {
    pub db: Db,
    pub events: Events,
    pub runner: Runner,
    /// Token de automacao (Bearer), age como admin. None = so login por usuario.
    pub token: Option<String>,
    pub data_dir: PathBuf,
    pub setup_code: Option<Arc<str>>,
    pub running: Arc<setup::config::Effective>,
}

// Serializa verificacoes e escritas que precisam preservar invariantes entre chamadas ao Db.
static WRITE_LOCK: Mutex<()> = Mutex::new(());

pub(crate) fn write_lock() -> ApiResult<std::sync::MutexGuard<'static, ()>> {
    Ok(write_guard()?)
}

/// Compartilha a serializacao das escritas da API com o runner.
pub(crate) fn write_guard() -> anyhow::Result<std::sync::MutexGuard<'static, ()>> {
    WRITE_LOCK
        .lock()
        .map_err(|_| anyhow::anyhow!("falha ao obter lock da API"))
}

pub fn router(state: AppState) -> Router {
    let api = Router::new()
        .merge(users::api::routes())
        .merge(projects::api::routes())
        .merge(pipelines::api::routes())
        .merge(runs::api::routes())
        .merge(integrations::api::routes())
        .merge(activity::api::routes())
        .merge(update::api::routes())
        .fallback(|| async { ApiError::not_found("rota nao encontrada") })
        .method_not_allowed_fallback(method_not_allowed)
        .layer(middleware::from_fn_with_state(
            state.clone(),
            users::session::authenticate,
        ))
        .merge(users::api::public_routes())
        .merge(setup::api::routes())
        .layer(middleware::from_fn_with_state(state.clone(), same_origin));

    Router::new()
        .route("/", get(ui_index))
        .route("/assets/{*file}", get(ui_asset))
        .route("/hooks/{key}", post(pipelines::webhook::project_webhook))
        .route("/badges/{file}", get(pipelines::badge::pipeline_badge))
        .nest("/api", api)
        .with_state(state)
        .layer(middleware::map_response(security_headers))
}

/// Cabecalhos de seguranca em todas as respostas. Quem ja define o proprio (o badge SVG tem CSP
/// propria para funcionar como `<img>` em README de outro site) mantem o seu.
async fn security_headers(mut response: Response) -> Response {
    let headers = response.headers_mut();
    for (name, value) in [
        (header::X_FRAME_OPTIONS, "DENY"),
        // Sem script-src: o index.html tem um script inline que aplica o tema antes de pintar.
        (header::CONTENT_SECURITY_POLICY, "frame-ancestors 'none'"),
        (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        (header::REFERRER_POLICY, "same-origin"),
    ] {
        headers
            .entry(name)
            .or_insert(HeaderValue::from_static(value));
    }
    response
}

/// Protecao contra CSRF em /api: metodo que altera algo (POST, PUT, PATCH, DELETE...) vindo de
/// outra origem recebe 403. O cookie SameSite=Lax nao barra outra porta nem outro subdominio do
/// mesmo site, e run, cancel, retry e logout nao exigem corpo JSON.
/// - `Sec-Fetch-Site` (navegadores atuais, a pagina nao consegue forjar) decide sozinho:
///   so `same-origin` e `none` passam.
/// - Sem ele, `Origin` precisa bater com o `Host` da requisicao ou com a origem de `public_url`
///   (atras de proxy reverso o Host pode ser o endereco interno).
/// - Sem nenhum dos dois (curl, automacao com Bearer) passa: navegador sempre manda um deles.
async fn same_origin(State(state): State<AppState>, request: Request, next: Next) -> Response {
    if !request.method().is_safe()
        && cross_origin(
            request.headers(),
            request.uri(),
            &state.running.public_url.value,
        )
    {
        return ApiError::new(
            StatusCode::FORBIDDEN,
            "Requisição de outra origem bloqueada".into(),
        )
        .into_response();
    }
    next.run(request).await
}

fn cross_origin(headers: &HeaderMap, uri: &Uri, public_url: &str) -> bool {
    if let Some(site) = headers.get("sec-fetch-site") {
        return !matches!(site.as_bytes(), b"same-origin" | b"none");
    }
    let Some(origin) = headers.get(header::ORIGIN) else {
        return false;
    };
    // `Origin: null` (sandbox, redirecionamento entre sites) e qualquer valor ilegivel bloqueiam.
    let Some(origin) = origin
        .to_str()
        .ok()
        .and_then(|origin| Url::parse(origin).ok())
        .filter(|origin| matches!(origin.scheme(), "http" | "https"))
    else {
        return true;
    };
    let host = headers
        .get(header::HOST)
        .and_then(|host| host.to_str().ok())
        .or_else(|| uri.authority().map(|authority| authority.as_str()));
    // O Host nao traz o esquema (pode haver TLS no proxy): a porta padrao vem do esquema do Origin.
    let same_host = host
        .and_then(|host| Url::parse(&format!("{}://{host}", origin.scheme())).ok())
        .is_some_and(|host| {
            host.host_str() == origin.host_str()
                && host.port_or_known_default() == origin.port_or_known_default()
        });
    let public = Url::parse(public_url).is_ok_and(|public| public.origin() == origin.origin());
    !(same_host || public)
}

// Interface (ui/dist, gerado pelo Vite e embutido pelo build.rs).
include!(concat!(env!("OUT_DIR"), "/ui_assets.rs"));

fn ui_file(path: &str) -> Option<(&'static str, &'static [u8])> {
    UI_ASSETS
        .iter()
        .find(|(name, _, _)| *name == path)
        .map(|(_, mime, bytes)| (*mime, *bytes))
}

async fn ui_index() -> Response {
    match ui_file("index.html") {
        Some((mime, bytes)) => (
            [
                (header::CONTENT_TYPE, mime),
                (header::CACHE_CONTROL, "no-cache"),
            ],
            bytes,
        )
            .into_response(),
        None => ApiError::not_found("interface nao embutida").into_response(),
    }
}

/// Arquivos com hash no nome (o Vite troca o nome quando o conteudo muda): cache longo.
async fn ui_asset(axum::extract::Path(file): axum::extract::Path<String>) -> Response {
    match ui_file(&format!("assets/{file}")) {
        Some((mime, bytes)) => (
            [
                (header::CONTENT_TYPE, mime),
                (header::CACHE_CONTROL, "public, max-age=31536000, immutable"),
            ],
            bytes,
        )
            .into_response(),
        None => ApiError::not_found("arquivo nao encontrado").into_response(),
    }
}

pub(crate) async fn method_not_allowed() -> ApiError {
    ApiError::new(
        StatusCode::METHOD_NOT_ALLOWED,
        "metodo nao permitido".into(),
    )
}

/// Erro da API: status, mensagem e, opcionalmente, o campo do formulario que causou o erro
/// (ex.: `"schedule"`, `"env.2.key"`, `"actions.0.timeout_secs"`). A UI usa o campo para destaca-lo.
/// Resposta: `{"error": "...", "field": "..."}` (`field` so aparece quando existe).
#[derive(Debug)]
pub(crate) struct ApiError(
    pub(crate) StatusCode,
    pub(crate) String,
    pub(crate) Option<String>,
);

impl ApiError {
    pub(crate) fn new(status: StatusCode, message: String) -> Self {
        Self(status, message, None)
    }

    pub(crate) fn not_found(message: &str) -> Self {
        Self::new(StatusCode::NOT_FOUND, message.into())
    }

    pub(crate) fn bad_request(message: &str) -> Self {
        Self::new(StatusCode::BAD_REQUEST, message.into())
    }

    /// 400 apontando o campo do formulario.
    pub(crate) fn field(field: impl Into<String>, message: impl Into<String>) -> Self {
        Self(StatusCode::BAD_REQUEST, message.into(), Some(field.into()))
    }

    pub(crate) fn unauthorized() -> Self {
        Self::new(StatusCode::UNAUTHORIZED, "nao autorizado".into())
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let body = match self.2 {
            Some(field) => json!({ "error": self.1, "field": field }),
            None => json!({ "error": self.1 }),
        };
        (self.0, Json(body)).into_response()
    }
}

impl From<anyhow::Error> for ApiError {
    fn from(error: anyhow::Error) -> Self {
        Self::new(StatusCode::INTERNAL_SERVER_ERROR, error.to_string())
    }
}

macro_rules! extractor_error {
    ($($rejection:ty),+ $(,)?) => {
        $(impl From<$rejection> for ApiError {
            fn from(error: $rejection) -> Self {
                Self::new(error.status(), error.body_text())
            }
        })+
    };
}

extractor_error!(PathRejection, QueryRejection, JsonRejection, BytesRejection);

pub(crate) type ApiResult<T> = Result<T, ApiError>;
