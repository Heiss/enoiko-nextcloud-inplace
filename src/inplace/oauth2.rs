//! Nextcloud's `oauth2` app: registered clients get an authorization code
//! through the browser and exchange it for a Bearer token that works on the
//! Nextcloud surface (decision `inplace/docs/decisions/nc-oauth2.md`).
//!
//! Every grant is backed by an ordinary app password. The access token *is*
//! that app password's plaintext, so a Bearer request is verified, scoped,
//! throttled and audited exactly like a Basic one. The user sees each client
//! in their app password list and can revoke it there, which ends the grant
//! the next time the client refreshes. A refresh mints the next app password
//! and deletes the old one, as Nextcloud rotates its app token.
//!
//! Codes and refresh tokens are the same value at different stages, as in
//! Nextcloud: `hashed_code` is `sha512(code)` and `token_count` is 0 until
//! the code has been exchanged. Using Nextcloud's own hash lets the importer
//! carry grants over unchanged.

use std::collections::HashMap;
use std::sync::Arc;

use axum::Router;
use axum::extract::{Query, RawForm, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use hmac::{Hmac, KeyInit as _, Mac};
use rand_core::{OsRng, RngCore};
use serde_json::json;
use sha2::{Digest, Sha512};
use sqlx::PgPool;
use subtle::ConstantTimeEq;
use uuid::Uuid;

use crate::common::di::AppState;
use crate::domain::errors::{DomainError, ErrorKind};

/// How long a code may wait for its exchange (Nextcloud: 10 minutes).
pub const CODE_TTL_SECS: i64 = 600;
/// Lifetime of an access token (Nextcloud: one hour).
const ACCESS_TTL_SECS: i64 = 3600;

/// Secret hash of a client made here.
const OWN_SECRET: &str = "sha512:";
/// Secret hash of a client taken over from Nextcloud: its HMAC under the
/// instance secret (`inplace.nc_instance`).
const NC_SECRET: &str = "nc-hmac:";

pub fn sha512_hex(s: &str) -> String {
    hex::encode(Sha512::digest(s.as_bytes()))
}

/// `length` characters from `[A-Za-z0-9]`, like Nextcloud's
/// `ISecureRandom::CHAR_ALPHANUMERIC`.
pub fn random_alnum(length: usize) -> String {
    const SET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";
    let mut out = String::with_capacity(length);
    while out.len() < length {
        let mut buf = [0u8; 64];
        OsRng.fill_bytes(&mut buf);
        // 62 * 4 = 248: rejecting 248..=255 keeps the draw uniform.
        for b in buf {
            if b < 248 && out.len() < length {
                out.push(SET[(b % 62) as usize] as char);
            }
        }
    }
    out
}

/// Nextcloud's `ICrypto::calculateHMAC($message)` with the instance secret:
/// HMAC-SHA512 keyed with the hex of `sha512(secret . "a")`.
pub fn nc_hmac_hex(message: &str, instance_secret: &[u8]) -> String {
    let key = hex::encode(Sha512::digest([instance_secret, b"a"].concat()));
    let mut mac = <Hmac<Sha512>>::new_from_slice(key.as_bytes()).expect("HMAC takes any key");
    mac.update(message.as_bytes());
    hex::encode(mac.finalize().into_bytes())
}

async fn instance_secret(pool: &PgPool) -> Option<String> {
    sqlx::query_scalar("SELECT secret FROM inplace.nc_instance")
        .fetch_optional(pool)
        .await
        .ok()
        .flatten()
}

/// Whether `presented` is the secret behind `stored`.
async fn secret_matches(pool: &PgPool, stored: &str, presented: &str) -> bool {
    let expected = if let Some(h) = stored.strip_prefix(OWN_SECRET) {
        (h, sha512_hex(presented))
    } else if let Some(h) = stored.strip_prefix(NC_SECRET) {
        let Some(secret) = instance_secret(pool).await else {
            return false;
        };
        (h, nc_hmac_hex(presented, secret.as_bytes()))
    } else {
        return false;
    };
    bool::from(expected.0.as_bytes().ct_eq(expected.1.as_bytes()))
}

// ───────────────────────────── clients ─────────────────────────────

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct Client {
    pub id: i64,
    pub name: String,
    pub redirect_uri: String,
    pub client_identifier: String,
    secret_hash: String,
}

pub async fn client_by_identifier(
    pool: &PgPool,
    client_identifier: &str,
) -> Result<Option<Client>, DomainError> {
    sqlx::query_as(
        "SELECT id, name, redirect_uri, client_identifier, secret_hash
           FROM inplace.nc_oauth_clients WHERE client_identifier = $1",
    )
    .bind(client_identifier)
    .fetch_optional(pool)
    .await
    .map_err(db)
}

pub async fn list_clients(pool: &PgPool) -> Result<Vec<Client>, DomainError> {
    sqlx::query_as(
        "SELECT id, name, redirect_uri, client_identifier, secret_hash
           FROM inplace.nc_oauth_clients ORDER BY id",
    )
    .fetch_all(pool)
    .await
    .map_err(db)
}

/// Register a client; returns it and its secret, which is shown once.
pub async fn create_client(
    pool: &PgPool,
    name: &str,
    redirect_uri: &str,
) -> Result<(Client, String), DomainError> {
    let name = name.trim();
    if name.is_empty() || name.len() > 64 {
        return Err(invalid("name must be 1 to 64 characters"));
    }
    let parsed = url::Url::parse(redirect_uri).map_err(|_| invalid("redirect URI is not a URL"))?;
    if parsed.fragment().is_some() {
        return Err(invalid("redirect URI must not have a fragment"));
    }
    let secret = random_alnum(64);
    let client = sqlx::query_as(
        "INSERT INTO inplace.nc_oauth_clients (name, redirect_uri, client_identifier, secret_hash)
         VALUES ($1, $2, $3, $4)
         RETURNING id, name, redirect_uri, client_identifier, secret_hash",
    )
    .bind(name)
    .bind(redirect_uri)
    .bind(random_alnum(64))
    .bind(format!("{OWN_SECRET}{}", sha512_hex(&secret)))
    .fetch_one(pool)
    .await
    .map_err(db)?;
    Ok((client, secret))
}

/// Take a client over from Nextcloud with its id and its stored secret
/// HMAC (`oc_oauth2_clients.secret`), so the client keeps working unchanged.
pub async fn import_client(
    pool: &PgPool,
    name: &str,
    redirect_uri: &str,
    client_identifier: &str,
    nc_secret_hmac_hex: &str,
) -> Result<i64, DomainError> {
    sqlx::query_scalar(
        "INSERT INTO inplace.nc_oauth_clients (name, redirect_uri, client_identifier, secret_hash)
         VALUES ($1, $2, $3, $4)
         ON CONFLICT (client_identifier) DO UPDATE
            SET name = EXCLUDED.name, redirect_uri = EXCLUDED.redirect_uri,
                secret_hash = EXCLUDED.secret_hash
         RETURNING id",
    )
    .bind(name)
    .bind(redirect_uri)
    .bind(client_identifier)
    .bind(format!(
        "{NC_SECRET}{}",
        nc_secret_hmac_hex.to_ascii_lowercase()
    ))
    .fetch_one(pool)
    .await
    .map_err(db)
}

/// Delete a client and every app password its grants hold.
pub async fn delete_client(state: &AppState, pool: &PgPool, id: i64) -> Result<bool, DomainError> {
    let backing: Vec<(Uuid, Option<Uuid>)> = sqlx::query_as(
        "SELECT user_id, app_password_id FROM inplace.nc_oauth_grants WHERE client_id = $1",
    )
    .bind(id)
    .fetch_all(pool)
    .await
    .map_err(db)?;
    for (user_id, ap) in backing {
        if let Some(ap) = ap {
            revoke_app_password(state, user_id, ap).await;
        }
    }
    let gone = sqlx::query("DELETE FROM inplace.nc_oauth_clients WHERE id = $1")
        .bind(id)
        .execute(pool)
        .await
        .map_err(db)?
        .rows_affected();
    Ok(gone > 0)
}

// ───────────────────────────── grants ──────────────────────────────

/// The user granted `client` access: store a fresh code and return the
/// address to send the browser to. Always the registered redirect URI;
/// Nextcloud ignores a provided one, and so does this.
pub async fn grant(
    pool: &PgPool,
    client: &Client,
    user_id: Uuid,
    state: &str,
) -> Result<String, DomainError> {
    let code = random_alnum(128);
    sqlx::query(
        "INSERT INTO inplace.nc_oauth_grants (client_id, user_id, hashed_code)
         VALUES ($1, $2, $3)",
    )
    .bind(client.id)
    .bind(user_id)
    .bind(sha512_hex(&code))
    .execute(pool)
    .await
    .map_err(db)?;
    GRANTS_SEEN.store(true, std::sync::atomic::Ordering::Relaxed);
    Ok(with_query(
        &client.redirect_uri,
        &[("state", state), ("code", &code)],
    ))
}

/// Append `pairs` to `uri`'s query, in order.
fn with_query(uri: &str, pairs: &[(&str, &str)]) -> String {
    let mut out = uri.to_string();
    for (i, (k, v)) in pairs.iter().enumerate() {
        let sep = if i == 0 && !uri.contains('?') {
            '?'
        } else {
            '&'
        };
        out.push(sep);
        out.push_str(k);
        out.push('=');
        out.push_str(&urlencoding::encode(v));
    }
    out
}

#[derive(sqlx::FromRow)]
struct GrantRow {
    id: i64,
    client_id: i64,
    user_id: Uuid,
    username: String,
    token_count: i32,
    code_age_secs: f64,
    app_password_id: Option<Uuid>,
}

/// What a token request is refused with.
#[derive(Debug, PartialEq, Eq)]
pub enum TokenError {
    InvalidGrant,
    InvalidRequest(&'static str),
    InvalidClient,
    Internal,
}

impl TokenError {
    fn wire(&self) -> &'static str {
        match self {
            Self::InvalidGrant => "invalid_grant",
            Self::InvalidRequest(_) => "invalid_request",
            Self::InvalidClient => "invalid_client",
            Self::Internal => "invalid_request",
        }
    }
}

#[derive(Debug)]
pub struct Tokens {
    pub access_token: String,
    pub refresh_token: String,
    pub user_id: String,
}

pub struct TokenRequest<'a> {
    pub grant_type: &'a str,
    pub code: Option<&'a str>,
    pub refresh_token: Option<&'a str>,
    pub client_id: Option<&'a str>,
    pub client_secret: Option<&'a str>,
}

