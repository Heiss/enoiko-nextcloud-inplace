//! `/api/photos/albums`: photo albums for Enoiko's own photo page. The same
//! albums the Nextcloud apps see over DAV (`crate::inplace::dav::photos`),
//! through the same service, which decides who sees and changes what.

use std::sync::Arc;

use axum::Json;
use axum::extract::{Path, Query, Request, State};
use axum::http::StatusCode;
use axum::response::Response;
use serde::{Deserialize, Serialize};
use sqlx::PgPool;
use utoipa::ToSchema;
use uuid::Uuid;

use crate::application::ports::scope_ports::{Access, Condition, Scope};
use crate::common::di::AppState;
use crate::inplace::dav::albums::{Album, Albums, Collaborator, GROUP, LINK, Photo, USER, Wanted};
use crate::inplace::dav::photos::{photo_file, photo_preview};
use crate::inplace::previews;
use crate::interfaces::api::policy_router::{GatedRouter, delete, get, patch, post, put};
use crate::interfaces::errors::{ApiErrorBody, AppError};
use crate::interfaces::middleware::auth::AuthUser;

/// Seam (routes.rs): mounted at `/api/photos/albums`, below the `files`
/// scope of `/api/photos`. Sharing needs `sharing` on top.
pub fn routes() -> GatedRouter<Arc<AppState>> {
    GatedRouter::new()
        .route("/", get(list_albums))
        .route("/", post(create_album))
        .route("/{id}", patch(update_album))
        .route("/{id}", delete(delete_album))
        .route(
            "/{id}/collaborators",
            put(share_album).policy([Condition::scope(Scope::Sharing, Access::ReadWrite)]),
        )
        .route("/{id}/photos", get(list_album_photos))
        .route("/{id}/photos", post(add_album_photos))
        .route("/{id}/photos/{file_id}", delete(remove_album_photo))
        .route("/{id}/photos/{file_id}/content", get(get_album_photo))
}

