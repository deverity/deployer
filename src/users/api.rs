//! Rotas de login (publicas) e de usuarios (admin).

use crate::infra::Id;
use crate::infra::db::Db;
use crate::infra::http::{ApiError, ApiResult, AppState, write_lock};
use crate::infra::proxy;
use crate::users::password as auth;
use crate::users::session::*;
use crate::users::{Role, User, UserInput};
use anyhow::Result;
use axum::extract::rejection::{JsonRejection, PathRejection};
use axum::extract::{ConnectInfo, Path, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Extension, Json, Router};
use serde::Deserialize;
use serde_json::json;
use std::collections::HashMap;
use std::net::{IpAddr, Ipv6Addr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::{Mutex as AsyncMutex, Semaphore};
use tokio::time::Instant;

static PASSWORD_SLOTS: Semaphore = Semaphore::const_new(4);
const LOGIN_WINDOW: Duration = Duration::from_secs(300);
/// Falhas por nome e IP na janela (exista a conta ou nao).
const MAX_LOGIN_FAILURES: u8 = 5;
/// Falhas por nome na janela, de qualquer IP (exista a conta ou nao).
const MAX_ACCOUNT_FAILURES: u8 = 50;
/// Falhas por IP na janela, somando todos os nomes (freia quem testa uma senha em muitos nomes).
pub(crate) const MAX_IP_FAILURES: u8 = 30;
/// Teto de contadores em memoria; acima dele os mais antigos sem uso sao descartados.
const MAX_ATTEMPT_ENTRIES: usize = 10_000;

type AccountAttempts = Arc<AsyncMutex<Failures>>;
type LoginAttempts = Arc<Mutex<AttemptCounters>>;

/// Contadores de falha de login. Nomes inexistentes tem contadores proprios, como os existentes:
/// o 429 nao pode revelar quais usuarios existem.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum AttemptKey {
    /// Nome normalizado (vazio se invalido) e IP do cliente.
    Pair(String, IpAddr),
    /// Nome normalizado, de qualquer IP.
    Account(String),
    /// IP do cliente, somando todos os nomes.
    Ip(IpAddr),
}

#[derive(Default)]
struct AttemptCounters {
    entries: HashMap<AttemptKey, AccountAttempts>,
    last_cleanup: Option<Instant>,
}

impl AttemptCounters {
    fn counter(&mut self, key: AttemptKey, now: Instant, cap: usize) -> AccountAttempts {
        if let Some(counter) = self.entries.get(&key) {
            return counter.clone();
        }
        if self.entries.len() >= cap
            || self
                .last_cleanup
                .is_none_or(|last| now.duration_since(last) >= LOGIN_WINDOW)
        {
            self.entries.retain(|_, counter| {
                Arc::strong_count(counter) > 1 || !counter.try_lock().is_ok_and(|f| f.expired(now))
            });
            self.last_cleanup = Some(now);
        }
        if self.entries.len() >= cap {
            // Libera 10% de uma vez para nao ordenar a cada nome novo durante um ataque.
            self.evict_oldest(cap - cap / 10);
        }
        self.entries.entry(key).or_default().clone()
    }

    /// Descarta os contadores sem uso mais antigos (primeira falha mais antiga) ate sobrar `keep`.
    fn evict_oldest(&mut self, keep: usize) {
        let mut idle: Vec<(Option<Instant>, AttemptKey)> = self
            .entries
            .iter()
            .filter(|(_, counter)| Arc::strong_count(counter) == 1)
            .filter_map(|(key, counter)| Some((counter.try_lock().ok()?.first, key.clone())))
            .collect();
        idle.sort_by_key(|(first, _)| *first);
        let excess = self.entries.len().saturating_sub(keep);
        for (_, key) in idle.into_iter().take(excess) {
            self.entries.remove(&key);
        }
    }
}

#[derive(Clone, Copy, Default)]
struct Failures {
    first: Option<Instant>,
    count: u8,
}

impl Failures {
    fn expired(&self, now: Instant) -> bool {
        self.first
            .is_none_or(|first| now.duration_since(first) >= LOGIN_WINDOW)
    }

    fn check(&mut self, now: Instant, limit: u8) -> ApiResult<()> {
        if self.expired(now) {
            *self = Self::default();
        }
        if self.count >= limit {
            return Err(too_many_attempts());
        }
        Ok(())
    }