/// `POST /apps/oauth2/api/v1/token`, both grant types.
pub async fn exchange(
    state: &AppState,
    pool: &PgPool,
    req: TokenRequest<'_>,
) -> Result<Tokens, TokenError> {
    let by_code = match req.grant_type {
        "authorization_code" => true,
        "refresh_token" => false,
        _ => return Err(TokenError::InvalidGrant),
    };
    let presented = if by_code { req.code } else { req.refresh_token }
        .ok_or(TokenError::InvalidRequest("token_missing"))?;
    let old_hash = sha512_hex(presented);

    let row: GrantRow = sqlx::query_as(
        "SELECT g.id, g.client_id, g.user_id, u.username, g.token_count,
                EXTRACT(EPOCH FROM now() - g.code_created_at)::float8 AS code_age_secs,
                g.app_password_id
           FROM inplace.nc_oauth_grants g JOIN auth.users u ON u.id = g.user_id
          WHERE g.hashed_code = $1",
    )
    .bind(&old_hash)
    .fetch_optional(pool)
    .await
    .map_err(|_| TokenError::Internal)?
    .ok_or(TokenError::InvalidRequest("token_not_found"))?;

    if by_code {
        if row.token_count > 0 {
            return Err(TokenError::InvalidRequest("code_already_redeemed"));
        }
        if row.code_age_secs > CODE_TTL_SECS as f64 {
            let _ = sqlx::query("DELETE FROM inplace.nc_oauth_grants WHERE id = $1")
                .bind(row.id)
                .execute(pool)
                .await;
            return Err(TokenError::InvalidRequest("code_expired"));
        }
    } else if row.token_count == 0 {
        // A code is not a refresh token, even though Nextcloud accepts one.
        return Err(TokenError::InvalidRequest("code_used_as_refresh_token"));
    }

    let client: Client = sqlx::query_as(
        "SELECT id, name, redirect_uri, client_identifier, secret_hash
           FROM inplace.nc_oauth_clients WHERE id = $1",
    )
    .bind(row.client_id)
    .fetch_optional(pool)
    .await
    .map_err(|_| TokenError::Internal)?
    .ok_or(TokenError::InvalidRequest("client_not_found"))?;
    let (Some(cid), Some(secret)) = (req.client_id, req.client_secret) else {
        return Err(TokenError::InvalidClient);
    };
    if cid != client.client_identifier || !secret_matches(pool, &client.secret_hash, secret).await {
        return Err(TokenError::InvalidClient);
    }

    if !by_code && row.app_password_id.is_none() {
        // The user revoked the app password behind this grant.
        let _ = sqlx::query("DELETE FROM inplace.nc_oauth_grants WHERE id = $1")
            .bind(row.id)
            .execute(pool)
            .await;
        return Err(TokenError::InvalidRequest("grant_revoked"));
    }

    let service = state
        .app_password_service
        .as_ref()
        .ok_or(TokenError::Internal)?;
    let (new_ap, access_token) = service
        .create_nc(row.user_id, &client.name, None)
        .await
        .map_err(|e| {
            tracing::warn!(target: "oxicloud::inplace", error = %e, "oauth2 app password mint failed");
            TokenError::Internal
        })?;
    let refresh_token = random_alnum(128);

    // Conditional on the code we read: of two concurrent exchanges, one wins.
    let rotated = sqlx::query(
        "UPDATE inplace.nc_oauth_grants
            SET hashed_code = $3, token_count = token_count + 1,
                app_password_id = $4, access_hash = $5,
                access_expires_at = now() + make_interval(secs => $6)
          WHERE id = $1 AND hashed_code = $2 AND ($7 = false OR token_count = 0)",
    )
    .bind(row.id)
    .bind(&old_hash)
    .bind(sha512_hex(&refresh_token))
    .bind(new_ap)
    .bind(sha512_hex(&access_token))
    .bind(ACCESS_TTL_SECS as f64)
    .bind(by_code)
    .execute(pool)
    .await
    .map(|r| r.rows_affected())
    .unwrap_or(0);
    if rotated != 1 {
        revoke_app_password(state, row.user_id, new_ap).await;
        return Err(TokenError::InvalidRequest("already_redeemed"));
    }
    if let Some(old) = row.app_password_id {
        revoke_app_password(state, row.user_id, old).await;
    }

    let username: Arc<str> = Arc::from(row.username.as_str());
    let uid = crate::inplace::nc_uid::resolve(Some(pool), row.user_id, &username).await;
    Ok(Tokens {
        access_token,
        refresh_token,
        user_id: uid.to_string(),
    })
}