/// What a collaborator of an album is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "lowercase")]
pub enum AlbumCollaboratorKind {
    User,
    Group,
    /// Anyone who has the public link.
    Link,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct AlbumCollaboratorDto {
    pub kind: AlbumCollaboratorKind,
    /// The id of the account or group, or the token of the public link.
    pub id: String,
    pub label: String,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct PhotoAlbumDto {
    pub id: i64,
    pub name: String,
    pub location: String,
    /// Whether the album is the caller's, who alone changes the album itself.
    pub own: bool,
    pub owner_name: String,
    pub photo_count: usize,
    /// The file on the cover, absent while the album is empty.
    pub cover: Option<Uuid>,
    /// Whom the album is shared with. Empty for anyone but the owner.
    pub collaborators: Vec<AlbumCollaboratorDto>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct AlbumPhotoDto {
    pub file_id: String,
    pub name: String,
    pub mime_type: String,
    pub size: u64,
    /// When it was taken, else last modified.
    pub taken_at: chrono::DateTime<chrono::Utc>,
    /// Whether the caller put it into the album.
    pub added_by_me: bool,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct CreateAlbumDto {
    pub name: String,
}

/// Absent fields stay as they are.
#[derive(Debug, Deserialize, ToSchema)]
pub struct UpdateAlbumDto {
    pub name: Option<String>,
    pub location: Option<String>,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct AlbumCollaboratorRequestDto {
    pub kind: AlbumCollaboratorKind,
    /// The id of the account or group. Not for a link, whose token the
    /// server chooses.
    pub id: Option<Uuid>,
}

/// Everyone the album is shared with from now on.
#[derive(Debug, Deserialize, ToSchema)]
pub struct ShareAlbumDto {
    pub collaborators: Vec<AlbumCollaboratorRequestDto>,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct AddAlbumPhotosDto {
    /// At most 1000 at a time.
    pub file_ids: Vec<Uuid>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct AddedAlbumPhotosDto {
    /// How many the album did not have yet.
    pub added: usize,
    /// How many cannot be added: gone, or not the caller's to share.
    pub refused: usize,
}

#[derive(Debug, Clone, Copy, Deserialize, ToSchema)]
#[serde(rename_all = "lowercase")]
pub enum AlbumPhotoSize {
    Preview,
    Large,
    Original,
}

#[derive(Debug, Deserialize)]
pub struct ContentParams {
    pub size: AlbumPhotoSize,
}

/// As many as `add_album_photos` takes at once.
const MOST_ADDED: usize = 1000;
/// Bytes. A name is a segment of the album's DAV address.
const LONGEST_NAME: usize = 255;

fn pool(state: &AppState) -> Result<Arc<PgPool>, AppError> {
    state
        .db_pool
        .clone()
        .ok_or_else(|| AppError::internal_error("no database"))
}

/// Nextcloud's apps address an album by its name.
fn checked_name(name: &str) -> Result<&str, AppError> {
    let name = name.trim();
    if name.is_empty()
        || name.len() > LONGEST_NAME
        || matches!(name, "." | "..")
        || name.contains(['/', '\\'])
        || name.contains(char::is_control)
    {
        return Err(AppError::bad_request("not a name for an album"));
    }
    Ok(name)
}

fn taken() -> AppError {
    AppError::conflict("an album has this name already")
}

impl From<&Collaborator> for AlbumCollaboratorDto {
    fn from(c: &Collaborator) -> Self {
        Self {
            kind: match c.kind() {
                GROUP => AlbumCollaboratorKind::Group,
                LINK => AlbumCollaboratorKind::Link,
                _ => AlbumCollaboratorKind::User,
            },
            id: c.uuid().map_or_else(|| c.id.clone(), |id| id.to_string()),
            label: c.label.clone(),
        }
    }
}

/// The albums as answers, with what is in them for this caller.
async fn described(albums: &Albums<'_>, of: &[Album]) -> Result<Vec<PhotoAlbumDto>, AppError> {
    let mut photos = albums.photos(of).await?;
    let mut people = albums.collaborators(of).await?;
    Ok(of
        .iter()
        .map(|album| {
            let photos = photos.remove(&album.id).unwrap_or_default();
            let people = people.remove(&album.id).unwrap_or_default();
            PhotoAlbumDto {
                id: album.id,
                name: album.name.clone(),
                location: album.location.clone(),
                own: album.is_own(),
                owner_name: album.owner.label.clone(),
                photo_count: photos.len(),
                cover: photos.last().and_then(|p| Uuid::parse_str(&p.file.id).ok()),
                collaborators: people.iter().map(Into::into).collect(),
            }
        })
        .collect())
}

async fn describe(albums: &Albums<'_>, id: i64) -> Result<PhotoAlbumDto, AppError> {
    let album = albums.by_id(id).await?;
    described(albums, &[album])
        .await?
        .pop()
        .ok_or_else(|| AppError::not_found("album not found"))
}

/// The caller's albums, then those shared with them.
#[utoipa::path(
    get,
    path = "/api/photos/albums",
    responses(
        (status = 200, body = [PhotoAlbumDto]),
        (status = 401, description = "Unauthorized", body = ApiErrorBody),
        (status = 500, description = "Internal server error", body = ApiErrorBody)
    ),
    tag = "photos"
)]
pub async fn list_albums(
    State(state): State<Arc<AppState>>,
    caller: AuthUser,
) -> Result<Json<Vec<PhotoAlbumDto>>, AppError> {
    let pool = pool(&state)?;
    let albums = Albums::of(&state, &pool, caller.id);
    let mut all = albums.list().await?;
    all.extend(albums.shared().await?);
    described(&albums, &all).await.map(Json)
}

#[utoipa::path(
    post,
    path = "/api/photos/albums",
    request_body = CreateAlbumDto,
    responses(
        (status = 201, body = PhotoAlbumDto),
        (status = 400, description = "Not a name for an album", body = ApiErrorBody),
        (status = 401, description = "Unauthorized", body = ApiErrorBody),
        (status = 403, description = "The caller may not have albums", body = ApiErrorBody),
        (status = 409, description = "An album has this name already", body = ApiErrorBody),
        (status = 500, description = "Internal server error", body = ApiErrorBody)
    ),
    tag = "photos"
)]
pub async fn create_album(
    State(state): State<Arc<AppState>>,
    caller: AuthUser,
    Json(dto): Json<CreateAlbumDto>,
) -> Result<(StatusCode, Json<PhotoAlbumDto>), AppError> {
    let name = checked_name(&dto.name)?;
    let pool = pool(&state)?;
    let albums = Albums::of(&state, &pool, caller.id);
    if !albums.create(&caller, name).await? {
        return Err(taken());
    }
    let album = albums
        .find(name)
        .await?
        .ok_or_else(|| AppError::not_found("album not found"))?;
    let dto = describe(&albums, album.id).await?;
    Ok((StatusCode::CREATED, Json(dto)))
}

/// Rename an album of the caller's, or say where it was.
#[utoipa::path(
    patch,
    path = "/api/photos/albums/{id}",
    params(("id" = i64, Path)),
    request_body = UpdateAlbumDto,
    responses(
        (status = 200, body = PhotoAlbumDto),
        (status = 400, description = "Not a name for an album", body = ApiErrorBody),
        (status = 401, description = "Unauthorized", body = ApiErrorBody),
        (status = 403, description = "The album is someone else's", body = ApiErrorBody),
        (status = 404, description = "No such album", body = ApiErrorBody),
        (status = 409, description = "An album has this name already", body = ApiErrorBody),
        (status = 500, description = "Internal server error", body = ApiErrorBody)
    ),
    tag = "photos"
)]
pub async fn update_album(
    State(state): State<Arc<AppState>>,
    caller: AuthUser,
    Path(id): Path<i64>,
    Json(dto): Json<UpdateAlbumDto>,
) -> Result<Json<PhotoAlbumDto>, AppError> {
    let name = dto.name.as_deref().map(checked_name).transpose()?;
    let pool = pool(&state)?;
    let albums = Albums::of(&state, &pool, caller.id);
    let album = albums.by_id(id).await?;
    if let Some(name) = name
        && name != album.name
    {
        // Nextcloud's MOVE replaces the album that has the name. Here that
        // would be a surprise.
        if !albums.rename_to_free(&album, name).await? {
            return Err(taken());
        }
    }
    if let Some(location) = &dto.location {
        albums.set_location(&album, location.trim()).await?;
    }
    describe(&albums, id).await.map(Json)
}

/// Delete an album of the caller's, or leave someone else's. The photos stay
/// in Files.
#[utoipa::path(
    delete,
    path = "/api/photos/albums/{id}",
    params(("id" = i64, Path)),
    responses(
        (status = 204, description = "Deleted, or left"),
        (status = 401, description = "Unauthorized", body = ApiErrorBody),
        (status = 404, description = "No such album", body = ApiErrorBody),
        (status = 500, description = "Internal server error", body = ApiErrorBody)
    ),
    tag = "photos"
)]
pub async fn delete_album(
    State(state): State<Arc<AppState>>,
    caller: AuthUser,
    Path(id): Path<i64>,
) -> Result<StatusCode, AppError> {
    let pool = pool(&state)?;
    let albums = Albums::of(&state, &pool, caller.id);
    let album = albums.by_id(id).await?;
    if album.is_own() {
        albums.delete(&album).await?;
    } else {
        albums.leave(&album).await?;
    }
    Ok(StatusCode::NO_CONTENT)
}

