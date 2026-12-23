//! Sharing on in Enoiko's own share dialog
//! ([decision](../../inplace/docs/decisions/nc-resharing-and-link-uploads.md)):
//! what somebody may hand out of an item, what they did, and who of those may
//! hand it on. The shares themselves are made by upstream's `/api/grants`,
//! which asks [`reshare::require`].

use std::sync::Arc;

use axum::Json;
use axum::extract::{Path, State};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;

use super::reshare::{self, Give};
use crate::application::dtos::grant_dto::{GrantDto, RoleDto};
use crate::application::ports::authorization_ports::AuthorizationEngine;
use crate::application::ports::scope_ports::{Condition, Scope};
use crate::common::di::AppState;
use crate::domain::services::authorization::{Permission, Resource, Role, Subject};
use crate::interfaces::api::policy_router::{GatedRouter, get, put};
use crate::interfaces::errors::{ApiErrorBody, AppError};
use crate::interfaces::middleware::auth::AuthUser;

/// Nested at `/api/nextcloud/sharing` (`file_api`).
pub fn routes() -> GatedRouter<Arc<AppState>> {
    let sharing = || [Condition::scope_by_verb(Scope::Sharing)];
    GatedRouter::new()
        .route("/{kind}/{id}", get(get_sharing).policy(sharing()))
        .route("/{grant}", put(set_may_share).policy(sharing()))
}

/// The roles the dialog offers.
const OFFERED: [Role; 3] = [Role::Viewer, Role::Editor, Role::Owner];

#[derive(Debug, Serialize, ToSchema)]
pub struct SharingDto {
    /// Whether the caller manages all shares of the item. Otherwise `grants`
    /// has only those they made.
    pub manages: bool,
    /// The roles the caller may give; none if they may not share the item.
    pub roles: Vec<RoleDto>,
    pub grants: Vec<GrantDto>,
    /// Those of `grants` whose recipient may share the item on.
    pub may_share: Vec<Uuid>,
}

#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct MayShareDto {
    pub may_share: bool,
}

/// GET /api/nextcloud/sharing/{kind}/{id} — what the caller may share of an
/// item, and did.
#[utoipa::path(
    get,
    path = "/api/nextcloud/sharing/{kind}/{id}",
    params(
        ("kind" = String, Path, description = "`file` or `folder`"),
        ("id" = Uuid, Path, description = "Its id"),
    ),
    responses(
        (status = 200, description = "The caller's side of sharing it", body = SharingDto),
        (status = 401, description = "Not signed in", body = ApiErrorBody),
        (status = 404, description = "Nothing the caller can see", body = ApiErrorBody),
    ),
    tag = "shares"
)]
pub async fn get_sharing(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    Path((kind, id)): Path<(String, Uuid)>,
) -> Result<Json<SharingDto>, AppError> {
    let engine = &state.authorization;
    let resource = match kind.as_str() {
        "file" => Resource::File(id),
        "folder" => Resource::Folder(id),
        _ => return Err(AppError::not_found("Item not found")),
    };
    let me = Subject::User(user.id);
    engine.require(me, Permission::Read, resource).await?;
    let manages = engine.check(me, Permission::Share, resource).await?;
    let held = if manages {
        vec![Role::Owner]
    } else {
        reshare::roles(engine.pool(), user.id, resource).await?
    };
    let grants: Vec<GrantDto> = engine
        .list_grants_on_resource(resource)
        .await?
        .into_iter()
        .filter(|g| manages || g.granted_by == user.id)
        .map(Into::into)
        .collect();
    let ids: Vec<Uuid> = grants.iter().map(|g| g.id).collect();
    Ok(Json(SharingDto {
        manages,
        roles: OFFERED
            .into_iter()
            .filter(|r| held.iter().any(|h| reshare::covers(*h, *r)))
            .map(Into::into)
            .collect(),
        may_share: reshare::allowed(engine.pool(), &ids).await?,
        grants,
    }))
}

/// PUT /api/nextcloud/sharing/{grant} — whether the recipient of a share may
/// share the item on.
#[utoipa::path(
    put,
    path = "/api/nextcloud/sharing/{grant}",
    params(("grant" = Uuid, Path, description = "The share with a person or group")),
    request_body = MayShareDto,
    responses(
        (status = 200, description = "What holds now", body = MayShareDto),
        (status = 401, description = "Not signed in", body = ApiErrorBody),
        (status = 403, description = "Not the caller's to give", body = ApiErrorBody),
        (status = 404, description = "No share the caller can change", body = ApiErrorBody),
    ),
    tag = "shares"
)]
pub async fn set_may_share(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    Path(grant): Path<Uuid>,
    Json(MayShareDto { may_share }): Json<MayShareDto>,
) -> Result<Json<MayShareDto>, AppError> {
    let engine = &state.authorization;
    let missing = || AppError::not_found("Share not found");
    let (subject, resource, _) = engine
        .find_grant_full_by_id(grant)
        .await?
        .ok_or_else(missing)?;
    if !matches!(subject, Subject::User(_) | Subject::Group(_))
        || !matches!(resource, Resource::File(_) | Resource::Folder(_))
    {
        return Err(missing());
    }
    let role = engine
        .list_grants_on_resource(resource)
        .await?
        .into_iter()
        .find(|g| g.id == grant)
        .ok_or_else(missing)?
        .role;
    // The gate for giving the share itself: no more than the caller has, and
    // no share somebody else made.
    reshare::require(engine, user.id, resource, Give::Role(subject, role)).await?;
    reshare::allow(engine.pool(), grant, may_share).await?;
    Ok(Json(MayShareDto { may_share }))
}