async fn revoke_app_password(state: &AppState, user_id: Uuid, id: Uuid) {
    if let Some(service) = state.app_password_service.as_ref()
        && let Err(e) = service.delete(user_id, id).await
        && e.kind != ErrorKind::NotFound
    {
        tracing::warn!(target: "oxicloud::inplace", error = %e, "oauth2 app password revoke failed");
    }
}

/// Seam (Nextcloud Basic auth middleware): the `(username, password)` pair
/// to verify, from either header form.
///
/// * `Bearer <access token>` becomes the user and app password behind the
///   grant, while the access token is live.
/// * `Basic` is parsed as before, but an app password that backs a grant
///   is refused once its access token has expired. Nextcloud expires the
///   token itself, so it stops working both ways; an `expires_at` on the
///   app password would not do, as the cleanup job deletes expired rows
///   and the grant with them.
///
/// `None` refuses the request.
pub async fn credentials(state: &AppState, header: &str) -> Option<(String, String)> {
    let pool = state.db_pool.as_deref();
    if let Some((scheme, token)) = header.split_once(' ')
        && scheme.eq_ignore_ascii_case("bearer")
    {
        let token = token.trim();
        let Some((username, user_id, live)) = grant_of(pool?, token).await else {
            tracing::info!(
                target: "audit",
                event = "auth.login_rejected",
                reason = "unknown_bearer",
                protocol = "nextcloud",
                "👮🏻‍♂️ Bearer token matches no OAuth2 grant",
            );
            return None;
        };
        if !live {
            expired(user_id, "bearer_expired");
            return None;
        }
        return Some((username, token.to_string()));
    }
    let (username, password) =
        crate::interfaces::nextcloud::basic_auth_middleware::parse_basic_auth(header)?;
    if let Some(pool) = pool
        && any_grants(pool).await
        && let Some((_, user_id, false)) = grant_of(pool, &password).await
    {
        expired(user_id, "basic_oauth_expired");
        return None;
    }
    Some((username, password))
}