/// Share an album of the caller's with exactly these.
#[utoipa::path(
    put,
    path = "/api/photos/albums/{id}/collaborators",
    params(("id" = i64, Path)),
    request_body = ShareAlbumDto,
    responses(
        (status = 200, body = PhotoAlbumDto),
        (status = 400, description = "Unknown account or group", body = ApiErrorBody),
        (status = 401, description = "Unauthorized", body = ApiErrorBody),
        (status = 403, description = "The album is someone else's, or public links are off", body = ApiErrorBody),
        (status = 404, description = "No such album", body = ApiErrorBody),
        (status = 500, description = "Internal server error", body = ApiErrorBody)
    ),
    tag = "photos"
)]
pub async fn share_album(
    State(state): State<Arc<AppState>>,
    caller: AuthUser,
    Path(id): Path<i64>,
    Json(dto): Json<ShareAlbumDto>,
) -> Result<Json<PhotoAlbumDto>, AppError> {
    let wanted = dto
        .collaborators
        .into_iter()
        .map(|c| {
            let kind = match c.kind {
                AlbumCollaboratorKind::User => USER,
                AlbumCollaboratorKind::Group => GROUP,
                AlbumCollaboratorKind::Link => LINK,
            };
            if c.id.is_none() && kind != LINK {
                return Err(AppError::bad_request("a collaborator without an id"));
            }
            Ok(Wanted {
                id: String::new(),
                uuid: c.id,
                kind,
            })
        })
        .collect::<Result<Vec<_>, _>>()?;
    let pool = pool(&state)?;
    let albums = Albums::of(&state, &pool, caller.id);
    let album = albums.by_id(id).await?;
    albums.set_collaborators(&album, &wanted).await?;
    describe(&albums, id).await.map(Json)
}

/// The photos of an album, in the order they were added.
#[utoipa::path(
    get,
    path = "/api/photos/albums/{id}/photos",
    params(("id" = i64, Path)),
    responses(
        (status = 200, body = [AlbumPhotoDto]),
        (status = 401, description = "Unauthorized", body = ApiErrorBody),
        (status = 404, description = "No such album", body = ApiErrorBody),
        (status = 500, description = "Internal server error", body = ApiErrorBody)
    ),
    tag = "photos"
)]
pub async fn list_album_photos(
    State(state): State<Arc<AppState>>,
    caller: AuthUser,
    Path(id): Path<i64>,
) -> Result<Json<Vec<AlbumPhotoDto>>, AppError> {
    let pool = pool(&state)?;
    let albums = Albums::of(&state, &pool, caller.id);
    let album = albums.by_id(id).await?;
    let photos = albums.photos_of(&album).await?;
    let dto = |p: &Arc<Photo>| AlbumPhotoDto {
        file_id: p.file.id.clone(),
        name: p.file.name.clone(),
        mime_type: p.file.mime_type.to_string(),
        size: p.file.size,
        taken_at: chrono::DateTime::from_timestamp(p.taken, 0).unwrap_or(p.file.modified_at),
        added_by_me: p.by == caller.id,
    };
    Ok(Json(photos.iter().map(dto).collect()))
}

