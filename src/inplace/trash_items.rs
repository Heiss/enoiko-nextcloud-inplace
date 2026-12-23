//! What is inside the trash bin's items: opening a deleted folder, reading
//! a deleted file, and taking one file or folder out of a deleted folder.
//!
//! Upstream's trash is a flat list whose items come back or go as a whole.
//! Nextcloud's clients open a deleted folder like any other and restore or
//! delete one thing in it; upstream answered 405 to the first and 500 to the
//! second.
//!
//! **Taking something out** makes it a trash item of its own first, below
//! the caller's root, and then leaves it to upstream's trash service: quota,
//! content references and hooks are its business. If that fails the item goes
//! back to where it was in the deleted folder. Nextcloud restores such an item
//! to the root too, and calls it `name (restored)` where that is taken.
//!
//! A name in a deleted folder may stand for two things: a file deleted by
//! itself and one of the same name deleted with the folder. Only the second
//! is shown; the first comes to light when the folder is restored, as in
//! upstream's own page. An address that is not one thing is nothing.
//!
//! Decision: `inplace/docs/decisions/nc-trash-bin.md`.

use std::sync::Arc;

use axum::body::Body;
use axum::http::{HeaderMap, HeaderValue, Method, Response, StatusCode, header};
use chrono::{DateTime, Utc};
use sqlx::PgPool;
use uuid::Uuid;

use super::dav::delegate::encode_path;
use super::dav::http_date;
use super::dav::xml::escape;
use crate::application::ports::authorization_ports::AuthorizationEngine;
use crate::application::ports::trash_ports::TrashUseCase;
use crate::common::di::AppState;
use crate::domain::services::authorization::{Permission, Resource, Subject};
use crate::interfaces::errors::AppError;
use crate::interfaces::nextcloud::session::NcSession;
use crate::interfaces::nextcloud::webdav_handler::strip_chroot_prefix;

/// How many names are tried before a restore gives up.
const NAMES: usize = 100;

#[derive(Debug, Clone, sqlx::FromRow)]
struct Item {
    id: Uuid,
    is_folder: bool,
    name: String,
    size: i64,
    mime: String,
    blob_hash: Option<String>,
    trashed_at: DateTime<Utc>,
    nc_id: Option<i64>,
    deleted_by: Option<Uuid>,
    parent: Option<Uuid>,
}

/// `$1` is an id, `$2` whether it is that item or the folder it is in.
const ITEMS: &str = "
    SELECT f.id, TRUE AS is_folder, f.name,
           COALESCE((SELECT sum(i.size) FROM storage.files i
                       JOIN storage.folders d ON d.id = i.folder_id
                      WHERE d.lpath <@ f.lpath AND i.is_trashed
                        AND i.original_folder_id IS NULL), 0)::bigint AS size,
           '' AS mime, NULL::text AS blob_hash,
           COALESCE(f.trashed_at, f.updated_at) AS trashed_at, o.id AS nc_id,
           f.updated_by AS deleted_by, f.parent_id AS parent
      FROM storage.folders f
      LEFT JOIN storage.nextcloud_object_ids o
             ON o.object_type = 'folder' AND o.object_id = f.id
     WHERE f.is_trashed AND CASE WHEN $2 THEN f.id = $1
                ELSE f.parent_id = $1 AND f.original_parent_id IS NULL END
    UNION ALL
    SELECT f.id, FALSE, f.name, f.size, f.mime_type, f.blob_hash::text,
           COALESCE(f.trashed_at, f.updated_at), o.id, f.updated_by, f.folder_id
      FROM storage.files f
      LEFT JOIN storage.nextcloud_object_ids o
             ON o.object_type = 'file' AND o.object_id = f.id
     WHERE f.is_trashed AND CASE WHEN $2 THEN f.id = $1
                ELSE f.folder_id = $1 AND f.original_folder_id IS NULL END
     ORDER BY 2 DESC, 3";