fn expired(user_id: Uuid, reason: &'static str) {
    tracing::info!(
        target: "audit",
        event = "auth.login_rejected",
        reason = reason,
        protocol = "nextcloud",
        user_id = %user_id,
        "👮🏻‍♂️ OAuth2 access token has expired",
    );
}

/// The grant whose current access token is `token`: `(username, user id,
/// live)`. A grant made here is found by `access_hash`; one the importer
/// carried over keeps Nextcloud's app token, whose plaintext was never
/// stored, so it is found through its app password the way `nc_tokens`
/// does. One indexed query either way.
async fn grant_of(pool: &PgPool, token: &str) -> Option<(String, Uuid, bool)> {
    let nc = cached_instance_secret(pool).await.map(|secret| {
        crate::inplace::nc_tokens::row_for_digest(&crate::inplace::nc_tokens::digest(
            token, &secret,
        ))
    });
    let (nc_hash, nc_prefix) = nc.unzip();
    sqlx::query_as(
        "SELECT u.username, u.id, COALESCE(g.access_expires_at > now(), FALSE)
           FROM inplace.nc_oauth_grants g JOIN auth.users u ON u.id = g.user_id
          WHERE g.access_hash = $1
             OR g.app_password_id = (SELECT a.id FROM auth.app_passwords a
                                      WHERE a.prefix = $2 AND a.password_hash = $3)
          LIMIT 1",
    )
    .bind(sha512_hex(token))
    .bind(nc_prefix)
    .bind(nc_hash)
    .fetch_optional(pool)
    .await
    .ok()
    .flatten()
}

