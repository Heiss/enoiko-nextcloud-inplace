//! What a person's photo pages show: the folders their photos are in, and
//! the photos they put away. Both are views of one person; the files, and
//! what the Nextcloud apps list, stay as they are.
//!
//! Decision: `inplace/docs/decisions/photo-library.md`.

use std::sync::Arc;

use axum::Json;
use axum::extract::{Query, State};
use axum::http::StatusCode;
use chrono::{Datelike, Days, Months, NaiveDate};
use serde::{Deserialize, Serialize};
use sqlx::PgPool;
use utoipa::{IntoParams, ToSchema};
use uuid::Uuid;

use crate::application::ports::authorization_ports::AuthorizationEngine;
use crate::common::di::AppState;
use crate::domain::services::authorization::{Permission, Resource, Subject};
use crate::inplace::schema;
use crate::interfaces::api::policy_router::{GatedRouter, get, post, put};
use crate::interfaces::errors::{ApiErrorBody, AppError};
use crate::interfaces::middleware::auth::AuthUser;

/// Nextcloud's "On this day": three days either way, twenty years back.
const DAYS_AROUND: u64 = 3;
const YEARS_BACK: u32 = 20;
/// Of each year; a holiday has hundreds.
const PER_YEAR: i64 = 60;

const MOST_FOLDERS: usize = 50;
/// As in one request to `/api/batch`.
const MOST_FILES: usize = 1000;
const ARCHIVE_PAGE: i64 = 500;

/// Seam (routes.rs): merged into `/api/photos`, below its `files` scope.
pub fn routes() -> GatedRouter<Arc<AppState>> {
    GatedRouter::new()
        .route("/on-this-day", get(photos_on_this_day))
        .route("/archive", get(list_archived_photos))
        .route("/archive", post(archive_photos))
        .route("/folders", get(list_photo_folders))
        .route("/folders", put(set_photo_folders))
}

/// Seam (`file_blob_read_repository.rs`, `face_pg_repository.rs`): the
/// condition that a row `fi` of `storage.files` is shown to the person in
/// `$1`. Empty where the layer has no tables, as in upstream's own tests.
///
/// A photo is put away by its content: with one of two copies archived, the
/// other must not take its place. The subqueries name only `$1`, so
/// PostgreSQL runs each once, not once a photo.
pub fn shown() -> &'static str {
    if !schema::is_ready() {
        return "";
    }
    "AND fi.blob_hash NOT IN (
         SELECT put_away.blob_hash
           FROM inplace.photo_archive pa
           JOIN storage.files put_away ON put_away.id = pa.file_id
          WHERE pa.user_id = $1)
     AND (NOT EXISTS (SELECT 1 FROM inplace.photo_folders WHERE user_id = $1)
          OR fi.folder_id IN (
             SELECT inside.id
               FROM inplace.photo_folders pf
               JOIN storage.folders top ON top.id = pf.folder_id
               JOIN storage.folders inside ON inside.lpath <@ top.lpath
              WHERE pf.user_id = $1))"
}

#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct OnThisDayParams {
    /// Today where the reader is, `2026-12-23`.
    pub date: NaiveDate,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct PhotosOfYearDto {
    pub years_ago: u32,
    /// Newest first.
    pub file_ids: Vec<Uuid>,
}

#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct ArchivedParams {
    /// How many to skip.
    #[serde(default)]
    pub offset: u32,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct ArchivePhotosDto {
    /// At most 1000.
    pub file_ids: Vec<Uuid>,
    /// `false` brings them back.
    pub archived: bool,
}

