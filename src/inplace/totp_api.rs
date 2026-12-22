//! `/api/auth/totp`: the account page's TOTP enrolment (decision
//! `nc-totp.md`). The second factor at login is checked by the login doors
//! themselves (`crate::inplace::totp::second_factor`).
//!
//! Every route is the caller's own credential, so it needs the `security`
//! scope, like app passwords: an app password or device token cannot turn
//! TOTP off. Changing an enabled setup takes a current code.

use std::sync::Arc;

use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use serde::{Deserialize, Serialize};
use sqlx::PgPool;
use utoipa::ToSchema;

use crate::application::ports::scope_ports::{Condition, Scope};
use crate::common::di::AppState;
use crate::inplace::totp;
use crate::interfaces::api::policy_router::{GatedRouter, get, post};
use crate::interfaces::errors::AppError;
use crate::interfaces::middleware::auth::AuthUser;

const SECURITY: [Condition; 1] = [Condition::scope_by_verb(Scope::Security)];

/// Seam (routes.rs): mounted at `/api/auth`, declared per route because
/// siblings share that prefix.
pub fn routes() -> GatedRouter<Arc<AppState>> {
    GatedRouter::new()
        .route("/totp", get(get_totp).policy(SECURITY))
        .route("/totp/setup", post(setup_totp).policy(SECURITY))
        .route("/totp/confirm", post(confirm_totp).policy(SECURITY))
        .route("/totp/disable", post(disable_totp).policy(SECURITY))
        .route(
            "/totp/backup-codes",
            post(regenerate_totp_backup_codes).policy(SECURITY),
        )
}

#[derive(Debug, Serialize, ToSchema)]
pub struct TotpStatusDto {
    /// TOTP is asked for at password login.
    pub enabled: bool,
    /// Unused backup codes; 0 while TOTP is off.
    pub backup_codes_left: i64,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct TotpSetupDto {
    /// The shared secret, base32, for manual entry.
    pub secret: String,
    /// `otpauth://` URI for a QR code.
    pub otpauth_uri: String,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct TotpCodeDto {
    /// A 6-digit code from the authenticator app, or a backup code where
    /// the operation accepts one.
    pub code: String,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct TotpBackupCodesDto {
    /// Single-use codes, shown exactly once.
    pub backup_codes: Vec<String>,
}

fn pool(state: &AppState) -> Result<Arc<PgPool>, AppError> {
    state
        .db_pool
        .clone()
        .ok_or_else(|| AppError::internal_error("no database"))
}

/// Externals sign in by link and have no password to protect.
fn internal_only(user: &AuthUser) -> Result<(), AppError> {
    if user.kind.is_internal() {
        return Ok(());
    }
    tracing::info!(
        target: "audit",
        event = "totp.rejected",
        reason = "external_user",
        caller_id = %user.id,
        "👮🏻‍♂️ external user cannot enrol TOTP",
    );
    Err(AppError::new(
        StatusCode::FORBIDDEN,
        "External users have no password to protect with TOTP.",
        "ExternalUserTotp",
    ))
}

/// Map the layer's refusals onto the wire: a wrong code is 403
/// `TotpInvalid`, a second setup while enabled 409.
fn wire(e: crate::domain::errors::DomainError) -> AppError {
    if e.message == totp::INVALID {
        return AppError::new(StatusCode::FORBIDDEN, totp::INVALID, "TotpInvalid");
    }
    e.into()
}

/// GET /api/auth/totp — whether TOTP is on, and backup codes left.
#[utoipa::path(
    get,
    path = "/api/auth/totp",
    responses(
        (status = 200, description = "TOTP state of the caller", body = TotpStatusDto),
        (status = 401, description = "Not signed in", body = crate::interfaces::errors::ApiErrorBody),
    ),
    tag = "auth"
)]
pub async fn get_totp(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
) -> Result<Json<TotpStatusDto>, AppError> {
    let s = totp::status(&*pool(&state)?, user.id).await?;
    Ok(Json(TotpStatusDto {
        enabled: s.enabled,
        backup_codes_left: s.backup_codes_left,
    }))
}

/// POST /api/auth/totp/setup — a new secret, enforced once confirmed.
#[utoipa::path(
    post,
    path = "/api/auth/totp/setup",
    responses(
        (status = 200, description = "New secret; TOTP stays off until confirmed", body = TotpSetupDto),
        (status = 403, description = "External users cannot enrol", body = crate::interfaces::errors::ApiErrorBody),
        (status = 409, description = "TOTP is already enabled; disable it first", body = crate::interfaces::errors::ApiErrorBody),
    ),
    tag = "auth"
)]
pub async fn setup_totp(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
) -> Result<Json<TotpSetupDto>, AppError> {
    internal_only(&user)?;
    let secret = totp::begin(&*pool(&state)?, user.id).await.map_err(wire)?;
    let account = if user.username.is_empty() {
        user.id.to_string()
    } else {
        user.username.to_string()
    };
    Ok(Json(TotpSetupDto {
        otpauth_uri: totp::otpauth_uri("Nextcloud", &account, &secret),
        secret,
    }))
}

/// POST /api/auth/totp/confirm — turn TOTP on with a first code.
#[utoipa::path(
    post,
    path = "/api/auth/totp/confirm",
    request_body = TotpCodeDto,
    responses(
        (status = 200, description = "TOTP enabled; backup codes shown once", body = TotpBackupCodesDto),
        (status = 403, description = "Wrong code (`TotpInvalid`) or external user", body = crate::interfaces::errors::ApiErrorBody),
    ),
    tag = "auth"
)]
pub async fn confirm_totp(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    Json(body): Json<TotpCodeDto>,
) -> Result<Json<TotpBackupCodesDto>, AppError> {
    internal_only(&user)?;
    let backup_codes = totp::confirm(&*pool(&state)?, user.id, &body.code)
        .await
        .map_err(wire)?;
    Ok(Json(TotpBackupCodesDto { backup_codes }))
}

/// POST /api/auth/totp/disable — turn TOTP off; takes a TOTP or backup code.
#[utoipa::path(
    post,
    path = "/api/auth/totp/disable",
    request_body = TotpCodeDto,
    responses(
        (status = 204, description = "TOTP disabled, backup codes removed"),
        (status = 403, description = "Wrong code (`TotpInvalid`)", body = crate::interfaces::errors::ApiErrorBody),
    ),
    tag = "auth"
)]
pub async fn disable_totp(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    Json(body): Json<TotpCodeDto>,
) -> Result<StatusCode, AppError> {
    totp::disable(&*pool(&state)?, user.id, &body.code)
        .await
        .map_err(wire)?;
    Ok(StatusCode::NO_CONTENT)
}

/// POST /api/auth/totp/backup-codes — replace all backup codes.
#[utoipa::path(
    post,
    path = "/api/auth/totp/backup-codes",
    request_body = TotpCodeDto,
    responses(
        (status = 200, description = "New backup codes, shown once; the old ones stop working", body = TotpBackupCodesDto),
        (status = 403, description = "Wrong code (`TotpInvalid`)", body = crate::interfaces::errors::ApiErrorBody),
    ),
    tag = "auth"
)]
pub async fn regenerate_totp_backup_codes(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    Json(body): Json<TotpCodeDto>,
) -> Result<Json<TotpBackupCodesDto>, AppError> {
    let backup_codes = totp::regenerate_backup_codes(&*pool(&state)?, user.id, &body.code)
        .await
        .map_err(wire)?;
    Ok(Json(TotpBackupCodesDto { backup_codes }))
}