fn db(e: sqlx::Error) -> AppError {
    AppError::internal_error(format!("trash items: {e}"))
}

async fn items(pool: &PgPool, id: Uuid, itself: bool) -> Result<Vec<Item>, AppError> {
    sqlx::query_as(ITEMS)
        .bind(id)
        .bind(itself)
        .fetch_all(pool)
        .await
        .map_err(db)
}

fn status(code: StatusCode) -> Response<Body> {
    let mut r = Response::new(Body::empty());
    *r.status_mut() = code;
    r
}

/// What an address below `trash/` names.
struct Found {
    item: Item,
    /// Where it was, from the caller's root.
    location: String,
}

/// `path` is what follows `trash/`: an item of the caller's trash, by either
/// of its names, and then names in it.
async fn find(
    state: &Arc<AppState>,
    pool: &PgPool,
    session: &NcSession,
    path: &str,
) -> Result<Option<Found>, AppError> {
    let mut names = path.trim_matches('/').split('/');
    let Some(first) = names.next().filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    let first =
        super::trash::resolve_subpath(state, session.user.id, format!("trash/{first}")).await;
    let Some(id) = first
        .strip_prefix("trash/")
        .and_then(|s| Uuid::parse_str(s).ok())
    else {
        return Ok(None);
    };
    let Some(trash) = state.trash_service.as_ref() else {
        return Ok(None);
    };
    // The caller's own trash, as upstream's service sees it: this is what
    // decides whether they may see the item and what is in it.
    let mine = trash.get_trash_items(session.user.id).await?;
    let chroot = session.require_chroot()?;
    let Some((dto, location)) = mine
        .iter()
        .find(|i| i.id == id.to_string())
        .and_then(|i| Some((i, strip_chroot_prefix(chroot, &i.original_path)?)))
    else {
        return Ok(None);
    };
    let Ok(id) = Uuid::parse_str(&dto.original_id) else {
        return Ok(None);
    };
    let Some(mut item) = items(pool, id, true).await?.pop() else {
        return Ok(None);
    };
    let mut location = location.to_owned();
    for name in names {
        let mut here = items(pool, item.id, false).await?;
        here.retain(|i| i.name == name);
        if here.len() != 1 {
            return Ok(None);
        }
        item = here.remove(0);
        location = format!("{location}/{name}");
    }
    Ok(Some(Found { item, location }))
}

/// Seam (`trashbin_handler::handle_nc_trashbin`): the answer to a request
/// for an item of the trash bin or for something in one. `None` for the bin
/// itself, for restoring and deleting whole items, and for other methods:
/// those are upstream's. `subpath` follows `/remote.php/dav/trashbin/{user}/`.
pub async fn serve(
    state: &Arc<AppState>,
    method: &Method,
    headers: &HeaderMap,
    session: &NcSession,
    subpath: &str,
) -> Result<Option<Response<Body>>, AppError> {
    let Some(path) = subpath.trim_matches('/').strip_prefix("trash/") else {
        return Ok(None);
    };
    let whole = !path.contains('/');
    let (method, depth) = match method.as_str() {
        "PROPFIND" => {
            let zero = headers.get("depth").is_some_and(|d| d.as_bytes() == b"0");
            ("PROPFIND", !zero)
        }
        "GET" => ("GET", false),
        "HEAD" => ("HEAD", false),
        "MOVE" if !whole => ("MOVE", false),
        "DELETE" if !whole => ("DELETE", false),
        "PUT" | "MKCOL" | "PROPPATCH" | "COPY" => {
            return Ok(Some(status(StatusCode::FORBIDDEN)));
        }
        _ => return Ok(None),
    };
    let restores = headers
        .get("destination")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|d| d.contains("/dav/trashbin/") && d.contains("/restore/"));
    let pool = state
        .db_pool
        .clone()
        .ok_or_else(|| AppError::internal_error("Database not available"))?;
    let Some(found) = find(state, &pool, session, path).await? else {
        return Ok(Some(status(StatusCode::NOT_FOUND)));
    };
    Ok(Some(match method {
        "PROPFIND" => listing(&pool, session, path, &found, depth).await?,
        "MOVE" if !restores => status(StatusCode::FORBIDDEN),
        "MOVE" => restore(state, &pool, session, &found.item).await?,
        "DELETE" => {
            take_out(state, &pool, session, &found.item).await?;
            finish(
                &pool,
                &found.item,
                trash(state)?
                    .delete_permanently(&found.item.id.to_string(), session.user.id)
                    .await,
            )
            .await?;
            status(StatusCode::NO_CONTENT)
        }
        _ if found.item.is_folder => status(StatusCode::METHOD_NOT_ALLOWED),
        _ => content(state, &found.item, method == "HEAD").await?,
    }))
}

