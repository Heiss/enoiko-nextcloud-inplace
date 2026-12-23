//! `/api/nextcloud`: what Enoiko's own pages need of Nextcloud's ways with
//! files. Where a link with Nextcloud's file number leads (decision
//! `nc-file-links.md`), and reminders, the same ones the Nextcloud apps set
//! (`crate::inplace::reminders`).

use std::sync::Arc;

use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sqlx::PgPool;
use utoipa::{IntoParams, ToSchema};
use uuid::Uuid;

use super::dav::systemtags::{Object, find_object};
use super::{reminders, share_mounts};
use crate::application::ports::file_ports::FileRetrievalUseCase;
use crate::application::ports::folder_ports::FolderUseCase;
use crate::application::ports::scope_ports::{Access, Condition, Scope};
use crate::common::di::AppState;
use crate::domain::errors::{DomainError, ErrorKind};
use crate::domain::repositories::drive_repository::DriveRepository;
use crate::domain::services::authorization::Subject;
use crate::infrastructure::services::path_resolver_service::ResolvedResource;
use crate::interfaces::api::policy_router::{GatedRouter, delete, get, put};
use crate::interfaces::errors::{ApiErrorBody, AppError};
use crate::interfaces::middleware::auth::AuthUser;
use crate::interfaces::nextcloud::session::NcSession;
use crate::interfaces::nextcloud::webdav_handler::{nc_resolve_or_fallback, nc_to_internal_path};

/// Reading files is enough, also for one's own reminder on one, as in
/// Nextcloud.
const READ: [Condition; 1] = [Condition::scope(Scope::Files, Access::ReadOnly)];

/// Seam (routes.rs): mounted at `/api/nextcloud`.
pub fn routes() -> GatedRouter<Arc<AppState>> {
    GatedRouter::new()
        .nest("/links", super::link_web::routes())
        .nest("/sharing", super::share_web::routes())
        .route("/files", get(find_nextcloud_folder).policy(READ))
        .route("/files/{nc_id}", get(find_nextcloud_file).policy(READ))
        .route(
            "/reminders/{kind}/{id}",
            get(get_file_reminder).policy(READ),
        )
        .route(
            "/reminders/{kind}/{id}",
            put(set_file_reminder).policy(READ),
        )
        .route(
            "/reminders/{kind}/{id}",
            delete(delete_file_reminder).policy(READ),
        )
}

#[derive(Debug, Serialize, ToSchema)]
pub struct NextcloudFileDto {
    /// The folder to show: the one itself, or the one the file is in. Absent
    /// when the caller may see the file but not its folder.
    pub folder_id: Option<Uuid>,
    /// Absent for a folder.
    pub file_id: Option<Uuid>,
}

#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct FolderQuery {
    /// A folder's path in Nextcloud, `/Documents/2026`.
    pub dir: String,
}