/// How long a "no" from [`any_grants`] or [`cached_instance_secret`] is
/// trusted. A grant made in this process is seen at once; one made by
/// another instance or the importer within this window.
const NEGATIVE_TTL: std::time::Duration = std::time::Duration::from_secs(30);

static GRANTS_SEEN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static GRANTS_CHECKED: std::sync::Mutex<Option<std::time::Instant>> = std::sync::Mutex::new(None);

/// Whether any grant exists, so that an instance without OAuth2 clients
/// pays nothing per Basic request. Once true, it stays true.
async fn any_grants(pool: &PgPool) -> bool {
    use std::sync::atomic::Ordering;
    if GRANTS_SEEN.load(Ordering::Relaxed) {
        return true;
    }
    if let Ok(at) = GRANTS_CHECKED.lock()
        && at.is_some_and(|t| t.elapsed() < NEGATIVE_TTL)
    {
        return false;
    }
    // An error counts as "there may be grants": the check runs, and fails
    // closed there.
    let any =
        sqlx::query_scalar::<_, bool>("SELECT EXISTS (SELECT 1 FROM inplace.nc_oauth_grants)")
            .fetch_one(pool)
            .await
            .unwrap_or(true);
    if any {
        GRANTS_SEEN.store(true, Ordering::Relaxed);
    } else if let Ok(mut at) = GRANTS_CHECKED.lock() {
        *at = Some(std::time::Instant::now());
    }
    any
}