fn trash(
    state: &Arc<AppState>,
) -> Result<&Arc<crate::application::services::trash_service::TrashService>, AppError> {
    state
        .trash_service
        .as_ref()
        .ok_or_else(|| AppError::internal_error("Trash service not available"))
}

async fn content(
    state: &Arc<AppState>,
    item: &Item,
    head: bool,
) -> Result<Response<Body>, AppError> {
    let hash = item
        .blob_hash
        .as_deref()
        .ok_or_else(|| AppError::not_found("File not found"))?;
    let body = if head {
        Body::empty()
    } else {
        Body::from_stream(state.core.blob_handler.read_blob_stream(hash).await?)
    };
    let mut r = Response::new(body);
    let name = urlencoding::encode(&item.name);
    let h = r.headers_mut();
    h.insert(header::CONTENT_LENGTH, HeaderValue::from(item.size.max(0)));
    for (key, value) in [
        (header::CONTENT_TYPE, item.mime.clone()),
        (
            header::LAST_MODIFIED,
            http_date(item.trashed_at.timestamp()),
        ),
        (
            header::CONTENT_DISPOSITION,
            format!("attachment; filename*=UTF-8''{name}; filename=\"{name}\""),
        ),
    ] {
        if let Ok(value) = HeaderValue::from_str(&value) {
            h.insert(key, value);
        }
    }
    Ok(r)
}

async fn listing(
    pool: &PgPool,
    session: &NcSession,
    path: &str,
    found: &Found,
    children: bool,
) -> Result<Response<Body>, AppError> {
    let inside = if children && found.item.is_folder {
        items(pool, found.item.id, false).await?
    } else {
        Vec::new()
    };
    let base = format!(
        "{}/remote.php/dav/trashbin/{}/trash/{}",
        crate::common::config::server_base_path(),
        session.raw_username,
        encode_path(path.trim_matches('/')),
    );
    let mut xml = String::from(
        "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<d:multistatus xmlns:d=\"DAV:\" \
         xmlns:oc=\"http://owncloud.org/ns\" xmlns:nc=\"http://nextcloud.org/ns\">",
    );
    let mut who = Deleters::default();
    who.write(pool, &mut xml, &base, &found.location, &found.item)
        .await;
    for i in &inside {
        let href = format!("{base}/{}", urlencoding::encode(&i.name));
        let location = format!("{}/{}", found.location, i.name);
        who.write(pool, &mut xml, &href, &location, i).await;
    }
    xml.push_str("</d:multistatus>");
    let mut r = Response::new(Body::from(xml));
    *r.status_mut() = StatusCode::MULTI_STATUS;
    r.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/xml; charset=utf-8"),
    );
    Ok(r)
}

/// Uids and names of whoever deleted things, each looked up once.
#[derive(Default)]
struct Deleters(std::collections::HashMap<Uuid, (String, String)>);

