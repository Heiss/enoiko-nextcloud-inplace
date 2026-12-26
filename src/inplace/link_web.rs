//! What a public link allows, for Enoiko's own pages: the share dialog, and
//! the page of the link itself. The uploads go to `public.php/dav`
//! ([`super::public_dav`]).

use std::sync::Arc;

use axum::Json;
use axum::extract::{Path, State};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;

use super::link_rights::{self, CREATE, DELETE, LinkAccess, READ, UPDATE};
use crate::application::ports::authorization_ports::AuthorizationEngine;
use crate::application::ports::scope_ports::{Condition, Scope};
use crate::common::config::StorageConfig;
use crate::common::di::AppState;
use crate::domain::services::authorization::{Permission, Resource, Subject};
use crate::interfaces::api::policy_router::{GatedRouter, get, put};
use crate::interfaces::errors::{ApiErrorBody, AppError};
use crate::interfaces::middleware::auth::AuthUser;

/// Nested at `/api/nextcloud/links` (`file_api`).
pub fn routes() -> GatedRouter<Arc<AppState>> {
    let sharing = || [Condition::scope_by_verb(Scope::Sharing)];
    GatedRouter::new()
        .route("/{id}", get(get_link_access).policy(sharing()))
        .route("/{id}", put(set_link_access).policy(sharing()))
}

/// Seam (routes.rs): nested at `/api/public-link`, for visitors.
pub fn public_routes() -> GatedRouter<Arc<AppState>> {
    GatedRouter::new().route(
        "/{token}",
        get(get_public_link_rights).policy([Condition::public(), Condition::scopeless()]),
    )
}

#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct LinkAccessDto {
    /// `custom` is an answer only.
    pub access: LinkAccess,
}

/// What the visitors of a link may do with what is behind it.
#[derive(Debug, Serialize, ToSchema)]
pub struct PublicLinkRightsDto {
    pub read: bool,
    pub create: bool,
    pub update: bool,
    pub delete: bool,
    /// Uploads need the visitor's name (`X-NC-Nickname`).
    pub asks_name: bool,
    /// Larger files go to `public.php/dav/uploads` in parts of this many bytes.
    pub part_size: u64,
}

/// Nextcloud's 10 MiB, or what the server takes in one request.
fn part_size(limits: &StorageConfig) -> u64 {
    [
        10 * 1024 * 1024,
        limits.chunk_max_bytes,
        limits.direct_put_max_bytes,
    ]
    .into_iter()
    .min()
    .unwrap_or_default() as u64
}

/// The link, if it is the caller's or of something that is.
async fn link(state: &AppState, caller: Uuid, id: Uuid) -> Result<Resource, AppError> {
    let engine = &state.authorization;
    if let Some((by, resource)) = link_rights::link_of(engine.pool(), id).await {
        let me = Subject::User(caller);
        if by == caller || engine.check(me, Permission::Share, resource).await? {
            return Ok(resource);
        }
    }
    Err(AppError::not_found("Share not found"))
}

/// GET /api/nextcloud/links/{id} — what a public link allows.
#[utoipa::path(
    get,
    path = "/api/nextcloud/links/{id}",
    params(("id" = Uuid, Path, description = "The share's id")),
    responses(
        (status = 200, description = "What it allows", body = LinkAccessDto),
        (status = 401, description = "Not signed in", body = ApiErrorBody),
        (status = 404, description = "No link of the caller's", body = ApiErrorBody),
    ),
    tag = "shares"
)]
pub async fn get_link_access(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    Path(id): Path<Uuid>,
) -> Result<Json<LinkAccessDto>, AppError> {
    let resource = link(&state, user.id, id).await?;
    let pool = state.authorization.pool();
    let bits = link_rights::of(pool, id).await?;
    let request = link_rights::is_request(pool, id).await?;
    Ok(Json(LinkAccessDto {
        access: LinkAccess::of(bits, matches!(resource, Resource::Folder(_)), request),
    }))
}

/// PUT /api/nextcloud/links/{id} — change what a public link allows.
#[utoipa::path(
    put,
    path = "/api/nextcloud/links/{id}",
    params(("id" = Uuid, Path, description = "The share's id")),
    request_body = LinkAccessDto,
    responses(
        (status = 200, description = "What it allows now", body = LinkAccessDto),
        (status = 400, description = "Not possible for this item", body = ApiErrorBody),
        (status = 401, description = "Not signed in", body = ApiErrorBody),
        (status = 403, description = "More than the caller may do", body = ApiErrorBody),
        (status = 404, description = "No link of the caller's", body = ApiErrorBody),
    ),
    tag = "shares"
)]
pub async fn set_link_access(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    Path(id): Path<Uuid>,
    Json(LinkAccessDto { access }): Json<LinkAccessDto>,
) -> Result<Json<LinkAccessDto>, AppError> {
    let resource = link(&state, user.id, id).await?;
    let bits = access
        .bits(matches!(resource, Resource::Folder(_)))
        .ok_or_else(|| AppError::bad_request("This link cannot be given that access"))?;
    link_rights::change(&state.authorization, user.id, id, resource, bits).await?;
    let request = access == LinkAccess::Request;
    link_rights::set_request(state.authorization.pool(), id, request).await?;
    Ok(Json(LinkAccessDto { access }))
}

/// GET /api/public-link/{token} — what its visitors may do. Whether they may
/// see anything at all, its password included, is `/api/s/{token}`'s to say.
#[utoipa::path(
    get,
    path = "/api/public-link/{token}",
    params(("token" = String, Path, description = "The link's token")),
    responses(
        (status = 200, description = "What visitors may do", body = PublicLinkRightsDto),
        (status = 404, description = "No such link", body = ApiErrorBody),
    ),
    tag = "shares"
)]
pub async fn get_public_link_rights(
    State(state): State<Arc<AppState>>,
    Path(token): Path<String>,
) -> Result<Json<PublicLinkRightsDto>, AppError> {
    let id: Option<Uuid> = sqlx::query_scalar("SELECT id FROM storage.shares WHERE token = $1")
        .bind(&token)
        .fetch_optional(state.authorization.pool())
        .await
        .map_err(|e| AppError::internal_error(format!("database: {e}")))?;
    let id = id.ok_or_else(|| AppError::not_found("Share not found"))?;
    let bits = link_rights::of(state.authorization.pool(), id).await?;
    Ok(Json(PublicLinkRightsDto {
        read: bits & READ != 0,
        create: bits & CREATE != 0,
        update: bits & UPDATE != 0,
        delete: bits & DELETE != 0,
        asks_name: bits & READ == 0
            && link_rights::is_request(state.authorization.pool(), id).await?,
        part_size: part_size(&state.core.config.storage),
    }))
}
