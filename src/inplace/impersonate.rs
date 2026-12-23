//! Nextcloud's impersonate app: an administrator signs in as one of the
//! accounts to see what it sees, and signs back out to their own session.
//! Decision `inplace/docs/decisions/nc-impersonate.md`.
//!
//! Nextcloud's rules, kept (impersonate 6.0.0, `SettingsController`):
//! only administrators; not oneself; not an account that never signed in
//! ("Cannot impersonate the user because it was never logged in"); an
//! unknown account is a 404 "User not found". Each attempt is logged, as
//! Nextcloud logs it at warning level; here on the audit channel.
//!
//! Enoiko's web client is its own, so there is no Nextcloud session to
//! switch: starting mints an ordinary web session for the account
//! (cookies set, like a login) and records its token family in
//! `inplace.nc_impersonations` (layer schema step 22) with who started
//! it. Ending revokes that session and mints the administrator a fresh
//! session, after checking that they are still an active administrator,
//! so a demotion or deactivation in between ends the way back too.

use std::sync::Arc;

use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde::{Deserialize, Serialize};
use sqlx::{PgPool, Row};
use utoipa::ToSchema;
use uuid::Uuid;

use crate::application::dtos::session_dto::SessionCaller;
use crate::application::dtos::user_dto::AuthResponseDto;
use crate::application::ports::auth_ports::TokenServicePort;
use crate::application::ports::scope_ports::Condition;
use crate::application::services::auth_application_service::admit;
use crate::common::di::AppState;
use crate::domain::entities::session::SessionOrigin;
use crate::domain::entities::user::UserRole;
use crate::interfaces::api::cookie_auth;
use crate::interfaces::api::policy_router::{GatedRouter, get, post};
use crate::interfaces::errors::AppError;
use crate::interfaces::middleware::auth::AuthUser;

/// Seam (routes.rs): beside app passwords under `/api/auth`. Any signed-in
/// session may ask whether it is an impersonation and end it.
pub fn routes() -> GatedRouter<Arc<AppState>> {
    GatedRouter::new()
        .route(
            "/nextcloud/impersonation",
            get(get_impersonation).policy([Condition::scopeless()]),
        )
        .route(
            "/nextcloud/impersonation/end",
            post(end_impersonation).policy([Condition::scopeless()]),
        )
}