#[derive(Debug, Serialize, ToSchema, sqlx::FromRow)]
pub struct PhotoFolderDto {
    pub id: Uuid,
    pub name: String,
    pub path: String,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct SetPhotoFoldersDto {
    /// At most 50. None shows the photos of all folders.
    pub folder_ids: Vec<Uuid>,
}

fn pool(state: &AppState) -> Result<&PgPool, AppError> {
    state
        .db_pool
        .as_deref()
        .ok_or_else(|| AppError::internal_error("no database"))
}

fn db(e: sqlx::Error) -> AppError {
    AppError::internal_error(format!("photo library: {e}"))
}

/// The days that count as "this day" `years` ago, the last one excluded.
/// None before the calendar begins.
fn around(today: NaiveDate, years: u32) -> Option<(NaiveDate, NaiveDate)> {
    // 29 February becomes the 28th.
    let day = today.checked_sub_months(Months::new(12 * years))?;
    Some((
        day.checked_sub_days(Days::new(DAYS_AROUND))?,
        day.checked_add_days(Days::new(DAYS_AROUND + 1))?,
    ))
}

/// GET /api/photos/on-this-day — photos and videos of the days around this
/// one in earlier years.
#[utoipa::path(
    get,
    path = "/api/photos/on-this-day",
    params(OnThisDayParams),
    responses(
        (status = 200, description = "Years with photos, the latest first", body = [PhotosOfYearDto]),
        (status = 400, description = "Not a date", body = ApiErrorBody),
        (status = 401, description = "Not signed in", body = ApiErrorBody),
    ),
    tag = "photos"
)]
pub async fn photos_on_this_day(
    State(state): State<Arc<AppState>>,
    caller: AuthUser,
    Query(OnThisDayParams { date }): Query<OnThisDayParams>,
) -> Result<Json<Vec<PhotosOfYearDto>>, AppError> {
    if !(1900..=9999).contains(&date.year()) {
        return Err(AppError::bad_request("not a date of today"));
    }
    let (mut years, mut from, mut to) = (Vec::new(), Vec::new(), Vec::new());
    for ago in 1..=YEARS_BACK {
        if let Some((first, end)) = around(date, ago) {
            years.push(ago as i32);
            from.push(first);
            to.push(end);
        }
    }
    let rows: Vec<(i32, Vec<Uuid>)> = sqlx::query_as(&format!(
        "WITH accessible AS MATERIALIZED (
             SELECT drive_id FROM storage.caller_accessible_drives($1, 'include_in_photo_index')
         )
         SELECT y.ago, p.ids
           FROM unnest($2::int[], $3::date[], $4::date[]) AS y(ago, first, stop)
          CROSS JOIN LATERAL (
             SELECT array_agg(n.id ORDER BY n.media_sort_date DESC, n.id) AS ids
               FROM (
                 SELECT d.id, d.media_sort_date
                   FROM (
                     SELECT DISTINCT ON (fi.blob_hash) fi.id, fi.media_sort_date
                       FROM accessible a
                       JOIN storage.files fi ON fi.drive_id = a.drive_id
                      WHERE NOT fi.is_trashed
                        AND (fi.mime_type LIKE 'image/%' OR fi.mime_type LIKE 'video/%')
                        AND fi.media_sort_date >= y.first::timestamp AT TIME ZONE 'UTC'
                        AND fi.media_sort_date <  y.stop::timestamp AT TIME ZONE 'UTC'
                        {}
                      ORDER BY fi.blob_hash, fi.media_sort_date DESC, fi.id
                   ) d
                  ORDER BY d.media_sort_date DESC, d.id
                  LIMIT $5
               ) n
          ) p
          WHERE p.ids IS NOT NULL
          ORDER BY y.ago",
        shown()
    ))
    .bind(caller.id)
    .bind(&years)
    .bind(&from)
    .bind(&to)
    .bind(PER_YEAR)
    .fetch_all(pool(&state)?)
    .await
    .map_err(db)?;
    Ok(Json(
        rows.into_iter()
            .map(|(ago, file_ids)| PhotosOfYearDto {
                years_ago: ago.unsigned_abs(),
                file_ids,
            })
            .collect(),
    ))
}

/// GET /api/photos/archive — the photos the caller put away, 500 at a time.
#[utoipa::path(
    get,
    path = "/api/photos/archive",
    params(ArchivedParams),
    responses(
        (status = 200, description = "File ids, last archived first", body = [Uuid]),
        (status = 401, description = "Not signed in", body = ApiErrorBody),
    ),
    tag = "photos"
)]
pub async fn list_archived_photos(
    State(state): State<Arc<AppState>>,
    caller: AuthUser,
    Query(ArchivedParams { offset }): Query<ArchivedParams>,
) -> Result<Json<Vec<Uuid>>, AppError> {
    // Whoever lost sight of a drive no longer sees its photos here either.
    sqlx::query_scalar(
        "SELECT f.id
           FROM inplace.photo_archive pa
           JOIN storage.files f ON f.id = pa.file_id
           JOIN storage.caller_accessible_drives($1, 'include_in_photo_index') d
             ON d.drive_id = f.drive_id
          WHERE pa.user_id = $1 AND NOT f.is_trashed
          ORDER BY pa.archived_at DESC, f.id
          LIMIT $2 OFFSET $3",
    )
    .bind(caller.id)
    .bind(ARCHIVE_PAGE)
    .bind(i64::from(offset))
    .fetch_all(pool(&state)?)
    .await
    .map(Json)
    .map_err(db)
}

/// POST /api/photos/archive — hide photos from the caller's photo pages, or
/// show them again. Nobody else notices.
#[utoipa::path(
    post,
    path = "/api/photos/archive",
    request_body = ArchivePhotosDto,
    responses(
        (status = 204, description = "Done"),
        (status = 400, description = "More than 1000 photos", body = ApiErrorBody),
        (status = 401, description = "Not signed in", body = ApiErrorBody),
        (status = 404, description = "A file the caller may not see; nothing changed", body = ApiErrorBody),
    ),
    tag = "photos"
)]
pub async fn archive_photos(
    State(state): State<Arc<AppState>>,
    caller: AuthUser,
    Json(wanted): Json<ArchivePhotosDto>,
) -> Result<StatusCode, AppError> {
    if wanted.file_ids.len() > MOST_FILES {
        return Err(AppError::bad_request("at most 1000 photos at once"));
    }
    let sql = if wanted.archived {
        for id in &wanted.file_ids {
            state
                .authorization
                .require(
                    Subject::User(caller.id),
                    Permission::Read,
                    Resource::File(*id),
                )
                .await?;
        }
        "INSERT INTO inplace.photo_archive (user_id, file_id)
         SELECT $1, f.id FROM storage.files f WHERE f.id = ANY($2)
         ON CONFLICT DO NOTHING"
    } else {
        // Own marks only. Copies archived one by one come back together:
        // any of them would keep the photo hidden.
        "DELETE FROM inplace.photo_archive pa
          USING storage.files f, storage.files named
          WHERE pa.user_id = $1 AND f.id = pa.file_id
            AND named.id = ANY($2) AND named.blob_hash = f.blob_hash"
    };
    sqlx::query(sql)
        .bind(caller.id)
        .bind(&wanted.file_ids)
        .execute(pool(&state)?)
        .await
        .map_err(db)?;
    Ok(StatusCode::NO_CONTENT)
}

