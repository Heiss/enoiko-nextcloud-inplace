//! REST side of the Nextcloud OAuth2 clients (decision `nc-oauth2.md`):
//! the consent page's two calls under `/api/auth/oauth2`, and client
//! management under `/api/admin/nextcloud/oauth2-clients`.
//!
//! Granting mints a credential on the caller's behalf, so it needs the
//! `security` scope like app passwords: an app password cannot hand out
//! further access. Externals hold no app passwords and cannot grant.

use std::sync::Arc;

use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use serde::{Deserialize, Serialize};
use sqlx::PgPool;
use utoipa::ToSchema;

use crate::application::ports::scope_ports::{Condition, Scope};
use crate::common::di::AppState;
use crate::inplace::oauth2;
use crate::interfaces::api::policy_router::{GatedRouter, delete, get, post};
use crate::interfaces::errors::AppError;
use crate::interfaces::middleware::auth::AuthUser;

const SECURITY: [Condition; 1] = [Condition::scope_by_verb(Scope::Security)];

/// Seam (routes.rs): mounted at `/api/auth` beside app passwords.
pub fn routes() -> GatedRouter<Arc<AppState>> {
    GatedRouter::new()
        .route(
            "/oauth2/clients/{client_id}",
            get(get_oauth2_client).policy(SECURITY),
        )
        .route("/oauth2/grant", post(grant_oauth2).policy(SECURITY))
}

/// Seam (routes.rs): merged into the admin router, which carries the
/// admin role and scope for everything under it.
pub fn admin_routes() -> GatedRouter<Arc<AppState>> {
    GatedRouter::new()
        .route("/nextcloud/oauth2-clients", get(list_oauth2_clients))
        .route("/nextcloud/oauth2-clients", post(create_oauth2_client))
        .route(
            "/nextcloud/oauth2-clients/{id}",
            delete(delete_oauth2_client),
        )
}

#[derive(Debug, Serialize, ToSchema)]
pub struct OAuth2ClientPublicDto {
    /// The client's name as the admin registered it.
    pub name: String,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct OAuth2GrantRequestDto {
    pub client_id: String,
    /// The client's `state`, passed back unchanged.
    #[serde(default)]
    pub state: String,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct OAuth2GrantResponseDto {
    /// The client's registered redirect URI with `state` and `code`.
    pub redirect_url: String,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct OAuth2ClientDto {
    pub id: i64,
    pub name: String,
    pub redirect_uri: String,
    pub client_id: String,
    /// Present only in the answer to the create call, never again.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub client_secret: Option<String>,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct CreateOAuth2ClientDto {
    pub name: String,
    pub redirect_uri: String,
}

fn pool(state: &AppState) -> Result<Arc<PgPool>, AppError> {
    state
        .db_pool
        .clone()
        .ok_or_else(|| AppError::internal_error("no database"))
}

fn not_found() -> AppError {
    AppError::new(StatusCode::NOT_FOUND, "Unknown client", "NotFound")
}

fn dto(c: oauth2::Client, client_secret: Option<String>) -> OAuth2ClientDto {
    OAuth2ClientDto {
        id: c.id,
        name: c.name,
        redirect_uri: c.redirect_uri,
        client_id: c.client_identifier,
        client_secret,
    }
}

/// GET /api/auth/oauth2/clients/{client_id} — the name the consent page shows.
#[utoipa::path(
    get,
    path = "/api/auth/oauth2/clients/{client_id}",
    params(("client_id" = String, Path, description = "The client's public identifier")),
    responses(
        (status = 200, description = "The client", body = OAuth2ClientPublicDto),
        (status = 404, description = "No such client", body = crate::interfaces::errors::ApiErrorBody),
    ),
    tag = "auth"
)]
pub async fn get_oauth2_client(
    State(state): State<Arc<AppState>>,
    _user: AuthUser,
    Path(client_id): Path<String>,
) -> Result<Json<OAuth2ClientPublicDto>, AppError> {
    let c = oauth2::client_by_identifier(&*pool(&state)?, &client_id)
        .await?
        .ok_or_else(not_found)?;
    Ok(Json(OAuth2ClientPublicDto { name: c.name }))
}

/// POST /api/auth/oauth2/grant — the caller allows the client in.
#[utoipa::path(
    post,
    path = "/api/auth/oauth2/grant",
    request_body = OAuth2GrantRequestDto,
    responses(
        (status = 200, description = "Where to send the browser", body = OAuth2GrantResponseDto),
        (status = 403, description = "External users cannot grant", body = crate::interfaces::errors::ApiErrorBody),
        (status = 404, description = "No such client", body = crate::interfaces::errors::ApiErrorBody),
    ),
    tag = "auth"
)]
pub async fn grant_oauth2(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    Json(body): Json<OAuth2GrantRequestDto>,
) -> Result<Json<OAuth2GrantResponseDto>, AppError> {
    if !user.kind.is_internal() {
        tracing::info!(
            target: "audit",
            event = "oauth2.grant_rejected",
            reason = "external_user",
            caller_id = %user.id,
            "👮🏻‍♂️ external user cannot grant an OAuth2 client",
        );
        return Err(AppError::new(
            StatusCode::FORBIDDEN,
            "External users cannot connect OAuth2 clients.",
            "ExternalUserOAuth2",
        ));
    }
    let pool = pool(&state)?;
    let c = oauth2::client_by_identifier(&pool, &body.client_id)
        .await?
        .ok_or_else(not_found)?;
    let redirect_url = oauth2::grant(&pool, &c, user.id, &body.state).await?;
    tracing::info!(
        target: "audit",
        event = "oauth2.granted",
        caller_id = %user.id,
        client = %c.name,
        "OAuth2 client granted access",
    );
    Ok(Json(OAuth2GrantResponseDto { redirect_url }))
}

