//! Sessao por cookie e token de automacao (Bearer): o middleware que protege as rotas /api.

use crate::infra::db::Db;
use crate::infra::http::{ApiError, ApiResult, AppState};
use crate::users::password::{self as auth, SESSION_COOKIE, SESSION_DAYS};
use crate::users::{Role, User};
use axum::Json;
use axum::extract::{Request, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use hmac::{Hmac, Mac};
use sha2::{Digest, Sha256};

pub(crate) fn cookie_token(headers: &HeaderMap) -> Option<&str> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(';'))
        .filter_map(|pair| pair.trim().split_once('='))
        .find_map(|(key, value)| (key == SESSION_COOKIE && !value.is_empty()).then_some(value))
}

pub(crate) fn session(db: &Db, headers: &HeaderMap) -> ApiResult<Option<(User, String)>> {
    let Some(token) = cookie_token(headers) else {
        return Ok(None);
    };
    let hash = auth::token_hash(token);
    Ok(db.session_user(&hash)?.map(|user| (user, hash)))
}

pub(crate) fn require_session(db: &Db, headers: &HeaderMap) -> ApiResult<(User, String)> {
    session(db, headers)?.ok_or_else(ApiError::unauthorized)
}

pub(crate) fn tokens_match(expected: &str, supplied: &str) -> bool {
    let expected = Sha256::digest(expected.as_bytes());
    let supplied = Sha256::digest(supplied.as_bytes());
    // O HMAC verifica tags de tamanho fixo em tempo constante.
    let mac = Hmac::<Sha256>::new_from_slice(&expected).expect("valid HMAC key");
    let supplied = Hmac::<Sha256>::new_from_slice(&supplied).expect("valid HMAC key");
    mac.verify_slice(&supplied.finalize().into_bytes()).is_ok()
}

pub(crate) fn resolve_identity(
    state: &AppState,
    headers: &HeaderMap,
    prefer_admin: bool,
) -> ApiResult<User> {
    let user = match session(&state.db, headers)? {
        Some((user, _)) if !prefer_admin || user.role == Role::Admin => return Ok(user),
        session => session.map(|(user, _)| user),
    };
    let bearer = headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "));
    if !state
        .token
        .as_deref()
        .zip(bearer)
        .is_some_and(|(expected, supplied)| tokens_match(expected, supplied))
    {
        return user.ok_or_else(ApiError::unauthorized);
    }
    Ok(User {
        id: 0,
        username: "api".into(),
        name: "api".into(),
        role: Role::Admin,
        active: true,
        created_at: crate::infra::now(),
    })
}

pub(crate) async fn authenticate(
    State(state): State<AppState>,
    mut request: Request,
    next: Next,
) -> ApiResult<Response> {
    let user = resolve_identity(&state, request.headers(), false)?;
    request.extensions_mut().insert(user);
    Ok(next.run(request).await)
}

#[derive(Clone, Default)]
pub(crate) struct SecureSessionCookie(pub bool);

pub(crate) fn session_cookie(token: &str, max_age: i64, secure: bool) -> String {
    let secure = if secure { "; Secure" } else { "" };
    format!("{SESSION_COOKIE}={token}; HttpOnly; SameSite=Lax; Path=/; Max-Age={max_age}{secure}")
}

pub(crate) fn signed_in(
    db: &Db,
    user: User,
    status: StatusCode,
    secure: bool,
) -> ApiResult<Response> {
    let token = auth::new_session_token()?;
    let expires = (chrono::Local::now() + chrono::Duration::days(SESSION_DAYS))
        .to_rfc3339_opts(chrono::SecondsFormat::Secs, false);
    db.create_session(user.id, &auth::token_hash(&token), &expires)?;
    Ok((
        status,
        [(
            header::SET_COOKIE,
            session_cookie(&token, SESSION_DAYS * 86400, secure),
        )],
        Json(user),
    )
        .into_response())
}