    fn record(&mut self, now: Instant) {
        self.first.get_or_insert(now);
        self.count += 1;
    }

    /// Desfaz uma falha reservada na janela `window` (login deu certo).
    fn forget(&mut self, window: Option<Instant>) {
        if self.first == window {
            self.count = self.count.saturating_sub(1);
        }
    }
}

fn too_many_attempts() -> ApiError {
    ApiError::new(
        StatusCode::TOO_MANY_REQUESTS,
        "Muitas tentativas. Tente de novo em alguns minutos.".into(),
    )
}

fn login_counter(attempts: &LoginAttempts, key: AttemptKey) -> ApiResult<AccountAttempts> {
    let mut attempts = attempts
        .lock()
        .map_err(|_| anyhow::anyhow!("falha ao obter lock das tentativas de login"))?;
    Ok(attempts.counter(key, Instant::now(), MAX_ATTEMPT_ENTRIES))
}

/// IPv6 conta por /64 (uma rede local tem milhoes de enderecos); IPv4, pelo endereco.
fn ip_bucket(ip: IpAddr) -> IpAddr {
    match ip.to_canonical() {
        IpAddr::V6(v6) => IpAddr::V6(Ipv6Addr::from(u128::from(v6) & !u128::from(u64::MAX))),
        v4 => v4,
    }
}

pub(crate) fn public_routes() -> Router<AppState> {
    Router::new()
        .route("/auth/status", get(auth_status))
        .route("/auth/setup", post(setup))
        .route("/auth/login", post(login))
        .route("/auth/logout", post(logout))
        .route("/auth/password", post(change_password))
        .method_not_allowed_fallback(crate::infra::http::method_not_allowed)
        .layer(Extension(LoginAttempts::default()))
}

pub(crate) fn routes() -> Router<AppState> {
    Router::new()
        .route("/users", get(list_users).post(create_user))
        .route(
            "/users/{id}",
            axum::routing::put(update_user).delete(delete_user),
        )
}