/// Seam (routes.rs): merged into the admin router, which carries the
/// admin role and scope for everything under it.
pub fn admin_routes() -> GatedRouter<Arc<AppState>> {
    GatedRouter::new().route("/nextcloud/impersonate", post(impersonate))
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct ImpersonateRequestDto {
    /// The account to sign in as (its id).
    pub user_id: Uuid,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct ImpersonationDto {
    /// Who started the impersonation of the calling session; absent when
    /// the session is no impersonation.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(value_type = ImpersonatorDto)]
    pub impersonator: Option<ImpersonatorDto>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct ImpersonatorDto {
    pub id: Uuid,
    pub username: String,
}

fn pool(state: &AppState) -> Result<Arc<PgPool>, AppError> {
    state
        .db_pool
        .clone()
        .ok_or_else(|| AppError::internal_error("no database"))
}

fn refused(status: StatusCode, message: &str) -> AppError {
    AppError::new(status, message, "ImpersonationRefused")
}

/// Log a refusal on the audit channel and build its answer.
fn deny(
    caller: Uuid,
    target: Uuid,
    reason: &'static str,
    status: StatusCode,
    msg: &str,
) -> AppError {
    tracing::info!(
        target: "audit",
        event = "impersonation.denied",
        reason,
        caller_id = %caller,
        target_id = %target,
        "👮🏻‍♂️ impersonation refused: {msg}",
    );
    refused(status, msg)
}

/// The response of a fresh session: the DTO, and cookies like a login's.
fn session_response(state: &AppState, auth: &AuthResponseDto) -> Response {
    let mut response = (StatusCode::OK, Json(auth)).into_response();
    cookie_auth::append_auth_cookies(
        response.headers_mut(),
        &auth.access_token,
        &auth.refresh_token,
        auth.expires_in,
        state.core.config.auth.refresh_token_expiry_secs,
    );
    cookie_auth::append_csrf_cookie(response.headers_mut(), auth.expires_in);
    response
}

/// The token family of the session an access token belongs to.
async fn family_of_token(state: &AppState, pool: &PgPool, access: &str) -> Option<Uuid> {
    let auth = state.auth_service.as_ref()?;
    let claims = auth.token_service.validate_token(access).ok()?;
    let sid = claims.sid?;
    family_of_session(pool, sid).await
}

async fn family_of_session(pool: &PgPool, sid: Uuid) -> Option<Uuid> {
    sqlx::query("SELECT family_id FROM auth.sessions WHERE id = $1")
        .bind(sid)
        .fetch_optional(pool)
        .await
        .ok()
        .flatten()
        .map(|r| r.get("family_id"))
}

/// Whether the session the impersonation was started from still lasts.
async fn origin_lasts(pool: &PgPool, impersonation: Uuid) -> Result<bool, AppError> {
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM inplace.nc_impersonations i
                          JOIN auth.sessions s ON s.family_id = i.origin_family
                               AND s.user_id = i.impersonator
                         WHERE i.family_id = $1 AND NOT s.revoked AND s.expires_at > now())",
    )
    .bind(impersonation)
    .fetch_one(pool)
    .await
    .map_err(|e| AppError::internal_error(format!("impersonation origin: {e}")))
}

/// The impersonation the caller's session belongs to: `(family, impersonator)`.
async fn current(pool: &PgPool, user: &AuthUser) -> Result<Option<(Uuid, Uuid)>, AppError> {
    let Some(sid) = user.token.session_id else {
        return Ok(None);
    };
    let Some(family) = family_of_session(pool, sid).await else {
        return Ok(None);
    };
    let row = sqlx::query(
        "SELECT impersonator FROM inplace.nc_impersonations
          WHERE family_id = $1 AND impersonated = $2",
    )
    .bind(family)
    .bind(user.id)
    .fetch_optional(pool)
    .await
    .map_err(|e| AppError::internal_error(format!("impersonation lookup: {e}")))?;
    Ok(row.map(|r| (family, r.get("impersonator"))))
}

/// POST /api/admin/nextcloud/impersonate — sign in as another account.
#[utoipa::path(
    post,
    path = "/api/admin/nextcloud/impersonate",
    request_body = ImpersonateRequestDto,
    responses(
        (status = 200, description = "A session for the account; cookies are set", body = AuthResponseDto),
        (status = 403, description = "Not allowed for this account", body = crate::interfaces::errors::ApiErrorBody),
        (status = 404, description = "User not found", body = crate::interfaces::errors::ApiErrorBody),
    ),
    tag = "admin"
)]
pub async fn impersonate(
    State(state): State<Arc<AppState>>,
    caller: AuthUser,
    Json(body): Json<ImpersonateRequestDto>,
) -> Result<Response, AppError> {
    let auth = state
        .auth_service
        .as_ref()
        .ok_or_else(|| AppError::internal_error("no auth service"))?;
    let pool = pool(&state)?;
    let target = body.user_id;
    tracing::info!(
        target: "audit",
        event = "impersonation.requested",
        caller_id = %caller.id,
        target_id = %target,
        "👮🏻‍♂️ {} is trying to impersonate {target}",
        caller.username,
    );
    let Ok(user) = auth.auth_application_service.get_user_entity(target).await else {
        return Err(deny(
            caller.id,
            target,
            "user_not_found",
            StatusCode::NOT_FOUND,
            "User not found",
        ));
    };
    if user.id() == caller.id {
        return Err(deny(
            caller.id,
            target,
            "self_impersonation",
            StatusCode::FORBIDDEN,
            "Cannot impersonate yourself",
        ));
    }
    // Upstream's rule for every change an administrator makes to an account:
    // signing in as it allows all of them.
    let outranks = super::provisioning::may_modify(&state, caller.id, target)
        .await
        .map_err(|e| AppError::internal_error(format!("impersonation rank: {e}")))?;
    if !outranks {
        return Err(deny(
            caller.id,
            target,
            "rank",
            StatusCode::FORBIDDEN,
            "Insufficient permissions to impersonate user",
        ));
    }
    if user.last_login_at().is_none() {
        return Err(deny(
            caller.id,
            target,
            "never_logged_in",
            StatusCode::FORBIDDEN,
            "Cannot impersonate the user because it was never logged in",
        ));
    }
    // An administrator's word counts as a verified address (as for
    // accounts they create); an inactive account stays closed.
    let admitted = admit(user, false, "impersonation").map_err(|_| {
        deny(
            caller.id,
            target,
            "inactive",
            StatusCode::FORBIDDEN,
            "Insufficient permissions to impersonate user",
        )
    })?;
    let session = auth
        .auth_application_service
        .mint_session_for_authenticated_user(admitted, None, None, None, SessionOrigin::Unknown)
        .await
        .map_err(|e| AppError::internal_error(format!("impersonation session: {e}")))?;
    let Some(family) = family_of_token(&state, &pool, &session.access_token).await else {
        return Err(AppError::internal_error("impersonation session not found"));
    };
    let origin = match caller.token.session_id {
        Some(sid) => family_of_session(&pool, sid).await,
        None => None,
    };
    sqlx::query(
        "INSERT INTO inplace.nc_impersonations
                (family_id, impersonator, impersonated, origin_family)
         VALUES ($1, $2, $3, $4)",
    )
    .bind(family)
    .bind(caller.id)
    .bind(target)
    .bind(origin)
    .execute(&*pool)
    .await
    .map_err(|e| AppError::internal_error(format!("impersonation record: {e}")))?;
    tracing::info!(
        target: "audit",
        event = "impersonation.started",
        caller_id = %caller.id,
        target_id = %target,
        family_id = %family,
        "👮🏻‍♂️ {} now impersonates {target}",
        caller.username,
    );
    Ok(session_response(&state, &session))
}