#[utoipa::path(
    post,
    path = "/api/photos/albums/{id}/photos",
    params(("id" = i64, Path)),
    request_body = AddAlbumPhotosDto,
    responses(
        (status = 200, body = AddedAlbumPhotosDto),
        (status = 400, description = "Too many at once", body = ApiErrorBody),
        (status = 401, description = "Unauthorized", body = ApiErrorBody),
        (status = 404, description = "No such album", body = ApiErrorBody),
        (status = 500, description = "Internal server error", body = ApiErrorBody)
    ),
    tag = "photos"
)]
pub async fn add_album_photos(
    State(state): State<Arc<AppState>>,
    caller: AuthUser,
    Path(id): Path<i64>,
    Json(dto): Json<AddAlbumPhotosDto>,
) -> Result<Json<AddedAlbumPhotosDto>, AppError> {
    if dto.file_ids.len() > MOST_ADDED {
        return Err(AppError::bad_request("at most 1000 photos at a time"));
    }
    let pool = pool(&state)?;
    let albums = Albums::of(&state, &pool, caller.id);
    let album = albums.by_id(id).await?;
    let mut done = AddedAlbumPhotosDto {
        added: 0,
        refused: 0,
    };
    for file in dto.file_ids {
        match albums.add(&album, file).await {
            Ok(new) => done.added += usize::from(new),
            Err(e) if e.status_code.is_client_error() => done.refused += 1,
            Err(e) => return Err(e),
        }
    }
    Ok(Json(done))
}

/// Take a photo out of the album. It stays in Files.
#[utoipa::path(
    delete,
    path = "/api/photos/albums/{id}/photos/{file_id}",
    params(("id" = i64, Path), ("file_id" = Uuid, Path)),
    responses(
        (status = 204, description = "No longer in the album"),
        (status = 401, description = "Unauthorized", body = ApiErrorBody),
        (status = 404, description = "No such album, or the photo is not in it", body = ApiErrorBody),
        (status = 500, description = "Internal server error", body = ApiErrorBody)
    ),
    tag = "photos"
)]
pub async fn remove_album_photo(
    State(state): State<Arc<AppState>>,
    caller: AuthUser,
    Path((id, file)): Path<(i64, Uuid)>,
) -> Result<StatusCode, AppError> {
    let pool = pool(&state)?;
    let albums = Albums::of(&state, &pool, caller.id);
    let album = albums.by_id(id).await?;
    let photo = albums.photo_of_file(&album, file).await?;
    albums.remove(&album, &photo).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// A photo as the album shows it: the caller may have no access to the file
/// anywhere else.
#[utoipa::path(
    get,
    path = "/api/photos/albums/{id}/photos/{file_id}/content",
    params(
        ("id" = i64, Path),
        ("file_id" = Uuid, Path),
        ("size" = AlbumPhotoSize, Query, description = "A preview, or the file itself")
    ),
    responses(
        (status = 200, description = "The picture", content_type = "application/octet-stream"),
        (status = 401, description = "Unauthorized", body = ApiErrorBody),
        (status = 404, description = "No such album, or the photo is not in it", body = ApiErrorBody),
        (status = 500, description = "Internal server error", body = ApiErrorBody)
    ),
    tag = "photos"
)]
pub async fn get_album_photo(
    State(state): State<Arc<AppState>>,
    caller: AuthUser,
    Path((id, file)): Path<(i64, Uuid)>,
    Query(params): Query<ContentParams>,
    req: Request,
) -> Result<Response, AppError> {
    let photo = {
        let pool = pool(&state)?;
        let albums = Albums::of(&state, &pool, caller.id);
        let album = albums.by_id(id).await?;
        albums.photo_of_file(&album, file).await?
    };
    let (side, cover) = match params.size {
        AlbumPhotoSize::Preview => (256, true),
        AlbumPhotoSize::Large => (1024, false),
        AlbumPhotoSize::Original => return photo_file(&state, &photo, req).await,
    };
    let wanted = previews::Wanted {
        x: side,
        y: side,
        whole: true,
        cover,
    };
    Ok(photo_preview(&state, &photo, wanted, req.headers()).await)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_must_fit_into_an_address() {
        assert_eq!(checked_name("  Sommer 2026 ").unwrap(), "Sommer 2026");
        for bad in ["", "  ", ".", "..", "a/b", "a\\b", "a\nb"] {
            assert!(checked_name(bad).is_err(), "{bad:?}");
        }
        assert!(checked_name(&"x".repeat(256)).is_err());
    }
}