async fn auth_status(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> ApiResult<Json<serde_json::Value>> {
    Ok(Json(json!({
        "needs_setup": state.db.count_users()? == 0,
        "user": session(&state.db, &headers)?.map(|(user, _)| user),
    })))
}

#[derive(Deserialize)]
struct SetupInput {
    username: String,
    name: String,
    password: String,
}

async fn hash_password(password: String) -> ApiResult<String> {
    auth::validate_password(&password).map_err(|err| ApiError::bad_request(&err))?;
    let permit = PASSWORD_SLOTS
        .acquire()
        .await
        .map_err(anyhow::Error::from)?;
    Ok(tokio::task::spawn_blocking(move || {
        let _permit = permit;
        auth::hash_password(&password)
    })
    .await
    .map_err(anyhow::Error::from)??)
}

async fn verify_password(password: String, hash: String) -> ApiResult<bool> {
    let permit = PASSWORD_SLOTS
        .acquire()
        .await
        .map_err(anyhow::Error::from)?;
    Ok(tokio::task::spawn_blocking(move || {
        let _permit = permit;
        auth::verify_password(&password, &hash)
    })
    .await
    .map_err(anyhow::Error::from)?)
}

pub(crate) fn conflict(message: &str) -> ApiError {
    ApiError::new(StatusCode::CONFLICT, message.into())
}

fn ensure_setup_available(db: &Db) -> ApiResult<()> {
    if db.count_users()? != 0 {
        return Err(conflict("configuracao inicial ja realizada"));
    }
    Ok(())
}

async fn setup(
    State(state): State<AppState>,
    secure: Option<Extension<SecureSessionCookie>>,
    headers: HeaderMap,
    input: Result<Json<SetupInput>, JsonRejection>,
) -> ApiResult<Response> {
    ensure_setup_available(&state.db)?;
    crate::setup::api::setup_guard(&state, &headers, true)?;
    let Json(input) = input?;
    let user = UserInput {
        username: normalized(&input.username)?,
        name: input.name,
        role: Role::Admin,
        active: true,
        password: None,
    };
    let hash = hash_password(input.password).await?;
    let _guard = write_lock()?;
    ensure_setup_available(&state.db)?;
    let user = state
        .db
        .create_user(&user, &hash)
        .map_err(user_write_error)?;
    crate::setup::remove_code_file(&state.data_dir);
    signed_in(&state.db, user, StatusCode::CREATED, secure_cookie(secure))
}

#[derive(Deserialize)]
struct LoginInput {
    username: String,
    password: String,
}

async fn login(
    State(state): State<AppState>,
    Extension(attempts): Extension<LoginAttempts>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    secure: Option<Extension<SecureSessionCookie>>,
    headers: HeaderMap,
    input: Result<Json<LoginInput>, JsonRejection>,
) -> ApiResult<Response> {
    let Json(input) = input?;
    let started = Instant::now();
    let (trusted, _) = proxy::parse_list(&state.running.trusted_proxies.value);
    let client = proxy::client_ip(peer.ip(), &headers, &trusted);
    let ip = ip_bucket(client);
    let username = auth::normalize_username(&input.username).ok();
    let account = match username.as_deref() {
        Some(username) => state.db.get_user_for_login(username)?,
        None => None,
    };

    // Teto por IP antes de criar os contadores do nome (limita a memoria por IP).
    let ip_attempts = login_counter(&attempts, AttemptKey::Ip(ip))?;
    let ip_window = {
        let mut failures = ip_attempts.lock().await;
        let now = Instant::now();
        failures.check(now, MAX_IP_FAILURES)?;
        failures.record(now);
        if failures.count == MAX_IP_FAILURES {
            let hint = if trusted.is_empty() && (client.is_loopback() || is_private(client)) {
                "; se o deployer esta atras de proxy reverso, configure trusted_proxies"
            } else {
                ""
            };
            tracing::warn!("login: {client} atingiu o limite de falhas por IP{hint}");
        }
        failures.first
    };

    // Mesmos contadores para nomes existentes e inexistentes.
    let name = username.unwrap_or_default();
    let pair = login_counter(&attempts, AttemptKey::Pair(name.clone(), ip))?;
    let account_attempts = login_counter(&attempts, AttemptKey::Account(name))?;
    let mut failures = pair.lock().await;
    failures.check(Instant::now(), MAX_LOGIN_FAILURES)?;
    let mut account_failures = account_attempts.lock().await;
    let now = Instant::now();
    account_failures.check(now, MAX_ACCOUNT_FAILURES)?;
    let previous_account_failures = *account_failures;
    account_failures.record(now);
    // Reserva a tentativa antes do Argon2, mesmo se o cliente desconectar.
    failures.record(now);
    if let Some((user, hash)) = account
        && user.active
        && verify_password(input.password, hash.clone()).await?
    {
        let response = {
            let _guard = write_lock()?;
            match state.db.get_user_for_login(&user.username)? {
                Some((current, current_hash))
                    if current.id == user.id && current.active && current_hash == hash =>
                {
                    Some(signed_in(
                        &state.db,
                        current,
                        StatusCode::OK,
                        secure_cookie(secure),
                    )?)
                }
                _ => None,
            }
        };
        if let Some(response) = response {
            *failures = Failures::default();
            *account_failures = previous_account_failures;
            ip_attempts.lock().await.forget(ip_window);
            return Ok(response);
        }
    }
    drop(account_failures);
    drop(failures);
    tokio::time::sleep_until(started + Duration::from_secs(1)).await;
    Err(ApiError::new(
        StatusCode::UNAUTHORIZED,
        "Usuário ou senha inválidos".into(),
    ))
}

fn is_private(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => v4.is_private() || v4.is_link_local(),
        // fc00::/7 (rede local unica)
        IpAddr::V6(v6) => v6.segments()[0] & 0xfe00 == 0xfc00,
    }
}

fn secure_cookie(secure: Option<Extension<SecureSessionCookie>>) -> bool {
    secure.is_some_and(|Extension(config)| config.0)
}

async fn logout(
    State(state): State<AppState>,
    secure: Option<Extension<SecureSessionCookie>>,
    headers: HeaderMap,
) -> ApiResult<Response> {
    let _guard = write_lock()?;
    let (_, hash) = require_session(&state.db, &headers)?;
    state.db.delete_session(&hash)?;
    Ok((
        StatusCode::NO_CONTENT,
        [(
            header::SET_COOKIE,
            session_cookie("", 0, secure_cookie(secure)),
        )],
    )
        .into_response())
}

#[derive(Deserialize)]
struct PasswordInput {
    current: String,
    new: String,
}