static SECRET: std::sync::Mutex<(Option<String>, Option<std::time::Instant>)> =
    std::sync::Mutex::new((None, None));

/// `inplace.nc_instance.secret`, which never changes once written.
async fn cached_instance_secret(pool: &PgPool) -> Option<String> {
    if let Ok(c) = SECRET.lock() {
        match &*c {
            (Some(s), _) => return Some(s.clone()),
            (None, Some(t)) if t.elapsed() < NEGATIVE_TTL => return None,
            _ => {}
        }
    }
    let found = instance_secret(pool).await;
    if let Ok(mut c) = SECRET.lock() {
        *c = (found.clone(), Some(std::time::Instant::now()));
    }
    found
}

// ───────────────────────────── routes ──────────────────────────────

/// Public routes beside the Nextcloud surface; both spellings, as Nextcloud
/// serves them with and without `index.php`.
pub fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/apps/oauth2/authorize", get(authorize))
        .route("/index.php/apps/oauth2/authorize", get(authorize))
        .route("/apps/oauth2/api/v1/token", post(token))
        .route("/index.php/apps/oauth2/api/v1/token", post(token))
}

/// `GET /apps/oauth2/authorize`: on to the SPA's consent page, which signs
/// the user in first when needed.
async fn authorize(
    State(state): State<Arc<AppState>>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let Some(pool) = state.db_pool.as_deref() else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    let client_id = q.get("client_id").map(String::as_str).unwrap_or_default();
    let oauth_state = q.get("state").map(String::as_str).unwrap_or_default();
    let client = match client_by_identifier(pool, client_id).await {
        Ok(Some(c)) => c,
        Ok(None) => {
            // Nextcloud answers 500 here; a plain 400 says the same.
            tracing::info!(
                target: "audit",
                event = "oauth2.authorize_rejected",
                reason = "unknown_client",
                "👮🏻‍♂️ OAuth2 authorize for an unknown client",
            );
            return (StatusCode::BAD_REQUEST, "Unknown client").into_response();
        }
        Err(_) => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    };
    if q.get("response_type").map(String::as_str) != Some("code") {
        return Redirect::to(&with_query(
            &client.redirect_uri,
            &[
                ("error", "unsupported_response_type"),
                ("state", oauth_state),
            ],
        ))
        .into_response();
    }
    Redirect::to(&with_query(
        &format!(
            "{}/oauth2/authorize",
            crate::common::config::server_base_path()
        ),
        &[
            ("client_id", &client.client_identifier),
            ("state", oauth_state),
        ],
    ))
    .into_response()
}