#[derive(Debug, Clone, Copy, Deserialize, ToSchema)]
#[serde(rename_all = "lowercase")]
pub enum ReminderTarget {
    File,
    Folder,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct FileReminderDto {
    /// Absent when there is none.
    pub due_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct SetFileReminderDto {
    /// In the future.
    pub due_at: DateTime<Utc>,
}

fn pool(state: &AppState) -> Result<&PgPool, AppError> {
    state
        .db_pool
        .as_deref()
        .ok_or_else(|| AppError::internal_error("no database"))
}

fn db(e: sqlx::Error) -> AppError {
    AppError::internal_error(format!("database: {e}"))
}

/// GET /api/nextcloud/files — the folder at a path of the caller's Nextcloud
/// tree, folders shared with them included.
#[utoipa::path(
    get,
    path = "/api/nextcloud/files",
    params(FolderQuery),
    responses(
        (status = 200, description = "Where it is", body = NextcloudFileDto),
        (status = 401, description = "Not signed in", body = ApiErrorBody),
        (status = 404, description = "No folder the caller may see", body = ApiErrorBody),
    ),
    tag = "files"
)]
pub async fn find_nextcloud_folder(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    Query(FolderQuery { dir }): Query<FolderQuery>,
) -> Result<Json<NextcloudFileDto>, AppError> {
    let none = || AppError::not_found("Folder not found");
    let folders = &state.applications.folder_service;
    let subject = Subject::User(user.id);
    let home = state
        .drive_repo
        .find_default_for_user(user.id)
        .await
        .map_err(|e| AppError::internal_error(format!("home drive: {e}")))?;
    let home = folders
        .get_folder_with_perms(&home.drive.root_folder_id.to_string(), subject)
        .await?;
    let session = NcSession {
        raw_username: user.username.to_string(),
        user: user.0.clone(),
        chroot: Some(Arc::new(home.clone())),
    };
    let mounts = share_mounts::mounts(&state, &session).await?;
    let (root, rest) = match share_mounts::find(&mounts, &dir) {
        Some((m, rest)) if m.is_folder => {
            let id = m.resource_id.to_string();
            (folders.get_folder_with_perms(&id, subject).await?, rest)
        }
        Some(_) => return Err(none()),
        None => (home, dir.trim_matches('/').to_owned()),
    };
    let path = nc_to_internal_path(&root, &rest)?;
    let Some(ResolvedResource::Folder(found)) =
        nc_resolve_or_fallback(&state, &path, root.drive_id).await
    else {
        return Err(none());
    };
    // Resolving a path asks for no permission.
    let found = folders.get_folder_with_perms(&found.id, subject).await?;
    Ok(Json(NextcloudFileDto {
        folder_id: Uuid::parse_str(&found.id).ok(),
        file_id: None,
    }))
}

/// GET /api/nextcloud/files/{nc_id} — the file or folder Nextcloud's number names.
#[utoipa::path(
    get,
    path = "/api/nextcloud/files/{nc_id}",
    params(("nc_id" = i64, Path, description = "Nextcloud's file id")),
    responses(
        (status = 200, description = "Where it is", body = NextcloudFileDto),
        (status = 401, description = "Not signed in", body = ApiErrorBody),
        (status = 404, description = "Nothing the caller may see", body = ApiErrorBody),
    ),
    tag = "files"
)]
pub async fn find_nextcloud_file(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    Path(nc_id): Path<i64>,
) -> Result<Json<NextcloudFileDto>, AppError> {
    let found = find_object(&state, pool(&state)?, user.id, nc_id)
        .await?
        .ok_or_else(|| AppError::not_found("File not found"))?;
    let subject = Subject::User(user.id);
    let apps = &state.applications;
    let id = match found {
        Object::Folder(id) => {
            return Ok(Json(NextcloudFileDto {
                folder_id: Some(id),
                file_id: None,
            }));
        }
        Object::File(id) => id,
    };
    let file = apps
        .file_retrieval_service
        .get_file_with_perms(&id.to_string(), subject)
        .await?;
    // Of a file somebody shared, the folder is not the caller's to see.
    let folder_id = match &file.folder_id {
        Some(f) => match apps.folder_service.get_folder_with_perms(f, subject).await {
            Ok(_) => Uuid::parse_str(f).ok(),
            Err(e) if hidden(&e) => None,
            Err(e) => return Err(e.into()),
        },
        None => None,
    };
    Ok(Json(NextcloudFileDto {
        folder_id,
        file_id: Some(id),
    }))
}

fn hidden(e: &DomainError) -> bool {
    matches!(e.kind, ErrorKind::NotFound | ErrorKind::AccessDenied)
}