async fn change_password(
    State(state): State<AppState>,
    headers: HeaderMap,
    input: Result<Json<PasswordInput>, JsonRejection>,
) -> ApiResult<StatusCode> {
    let (user, session_hash) = require_session(&state.db, &headers)?;
    let Json(input) = input?;
    let (_, old_hash) = state
        .db
        .get_user_for_login(&user.username)?
        .ok_or_else(ApiError::unauthorized)?;
    if !verify_password(input.current, old_hash.clone()).await? {
        return Err(ApiError::new(
            StatusCode::UNAUTHORIZED,
            "Senha atual invalida".into(),
        ));
    }
    let hash = hash_password(input.new).await?;
    let _guard = write_lock()?;
    let (current, _) = require_session(&state.db, &headers)?;
    if !state
        .db
        .get_user_for_login(&current.username)?
        .is_some_and(|(current, hash)| current.id == user.id && hash == old_hash)
    {
        return Err(ApiError::unauthorized());
    }
    state.db.set_password(user.id, &hash, Some(&session_hash))?;
    Ok(StatusCode::NO_CONTENT)
}

pub(crate) fn require_admin(user: &User) -> ApiResult<()> {
    if user.role != Role::Admin {
        return Err(ApiError::new(StatusCode::FORBIDDEN, "Sem permissao".into()));
    }
    Ok(())
}

fn normalized(username: &str) -> ApiResult<String> {
    auth::normalize_username(username).map_err(|err| ApiError::bad_request(&err))
}

fn user_write_error(error: anyhow::Error) -> ApiError {
    let message = error.to_string();
    if message.contains("ja existe") {
        return conflict(&message);
    }
    error.into()
}

fn existing_user(db: &Db, id: Id) -> ApiResult<User> {
    db.get_user(id)?
        .ok_or_else(|| ApiError::not_found("usuario nao encontrado"))
}

fn ensure_other_admin(db: &Db, user: &User) -> ApiResult<()> {
    if user.active
        && user.role == Role::Admin
        && !db
            .list_users()?
            .iter()
            .any(|other| other.id != user.id && other.active && other.role == Role::Admin)
    {
        return Err(conflict("o sistema precisa de um administrador ativo"));
    }
    Ok(())
}

async fn list_users(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
) -> ApiResult<Json<Vec<User>>> {
    require_admin(&user)?;
    Ok(Json(state.db.list_users()?))
}

async fn create_user(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    input: Result<Json<UserInput>, JsonRejection>,
) -> ApiResult<(StatusCode, Json<User>)> {
    require_admin(&user)?;
    let Json(mut input) = input?;
    input.username = normalized(&input.username)?;
    let hash = hash_password(input.password.take().unwrap_or_default()).await?;
    let _guard = write_lock()?;
    let created = state
        .db
        .create_user(&input, &hash)
        .map_err(user_write_error)?;
    Ok((StatusCode::CREATED, Json(created)))
}

async fn update_user(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    id: Result<Path<Id>, PathRejection>,
    headers: HeaderMap,
    input: Result<Json<UserInput>, JsonRejection>,
) -> ApiResult<Json<User>> {
    require_admin(&user)?;
    let Path(id) = id?;
    existing_user(&state.db, id)?;
    let Json(mut input) = input?;
    input.username = normalized(&input.username)?;
    let hash = match input
        .password
        .take()
        .filter(|password| !password.is_empty())
    {
        Some(password) => Some(hash_password(password).await?),
        None => None,
    };
    let _guard = write_lock()?;
    let keep_session = if user.id != 0 {
        let (current, session_hash) = require_session(&state.db, &headers)?;
        if current.id != user.id {
            return Err(ApiError::unauthorized());
        }
        require_admin(&current)?;
        (current.id == id).then_some(session_hash)
    } else {
        None
    };
    let target = existing_user(&state.db, id)?;
    if !input.active || input.role != Role::Admin {
        ensure_other_admin(&state.db, &target)?;
    }
    let updated = state
        .db
        .update_user(id, &input, hash.as_deref(), keep_session.as_deref())
        .map_err(user_write_error)?
        .ok_or_else(|| ApiError::not_found("usuario nao encontrado"))?;
    Ok(Json(updated))
}

