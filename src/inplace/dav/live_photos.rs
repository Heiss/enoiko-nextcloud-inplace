//! Live photos: a picture and the short video that belongs to it.
//!
//! The iOS app uploads two files and links them, each with the other's file
//! id in `nc:metadata-files-live-photo`. Nextcloud then treats them as one
//! (measured on 35.0.4): the video is `nc:hidden`, moving, renaming, copying,
//! deleting or restoring one does the same to the other, and what would part
//! them is refused. The link is a dead property, which upstream stores; this
//! module sits before upstream's dispatch of the files tree (a seam in
//! `handle_nc_webdav`) and repeats a request for the other half.
//! Decision `inplace/docs/decisions/nc-photo-facts.md`.

use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, Response, StatusCode, header};
use futures::future::BoxFuture;
use sqlx::PgPool;
use uuid::Uuid;

use super::search::sabre_error;
use super::xml::NC;
use crate::common::di::AppState;
use crate::infrastructure::services::path_resolver_service::ResolvedResource;
use crate::interfaces::errors::AppError;
use crate::interfaces::nextcloud::session::SharedNcSession;
use crate::interfaces::nextcloud::webdav_handler::{
    extract_nc_subpath_from_dest, handle_nc_webdav_tree, nc_resolve_or_fallback,
    nc_to_internal_path,
};

pub const PROPERTY: &str = "metadata-files-live-photo";

/// The other half of a file.
#[derive(Debug, sqlx::FromRow)]
struct Other {
    id: Uuid,
    name: String,
    /// The file asked about is the video.
    is_video: bool,
}

/// Both have to name each other and be in the same folder, or both in the
/// trash.
async fn other(pool: &PgPool, file: Uuid) -> sqlx::Result<Option<Other>> {
    sqlx::query_as(
        "SELECT o.id, o.name, f.mime_type LIKE 'video/%' AS is_video
           FROM storage.files f
           JOIN storage.webdav_dead_properties fl ON fl.file_id = f.id
                AND fl.namespace = $2 AND fl.local_name = $3
           JOIN storage.nextcloud_object_ids oi ON oi.object_type = 'file'
                AND oi.id = CASE WHEN fl.value ~ '^[0-9]{1,18}$' THEN fl.value::bigint END
           JOIN storage.files o ON o.id = oi.object_id AND o.id <> f.id
                AND o.folder_id IS NOT DISTINCT FROM f.folder_id
                AND o.is_trashed = f.is_trashed
           JOIN storage.webdav_dead_properties ol ON ol.file_id = o.id
                AND ol.namespace = $2 AND ol.local_name = $3
           JOIN storage.nextcloud_object_ids fi ON fi.object_type = 'file'
                AND fi.object_id = f.id AND fi.id::text = ol.value
          WHERE f.id = $1",
    )
    .bind(file)
    .bind(NC)
    .bind(PROPERTY)
    .fetch_optional(pool)
    .await
}

/// The file at a path of the caller's own tree.
async fn file_at(state: &Arc<AppState>, session: &SharedNcSession, subpath: &str) -> Option<Uuid> {
    let chroot = session.require_chroot().ok()?;
    let path = nc_to_internal_path(chroot, subpath).ok()?;
    match nc_resolve_or_fallback(state, &path, chroot.drive_id).await? {
        ResolvedResource::File(f) => Uuid::parse_str(&f.id).ok(),
        ResolvedResource::Folder(_) => None,
    }
}

async fn exists(state: &Arc<AppState>, session: &SharedNcSession, subpath: &str) -> bool {
    let Ok(chroot) = session.require_chroot() else {
        return false;
    };
    match nc_to_internal_path(chroot, subpath) {
        Ok(path) => nc_resolve_or_fallback(state, &path, chroot.drive_id)
            .await
            .is_some(),
        Err(_) => false,
    }
}

fn split_name(path: &str) -> (&str, &str) {
    path.rsplit_once('/').unwrap_or(("", path))
}