impl Deleters {
    async fn of(&mut self, pool: &PgPool, id: Uuid) -> (String, String) {
        if let Some(known) = self.0.get(&id) {
            return known.clone();
        }
        let uid: String = sqlx::query_scalar(
            "SELECT COALESCE(n.nc_uid, u.username::text, '') FROM auth.users u
               LEFT JOIN inplace.nc_uids n ON n.user_id = u.id WHERE u.id = $1",
        )
        .bind(id)
        .fetch_optional(pool)
        .await
        .ok()
        .flatten()
        .unwrap_or_default();
        let name = super::nc_profile::display_name(Some(pool), id, &uid)
            .await
            .to_string();
        self.0.insert(id, (uid.clone(), name.clone()));
        (uid, name)
    }

    async fn write(&mut self, pool: &PgPool, xml: &mut String, href: &str, at: &str, i: &Item) {
        let (uid, name) = match i.deleted_by {
            Some(id) => self.of(pool, id).await,
            None => Default::default(),
        };
        let time = i.trashed_at.timestamp();
        let (slash, kind, file) = if i.is_folder {
            (
                "/",
                "<d:resourcetype><d:collection/></d:resourcetype>",
                String::new(),
            )
        } else {
            (
                "",
                "<d:resourcetype/>",
                format!(
                    "<d:getcontentlength>{}</d:getcontentlength>\
                     <d:getcontenttype>{}</d:getcontenttype>",
                    i.size,
                    escape(&i.mime)
                ),
            )
        };
        let id = i.nc_id.map_or(String::new(), |id| {
            format!("<oc:fileid>{id}</oc:fileid><oc:id>{id}</oc:id>")
        });
        let (item, at) = (escape(&i.name), escape(at));
        xml.push_str(&format!(
            "<d:response><d:href>{}{slash}</d:href><d:propstat><d:prop>\
             <d:displayname>{item}</d:displayname>\
             <d:getlastmodified>{}</d:getlastmodified><d:getetag>{time}</d:getetag>{kind}{file}{id}\
             <oc:permissions>GD</oc:permissions><oc:size>{}</oc:size>\
             <nc:has-preview>{}</nc:has-preview>\
             <nc:trashbin-filename>{item}</nc:trashbin-filename>\
             <nc:trashbin-original-location>{at}</nc:trashbin-original-location>\
             <nc:trashbin-title>{at}</nc:trashbin-title>\
             <nc:trashbin-deletion-time>{time}</nc:trashbin-deletion-time>\
             <nc:trashbin-deleted-by-id>{}</nc:trashbin-deleted-by-id>\
             <nc:trashbin-deleted-by-display-name>{}</nc:trashbin-deleted-by-display-name>\
             </d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response>",
            escape(href),
            http_date(time),
            i.size,
            i.mime.starts_with("image/"),
            escape(&uid),
            escape(&name),
        ));
    }
}

/// Make `item`, which is inside a deleted folder, a trash item of its own.
/// Its original place is then the caller's root.
async fn take_out(
    state: &Arc<AppState>,
    pool: &PgPool,
    session: &NcSession,
    item: &Item,
) -> Result<(), AppError> {
    let resource = if item.is_folder {
        Resource::Folder(item.id)
    } else {
        Resource::File(item.id)
    };
    state
        .authorization
        .require(Subject::User(session.user.id), Permission::Delete, resource)
        .await?;
    let root = Uuid::parse_str(&session.require_chroot()?.id)
        .map_err(|_| AppError::internal_error("bad id"))?;
    // Only from where it was found: a second request finds nothing to move.
    let sql = if item.is_folder {
        "UPDATE storage.folders SET parent_id = $2, original_parent_id = $2
          WHERE id = $1 AND is_trashed AND parent_id = $3"
    } else {
        "UPDATE storage.files SET folder_id = $2, original_folder_id = $2
          WHERE id = $1 AND is_trashed AND folder_id = $3"
    };
    let done = sqlx::query(sql)
        .bind(item.id)
        .bind(root)
        .bind(item.parent)
        .execute(pool)
        .await
        .map_err(db)?;
    if done.rows_affected() == 0 {
        return Err(AppError::not_found("Item not found"));
    }
    Ok(())
}