/// GET /api/photos/folders — the folders whose photos the caller's photo
/// pages show. None means all.
#[utoipa::path(
    get,
    path = "/api/photos/folders",
    responses(
        (status = 200, description = "The folders, by path", body = [PhotoFolderDto]),
        (status = 401, description = "Not signed in", body = ApiErrorBody),
    ),
    tag = "photos"
)]
pub async fn list_photo_folders(
    State(state): State<Arc<AppState>>,
    caller: AuthUser,
) -> Result<Json<Vec<PhotoFolderDto>>, AppError> {
    folders(pool(&state)?, caller.id)
        .await
        .map(Json)
        .map_err(db)
}

/// PUT /api/photos/folders — choose them anew.
#[utoipa::path(
    put,
    path = "/api/photos/folders",
    request_body = SetPhotoFoldersDto,
    responses(
        (status = 200, description = "The folders now, by path", body = [PhotoFolderDto]),
        (status = 400, description = "More than 50 folders", body = ApiErrorBody),
        (status = 401, description = "Not signed in", body = ApiErrorBody),
        (status = 404, description = "A folder the caller may not see; nothing changed", body = ApiErrorBody),
    ),
    tag = "photos"
)]
pub async fn set_photo_folders(
    State(state): State<Arc<AppState>>,
    caller: AuthUser,
    Json(wanted): Json<SetPhotoFoldersDto>,
) -> Result<Json<Vec<PhotoFolderDto>>, AppError> {
    if wanted.folder_ids.len() > MOST_FOLDERS {
        return Err(AppError::bad_request("at most 50 folders"));
    }
    for id in &wanted.folder_ids {
        state
            .authorization
            .require(
                Subject::User(caller.id),
                Permission::Read,
                Resource::Folder(*id),
            )
            .await?;
    }
    let pool = pool(&state)?;
    store_folders(pool, caller.id, &wanted.folder_ids)
        .await
        .map_err(db)?;
    folders(pool, caller.id).await.map(Json).map_err(db)
}

/// A folder in the trash, or no longer shared, is left out, but stays
/// chosen: it may come back.
async fn folders(pool: &PgPool, user: Uuid) -> sqlx::Result<Vec<PhotoFolderDto>> {
    sqlx::query_as(
        "SELECT fo.id, fo.name, fo.path
           FROM inplace.photo_folders pf
           JOIN storage.folders fo ON fo.id = pf.folder_id
           JOIN storage.caller_accessible_drives($1, 'include_in_photo_index') d
             ON d.drive_id = fo.drive_id
          WHERE pf.user_id = $1 AND NOT fo.is_trashed
          ORDER BY fo.path, fo.id",
    )
    .bind(user)
    .fetch_all(pool)
    .await
}

/// Replace the folders of `user`. The caller has checked that they may see
/// them; the importer brings Nextcloud's `photosSourceFolders`.
pub async fn store_folders(pool: &PgPool, user: Uuid, folders: &[Uuid]) -> sqlx::Result<()> {
    let mut tx = pool.begin().await?;
    sqlx::query("DELETE FROM inplace.photo_folders WHERE user_id = $1")
        .bind(user)
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "INSERT INTO inplace.photo_folders (user_id, folder_id)
         SELECT $1, id FROM storage.folders WHERE id = ANY($2)
         ON CONFLICT DO NOTHING",
    )
    .bind(user)
    .bind(folders)
    .execute(&mut *tx)
    .await?;
    tx.commit().await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn day(s: &str) -> NaiveDate {
        s.parse().unwrap()
    }

    #[test]
    fn a_week_around_the_day_in_an_earlier_year() {
        assert_eq!(
            around(day("2026-12-23"), 1),
            Some((day("2025-12-20"), day("2025-12-27")))
        );
        // The week may reach into the next year, and the day may not exist.
        assert_eq!(
            around(day("2026-12-30"), 2),
            Some((day("2024-12-27"), day("2025-01-03")))
        );
        assert_eq!(
            around(day("2028-02-29"), 1),
            Some((day("2027-02-25"), day("2027-03-04")))
        );
    }
}