async fn delete_user(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    id: Result<Path<Id>, PathRejection>,
) -> ApiResult<StatusCode> {
    require_admin(&user)?;
    let Path(id) = id?;
    let _guard = write_lock()?;
    let target = existing_user(&state.db, id)?;
    if target.id == user.id {
        return Err(conflict("nao pode apagar a si mesmo"));
    }
    ensure_other_admin(&state.db, &target)?;
    if !state.db.delete_user(id)? {
        return Err(ApiError::not_found("usuario nao encontrado"));
    }
    Ok(StatusCode::NO_CONTENT)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn limite_de_login_expira_apos_cinco_minutos() {
        let mut failures = Failures::default();
        let now = Instant::now();
        for _ in 0..MAX_LOGIN_FAILURES {
            assert!(failures.check(now, MAX_LOGIN_FAILURES).is_ok());
            failures.record(now);
        }
        assert!(
            failures
                .check(
                    now + LOGIN_WINDOW - Duration::from_secs(1),
                    MAX_LOGIN_FAILURES
                )
                .is_err()
        );
        assert!(
            failures
                .check(now + LOGIN_WINDOW, MAX_LOGIN_FAILURES)
                .is_ok()
        );
        assert_eq!(failures.count, 0);
    }

    #[test]
    fn sucesso_desfaz_so_a_falha_da_mesma_janela() {
        let now = Instant::now();
        let mut failures = Failures::default();
        failures.record(now);
        failures.record(now);
        let window = failures.first;
        failures.forget(window);
        assert_eq!(failures.count, 1);
        failures.forget(Some(now + LOGIN_WINDOW));
        assert_eq!(failures.count, 1);
        let mut empty = Failures::default();
        empty.forget(None);
        assert_eq!(empty.count, 0);
    }

    #[test]
    fn ipv6_conta_por_rede_64() {
        let ip = |text: &str| text.parse::<IpAddr>().unwrap();
        assert_eq!(ip_bucket(ip("2001:db8:1:2:aaaa::1")), ip("2001:db8:1:2::"));
        assert_eq!(
            ip_bucket(ip("2001:db8:1:2:ffff::9")),
            ip_bucket(ip("2001:db8:1:2::1"))
        );
        assert_ne!(
            ip_bucket(ip("2001:db8:1:3::1")),
            ip_bucket(ip("2001:db8:1:2::1"))
        );
        assert_eq!(ip_bucket(ip("::ffff:10.0.0.1")), ip("10.0.0.1"));
        assert_eq!(ip_bucket(ip("10.0.0.1")), ip("10.0.0.1"));
    }

    #[tokio::test]
    async fn contadores_tem_teto_e_descartam_os_mais_antigos() {
        let ip: IpAddr = "10.0.0.1".parse().unwrap();
        let key = |name: &str| AttemptKey::Pair(name.into(), ip);
        let mut counters = AttemptCounters::default();
        let start = Instant::now();
        // Mesma chave devolve o mesmo contador.
        let first = counters.counter(key("a"), start, 10);
        assert!(Arc::ptr_eq(&first, &counters.counter(key("a"), start, 10)));
        first.lock().await.record(start);
        // Contador em uso (fora do mapa) nunca e descartado.
        let busy = counters.counter(key("ocupado"), start, 10);
        for index in 1..=8u64 {
            let at = start + Duration::from_secs(index);
            counters
                .counter(key(&format!("n{index}")), at, 10)
                .lock()
                .await
                .record(at);
        }
        assert_eq!(counters.entries.len(), 10);
        drop(first);
        // Cheio: libera ate 9 e entra o novo (o "a" e o mais antigo sem uso).
        let at = start + Duration::from_secs(20);
        drop(counters.counter(key("novo"), at, 10));
        assert_eq!(counters.entries.len(), 10);
        assert!(!counters.entries.contains_key(&key("a")));
        assert!(counters.entries.contains_key(&key("ocupado")));
        assert!(counters.entries.contains_key(&key("n1")));
        assert!(counters.entries.contains_key(&key("novo")));
        drop(busy);
        // Contadores vencidos saem na limpeza, mesmo abaixo do teto.
        let later = start + LOGIN_WINDOW + Duration::from_secs(30);
        drop(counters.counter(key("depois"), later, 10));
        assert_eq!(
            counters.entries.keys().cloned().collect::<Vec<_>>(),
            [key("depois")]
        );
    }
}