/// GET /api/auth/nextcloud/impersonation — is this session an impersonation?
#[utoipa::path(
    get,
    path = "/api/auth/nextcloud/impersonation",
    responses((status = 200, description = "Who impersonates this session, if anyone", body = ImpersonationDto)),
    tag = "auth"
)]
pub async fn get_impersonation(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
) -> Result<Json<ImpersonationDto>, AppError> {
    let pool = pool(&state)?;
    let Some((_, impersonator)) = current(&pool, &user).await? else {
        return Ok(Json(ImpersonationDto { impersonator: None }));
    };
    let username: Option<String> = sqlx::query("SELECT username FROM auth.users WHERE id = $1")
        .bind(impersonator)
        .fetch_optional(&*pool)
        .await
        .map_err(|e| AppError::internal_error(format!("impersonator lookup: {e}")))?
        .map(|r| r.get("username"));
    Ok(Json(ImpersonationDto {
        impersonator: username.map(|username| ImpersonatorDto {
            id: impersonator,
            username,
        }),
    }))
}

/// POST /api/auth/nextcloud/impersonation/end — back to the administrator.
#[utoipa::path(
    post,
    path = "/api/auth/nextcloud/impersonation/end",
    responses(
        (status = 200, description = "The administrator's new session; cookies are set", body = AuthResponseDto),
        (status = 403, description = "The administrator may no longer sign back in", body = crate::interfaces::errors::ApiErrorBody),
        (status = 404, description = "This session is no impersonation", body = crate::interfaces::errors::ApiErrorBody),
    ),
    tag = "auth"
)]
pub async fn end_impersonation(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
) -> Result<Response, AppError> {
    let auth = state
        .auth_service
        .as_ref()
        .ok_or_else(|| AppError::internal_error("no auth service"))?;
    let pool = pool(&state)?;
    let Some((family, impersonator)) = current(&pool, &user).await? else {
        return Err(refused(
            StatusCode::NOT_FOUND,
            "This session is no impersonation",
        ));
    };
    let signed_in = origin_lasts(&pool, family).await?;
    // The impersonation ends whatever happens next.
    sqlx::query("DELETE FROM inplace.nc_impersonations WHERE family_id = $1")
        .bind(family)
        .execute(&*pool)
        .await
        .map_err(|e| AppError::internal_error(format!("impersonation end: {e}")))?;
    // Upstream's self-service revoke: it also drops the cached session
    // flags, so the impersonation's token stops working at once.
    if let Some(sid) = user.token.session_id {
        let caller = SessionCaller {
            id: user.id,
            dpop_jkt: user.dpop_jkt.as_deref(),
            session_id: Some(sid),
        };
        auth.auth_application_service
            .revoke_own_session(caller, sid)
            .await
            .map_err(|e| AppError::internal_error(format!("impersonation revoke: {e}")))?;
    }
    tracing::info!(
        target: "audit",
        event = "impersonation.ended",
        caller_id = %impersonator,
        target_id = %user.id,
        family_id = %family,
        "👮🏻‍♂️ impersonation of {} ended",
        user.username,
    );
    if !signed_in {
        return Err(deny(
            impersonator,
            user.id,
            "impersonator_signed_out",
            StatusCode::FORBIDDEN,
            "Insufficient permissions to impersonate user",
        ));
    }
    // Back only to an administrator who still is one and may sign in.
    let admin = auth
        .auth_application_service
        .get_user_entity(impersonator)
        .await
        .ok()
        .filter(|u| u.role().at_least(UserRole::Admin));
    let Some(admitted) = admin.and_then(|u| admit(u, false, "impersonation_end").ok()) else {
        return Err(deny(
            impersonator,
            user.id,
            "impersonator_not_admin",
            StatusCode::FORBIDDEN,
            "Insufficient permissions to impersonate user",
        ));
    };
    let session = auth
        .auth_application_service
        .mint_session_for_authenticated_user(admitted, None, None, None, SessionOrigin::Unknown)
        .await
        .map_err(|e| AppError::internal_error(format!("session after impersonation: {e}")))?;
    Ok(session_response(&state, &session))
}