/// GET /api/admin/nextcloud/oauth2-clients
#[utoipa::path(
    get,
    path = "/api/admin/nextcloud/oauth2-clients",
    responses((status = 200, description = "Registered clients", body = Vec<OAuth2ClientDto>)),
    tag = "admin"
)]
pub async fn list_oauth2_clients(
    State(state): State<Arc<AppState>>,
) -> Result<Json<Vec<OAuth2ClientDto>>, AppError> {
    let all = oauth2::list_clients(&*pool(&state)?).await?;
    Ok(Json(all.into_iter().map(|c| dto(c, None)).collect()))
}

/// POST /api/admin/nextcloud/oauth2-clients — the secret is in this answer only.
#[utoipa::path(
    post,
    path = "/api/admin/nextcloud/oauth2-clients",
    request_body = CreateOAuth2ClientDto,
    responses(
        (status = 201, description = "Client registered", body = OAuth2ClientDto),
        (status = 400, description = "Bad name or redirect URI", body = crate::interfaces::errors::ApiErrorBody),
    ),
    tag = "admin"
)]
pub async fn create_oauth2_client(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    Json(body): Json<CreateOAuth2ClientDto>,
) -> Result<(StatusCode, Json<OAuth2ClientDto>), AppError> {
    let (c, secret) =
        oauth2::create_client(&*pool(&state)?, &body.name, &body.redirect_uri).await?;
    tracing::info!(
        target: "audit",
        event = "oauth2.client_created",
        caller_id = %user.id,
        client = %c.name,
        "OAuth2 client registered",
    );
    Ok((StatusCode::CREATED, Json(dto(c, Some(secret)))))
}

/// DELETE /api/admin/nextcloud/oauth2-clients/{id} — also revokes its grants.
#[utoipa::path(
    delete,
    path = "/api/admin/nextcloud/oauth2-clients/{id}",
    params(("id" = i64, Path, description = "Client row id")),
    responses(
        (status = 204, description = "Client and its grants removed"),
        (status = 404, description = "No such client", body = crate::interfaces::errors::ApiErrorBody),
    ),
    tag = "admin"
)]
pub async fn delete_oauth2_client(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    Path(id): Path<i64>,
) -> Result<StatusCode, AppError> {
    if !oauth2::delete_client(&state, &*pool(&state)?, id).await? {
        return Err(not_found());
    }
    tracing::info!(
        target: "audit",
        event = "oauth2.client_deleted",
        caller_id = %user.id,
        client_row = id,
        "OAuth2 client deleted",
    );
    Ok(StatusCode::NO_CONTENT)
}