fn split_ext(name: &str) -> (&str, &str) {
    name.rsplit_once('.').unwrap_or((name, ""))
}

fn in_folder(folder: &str, name: &str) -> String {
    if folder.is_empty() {
        name.to_owned()
    } else {
        format!("{folder}/{name}")
    }
}

/// Where the other half goes when one becomes `to`: next to it, under its
/// name. `None` when the first would get another extension, which would
/// leave the two without a common name.
fn follow(from: &str, to: &str, other_name: &str) -> Option<String> {
    let (folder, name) = split_name(to);
    let (stem, ext) = split_ext(name);
    if ext != split_ext(split_name(from).1).1 {
        return None;
    }
    let (_, other_ext) = split_ext(other_name);
    Some(in_folder(folder, &format!("{stem}.{other_ext}")))
}

/// Seam: a request to the files tree. DELETE, MOVE and COPY of half a live
/// photo are done to both halves.
///
/// Boxed, as is what it calls: inline, the futures of the whole tree lie on
/// the stack several times over, and a build without optimisation ran out of
/// it in the middle of an upload into an album.
pub fn handle(
    state: Arc<AppState>,
    req: Request<Body>,
    session: SharedNcSession,
    subpath: String,
) -> Answer {
    Box::pin(both(state, req, session, subpath))
}

type Answer = BoxFuture<'static, Result<Response<Body>, AppError>>;

fn tree(
    state: Arc<AppState>,
    req: Request<Body>,
    session: SharedNcSession,
    subpath: String,
) -> Answer {
    Box::pin(handle_nc_webdav_tree(state, req, session, subpath))
}

async fn both(
    state: Arc<AppState>,
    req: Request<Body>,
    session: SharedNcSession,
    subpath: String,
) -> Result<Response<Body>, AppError> {
    let method = req.method().clone();
    if !matches!(method.as_str(), "DELETE" | "MOVE" | "COPY") {
        return tree(state, req, session, subpath).await;
    }
    let subpath = subpath.trim_matches('/').to_owned();
    let live = match (&state.db_pool, file_at(&state, &session, &subpath).await) {
        (Some(pool), Some(id)) => other(pool, id)
            .await
            .map_err(|e| AppError::internal_error(format!("live photo: {e}")))?,
        _ => None,
    };
    let Some(live) = live else {
        return tree(state, req, session, subpath).await;
    };
    let from = in_folder(split_name(&subpath).0, &live.name);

    if method.as_str() == "DELETE" {
        if live.is_video {
            return Ok(sabre_error(
                StatusCode::FORBIDDEN,
                "Sabre\\DAV\\Exception\\Forbidden",
                "",
            ));
        }
        let r = tree(state.clone(), req, session.clone(), subpath).await?;
        if r.status().is_success() {
            repeat(&state, &session, "DELETE", &from, &[], Body::empty()).await;
        }
        return Ok(r);
    }

    let to = req
        .headers()
        .get("destination")
        .and_then(|v| v.to_str().ok())
        .and_then(|d| extract_nc_subpath_from_dest(d, &session.raw_username));
    // Not below files/: into an album goes the picture alone.
    let Some(to) = to else {
        return tree(state, req, session, subpath).await;
    };
    let to = to.trim_matches('/').to_owned();
    let copy = method.as_str() == "COPY";
    let Some(other_to) = follow(&subpath, &to, &live.name) else {
        return Ok(parted(copy, &subpath, &to));
    };
    if other_to != from && exists(&state, &session, &other_to).await {
        return Ok(parted(copy, &subpath, &to));
    }
    let r = tree(state.clone(), req, session.clone(), subpath).await?;
    if !r.status().is_success() || other_to == from {
        return Ok(r);
    }
    let destination = format!(
        "{}/remote.php/dav/files/{}/{}",
        crate::common::config::server_base_path(),
        urlencoding::encode(&session.raw_username),
        super::delegate::encode_path(&other_to)
    );
    let headers = [("destination", destination), ("overwrite", "F".to_owned())];
    let done = repeat(
        &state,
        &session,
        method.as_str(),
        &from,
        &headers,
        Body::empty(),
    )
    .await;
    if copy && done {
        link(&state, &session, &to, &other_to).await;
    }
    Ok(r)
}