/// The object and Nextcloud's number for it, if the caller may see it.
async fn target(
    state: &AppState,
    user: Uuid,
    kind: ReminderTarget,
    id: Uuid,
) -> Result<(i64, Object), AppError> {
    let subject = Subject::User(user);
    let text = id.to_string();
    let ids = &state
        .nextcloud
        .as_ref()
        .ok_or_else(|| AppError::not_found("Nextcloud support is off"))?
        .file_ids;
    let (object, numbers) = match kind {
        ReminderTarget::File => {
            state
                .applications
                .file_retrieval_service
                .get_file_with_perms(&text, subject)
                .await?;
            (Object::File(id), ids.get_or_create_file_ids(&[&text]).await)
        }
        ReminderTarget::Folder => {
            state
                .applications
                .folder_service
                .get_folder_with_perms(&text, subject)
                .await?;
            (
                Object::Folder(id),
                ids.get_or_create_folder_ids(&[&text]).await,
            )
        }
    };
    let nc_id = numbers?
        .get(&id)
        .copied()
        .ok_or_else(|| AppError::internal_error("no file id"))?;
    Ok((nc_id, object))
}

/// GET /api/nextcloud/reminders/{kind}/{id} — when the caller is reminded of it.
#[utoipa::path(
    get,
    path = "/api/nextcloud/reminders/{kind}/{id}",
    params(
        ("kind" = ReminderTarget, Path, description = "`file` or `folder`"),
        ("id" = Uuid, Path, description = "Its id"),
    ),
    responses(
        (status = 200, description = "The caller's reminder, if any", body = FileReminderDto),
        (status = 401, description = "Not signed in", body = ApiErrorBody),
        (status = 404, description = "Nothing the caller may see", body = ApiErrorBody),
    ),
    tag = "files"
)]
pub async fn get_file_reminder(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    Path((kind, id)): Path<(ReminderTarget, Uuid)>,
) -> Result<Json<FileReminderDto>, AppError> {
    let (nc_id, _) = target(&state, user.id, kind, id).await?;
    let due_at = reminders::due_date(pool(&state)?, user.id, nc_id)
        .await
        .map_err(db)?;
    Ok(Json(FileReminderDto { due_at }))
}

/// PUT /api/nextcloud/reminders/{kind}/{id} — be reminded of it then.
#[utoipa::path(
    put,
    path = "/api/nextcloud/reminders/{kind}/{id}",
    params(
        ("kind" = ReminderTarget, Path, description = "`file` or `folder`"),
        ("id" = Uuid, Path, description = "Its id"),
    ),
    request_body = SetFileReminderDto,
    responses(
        (status = 200, description = "Set, in place of an earlier one", body = FileReminderDto),
        (status = 400, description = "The date is not in the future", body = ApiErrorBody),
        (status = 401, description = "Not signed in", body = ApiErrorBody),
        (status = 404, description = "Nothing the caller may see", body = ApiErrorBody),
    ),
    tag = "files"
)]
pub async fn set_file_reminder(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    Path((kind, id)): Path<(ReminderTarget, Uuid)>,
    Json(dto): Json<SetFileReminderDto>,
) -> Result<Json<FileReminderDto>, AppError> {
    if dto.due_at <= Utc::now() {
        return Err(AppError::bad_request("The date must be in the future"));
    }
    let (nc_id, object) = target(&state, user.id, kind, id).await?;
    reminders::save(pool(&state)?, user.id, nc_id, object, dto.due_at)
        .await
        .map_err(db)?;
    Ok(Json(FileReminderDto {
        due_at: Some(dto.due_at),
    }))
}

/// DELETE /api/nextcloud/reminders/{kind}/{id} — no reminder after all.
#[utoipa::path(
    delete,
    path = "/api/nextcloud/reminders/{kind}/{id}",
    params(
        ("kind" = ReminderTarget, Path, description = "`file` or `folder`"),
        ("id" = Uuid, Path, description = "Its id"),
    ),
    responses(
        (status = 204, description = "There is none now"),
        (status = 401, description = "Not signed in", body = ApiErrorBody),
        (status = 404, description = "Nothing the caller may see", body = ApiErrorBody),
    ),
    tag = "files"
)]
pub async fn delete_file_reminder(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    Path((kind, id)): Path<(ReminderTarget, Uuid)>,
) -> Result<StatusCode, AppError> {
    let (nc_id, _) = target(&state, user.id, kind, id).await?;
    reminders::delete(pool(&state)?, user.id, nc_id)
        .await
        .map_err(db)?;
    Ok(StatusCode::NO_CONTENT)
}