/// `POST /apps/oauth2/api/v1/token`.
async fn token(State(state): State<Arc<AppState>>, headers: HeaderMap, form: RawForm) -> Response {
    let Some(pool) = state.db_pool.clone() else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    let fields: HashMap<String, String> =
        url::form_urlencoded::parse(&form.0).into_owned().collect();
    let field = |k: &str| fields.get(k).map(String::as_str);
    // HTTP Basic client authentication wins over form fields, as in
    // Nextcloud.
    let basic = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(basic_client_credentials);
    let (client_id, client_secret) = match &basic {
        Some((u, p)) => (Some(u.as_str()), Some(p.as_str())),
        None => (field("client_id"), field("client_secret")),
    };
    let req = TokenRequest {
        grant_type: field("grant_type").unwrap_or_default(),
        code: field("code"),
        refresh_token: field("refresh_token"),
        client_id,
        client_secret,
    };
    match exchange(&state, &pool, req).await {
        Ok(t) => axum::Json(json!({
            "access_token": t.access_token,
            "token_type": "Bearer",
            "expires_in": ACCESS_TTL_SECS,
            "refresh_token": t.refresh_token,
            "user_id": t.user_id,
        }))
        .into_response(),
        Err(e) => {
            let reason = match &e {
                TokenError::InvalidRequest(r) => r,
                TokenError::InvalidGrant => "unsupported_grant_type",
                TokenError::InvalidClient => "client_mismatch",
                TokenError::Internal => "internal",
            };
            tracing::info!(
                target: "audit",
                event = "oauth2.token_rejected",
                reason = reason,
                client_id = client_id.unwrap_or_default(),
                "👮🏻‍♂️ OAuth2 token request refused",
            );
            (
                StatusCode::BAD_REQUEST,
                axum::Json(json!({ "error": e.wire() })),
            )
                .into_response()
        }
    }
}

/// `(client_id, client_secret)` from HTTP Basic, case kept: the shared
/// account parser lowercases the user part, and client ids are mixed case.
fn basic_client_credentials(header: &str) -> Option<(String, String)> {
    use base64::Engine as _;
    let (scheme, encoded) = header.split_once(' ')?;
    if !scheme.eq_ignore_ascii_case("basic") {
        return None;
    }
    let decoded = base64::engine::general_purpose::STANDARD
        .decode(encoded.trim())
        .ok()?;
    let (id, secret) = String::from_utf8(decoded)
        .ok()?
        .split_once(':')
        .map(|(a, b)| (a.to_string(), b.to_string()))?;
    Some((id, secret))
}

fn db(e: sqlx::Error) -> DomainError {
    DomainError::new(ErrorKind::InternalError, "OAuth2", e.to_string())
}

fn invalid(msg: &str) -> DomainError {
    DomainError::new(ErrorKind::InvalidInput, "OAuth2", msg.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hmac_is_nextclouds() {
        // php -r '$k = hash("sha512", "s"."a");
        //   echo hash_hmac("sha512", "m", $k);'
        let h = nc_hmac_hex("m", b"s");
        assert_eq!(h.len(), 128);
        let key = sha512_hex("sa");
        let mut mac = <Hmac<Sha512>>::new_from_slice(key.as_bytes()).unwrap();
        mac.update(b"m");
        assert_eq!(h, hex::encode(mac.finalize().into_bytes()));
    }

    #[test]
    fn basic_client_id_keeps_its_case() {
        // Regression: the account parser lowercased the client id, so every
        // client authenticating with HTTP Basic got `invalid_client`.
        use base64::Engine as _;
        let h = format!(
            "Basic {}",
            base64::engine::general_purpose::STANDARD.encode("AbC:s:e")
        );
        assert_eq!(
            basic_client_credentials(&h),
            Some(("AbC".into(), "s:e".into()))
        );
    }

    #[test]
    fn random_tokens_are_alphanumeric() {
        let t = random_alnum(128);
        assert_eq!(t.len(), 128);
        assert!(t.chars().all(|c| c.is_ascii_alphanumeric()));
        assert_ne!(t, random_alnum(128));
    }

    #[test]
    fn redirect_keeps_nextclouds_order_and_escapes_state() {
        assert_eq!(
            with_query("http://x/cb", &[("state", "a b&c"), ("code", "Z")]),
            "http://x/cb?state=a%20b%26c&code=Z"
        );
        assert_eq!(
            with_query("http://x/cb?k=1", &[("state", "s")]),
            "http://x/cb?k=1&state=s"
        );
    }
}