/// The answers of the reference when only one half could go.
fn parted(copy: bool, from: &str, to: &str) -> Response<Body> {
    if copy {
        sabre_error(
            StatusCode::FORBIDDEN,
            "Sabre\\DAV\\Exception\\Forbidden",
            "Copy did not proceed",
        )
    } else {
        sabre_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Sabre\\DAV\\Exception",
            &format!("Failed to rename /{from} to /{to}"),
        )
    }
}

/// The same for the other half, with every check of a request of its own.
/// The first half is done, so a refusal is only noted.
async fn repeat(
    state: &Arc<AppState>,
    session: &SharedNcSession,
    method: &str,
    subpath: &str,
    headers: &[(&str, String)],
    body: Body,
) -> bool {
    let uri = format!(
        "/remote.php/dav/files/{}/{}",
        urlencoding::encode(&session.raw_username),
        super::delegate::encode_path(subpath)
    );
    let mut req = Request::builder().method(method).uri(uri);
    for (name, value) in headers {
        req = req.header(*name, value);
    }
    let r = match req.body(body) {
        Ok(req) => {
            handle_nc_webdav_tree(state.clone(), req, session.clone(), subpath.to_owned()).await
        }
        Err(_) => return false,
    };
    let status = match r {
        Ok(r) if r.status().is_success() => return true,
        Ok(r) => r.status().to_string(),
        Err(e) => e.message,
    };
    tracing::warn!(target: "oxicloud::inplace", method, status, "half of a live photo stayed");
    false
}

/// Copies are linked to each other rather than to the originals.
async fn link(state: &Arc<AppState>, session: &SharedNcSession, a: &str, b: &str) {
    let mut ids = Vec::new();
    for path in [a, b] {
        // In a share mounted into the tree: the copies stay unlinked.
        let (Some(nc), Some(id)) = (&state.nextcloud, file_at(state, session, path).await) else {
            return;
        };
        let known = nc.file_ids.get_or_create_file_ids(&[&id.to_string()]).await;
        match known.ok().and_then(|ids| ids.get(&id).copied()) {
            Some(number) => ids.push(number),
            None => return,
        }
    }
    for (path, other) in [(a, ids[1]), (b, ids[0])] {
        let body = format!(
            "<d:propertyupdate xmlns:d=\"DAV:\" xmlns:nc=\"{NC}\"><d:set><d:prop>\
             <nc:{PROPERTY}>{other}</nc:{PROPERTY}></d:prop></d:set></d:propertyupdate>"
        );
        let xml = [(header::CONTENT_TYPE.as_str(), "application/xml".to_owned())];
        repeat(state, session, "PROPPATCH", path, &xml, body.into()).await;
    }
}

/// Seam: the other half of an item in the trash, as the trash bin names it.
pub async fn in_trash(state: &AppState, subpath: &str) -> Option<String> {
    let id = Uuid::parse_str(subpath.strip_prefix("trash/")?).ok()?;
    let other = other(state.db_pool.as_ref()?, id).await.ok()??;
    Some(format!("trash/{}", other.id))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_other_half_keeps_its_extension_and_takes_the_name() {
        let to = |from, to| follow(from, to, "IMG_1.MOV");
        assert_eq!(to("a/IMG_1.HEIC", "a/Sea.HEIC").unwrap(), "a/Sea.MOV");
        assert_eq!(to("a/IMG_1.HEIC", "IMG_1.HEIC").unwrap(), "IMG_1.MOV");
        assert_eq!(to("IMG_1.jpg", "b/c/x.y.jpg").unwrap(), "b/c/x.y.MOV");
        assert_eq!(to("IMG_1.jpg", "IMG_1.JPG"), None);
        assert_eq!(to("IMG_1.jpg", "IMG_1"), None);
    }
}