/// Pass on `result`; if it is a failure, `item` is put back where it was.
async fn finish<T, E: Into<AppError>>(
    pool: &PgPool,
    item: &Item,
    result: Result<T, E>,
) -> Result<T, AppError> {
    let error = match result {
        Ok(v) => return Ok(v),
        Err(e) => e.into(),
    };
    let sql = if item.is_folder {
        "UPDATE storage.folders SET parent_id = $2, original_parent_id = NULL, name = $3
          WHERE id = $1 AND is_trashed"
    } else {
        "UPDATE storage.files SET folder_id = $2, original_folder_id = NULL, name = $3
          WHERE id = $1 AND is_trashed"
    };
    if let Err(e) = sqlx::query(sql)
        .bind(item.id)
        .bind(item.parent)
        .bind(&item.name)
        .execute(pool)
        .await
    {
        // It stays in the trash, as an item of its own.
        tracing::warn!(target: "oxicloud::nc", "trash item {} not put back: {e}", item.id);
    }
    Err(error)
}

async fn restore(
    state: &Arc<AppState>,
    pool: &PgPool,
    session: &NcSession,
    item: &Item,
) -> Result<Response<Body>, AppError> {
    take_out(state, pool, session, item).await?;
    let done = async {
        if let Some(name) = free_name(pool, session, item).await? {
            let sql = if item.is_folder {
                "UPDATE storage.folders SET name = $2 WHERE id = $1 AND is_trashed"
            } else {
                "UPDATE storage.files SET name = $2 WHERE id = $1 AND is_trashed"
            };
            sqlx::query(sql)
                .bind(item.id)
                .bind(name)
                .execute(pool)
                .await
                .map_err(db)?;
        }
        trash(state)?
            .restore_item(&item.id.to_string(), session.user.id)
            .await
            .map_err(AppError::from)
    }
    .await;
    finish(pool, item, done).await?;
    Ok(status(StatusCode::CREATED))
}

/// `name (restored).ext` when the root has a `name.ext`; `None` when it can
/// keep its name.
async fn free_name(
    pool: &PgPool,
    session: &NcSession,
    item: &Item,
) -> Result<Option<String>, AppError> {
    let root = Uuid::parse_str(&session.require_chroot()?.id)
        .map_err(|_| AppError::internal_error("bad id"))?;
    let taken: Vec<String> = sqlx::query_scalar(
        "SELECT name FROM storage.folders WHERE parent_id = $1 AND NOT is_trashed
          UNION ALL SELECT name FROM storage.files WHERE folder_id = $1 AND NOT is_trashed",
    )
    .bind(root)
    .fetch_all(pool)
    .await
    .map_err(db)?;
    Ok((0..NAMES)
        .map(|n| restored_name(&item.name, n))
        .find(|name| !taken.contains(name))
        .filter(|name| *name != item.name))
}

/// Measured: folders and names that begin with a dot are treated alike.
fn restored_name(name: &str, n: usize) -> String {
    let (stem, ext) = match name.rsplit_once('.') {
        Some((stem, ext)) => (stem, format!(".{ext}")),
        None => (name, String::new()),
    };
    match n {
        0 => name.to_owned(),
        1 => format!("{stem} (restored){ext}"),
        n => format!("{stem} (restored {n}){ext}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn restored_names_are_nextclouds() {
        assert_eq!(restored_name("a.txt", 0), "a.txt");
        assert_eq!(restored_name("a.txt", 1), "a (restored).txt");
        assert_eq!(restored_name("a.txt", 2), "a (restored 2).txt");
        assert_eq!(restored_name("sub", 1), "sub (restored)");
        assert_eq!(restored_name("v1.2", 1), "v1 (restored).2");
        assert_eq!(restored_name(".env", 1), " (restored).env");
    }
}
