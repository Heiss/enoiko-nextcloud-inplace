//! `PUT` into an album: upload a photo and add it in one request.
//!
//! The file goes to the folder `Photos` of whoever uploads, created when
//! missing, as `name.jpg`, `name (2).jpg`, …: a new name never replaces a
//! file. Only the exact name an album lists a photo under (`<fileid>-<name>`)
//! writes to that photo, and only for the account it belongs to.
//!
//! Decision: `inplace/docs/decisions/nc-photo-albums.md`.

use std::collections::HashSet;
use std::sync::{Arc, LazyLock, Mutex, PoisonError};

use axum::{
    body::Body,
    extract::Request,
    http::{HeaderName, HeaderValue, StatusCode, header},
    response::Response,
};
use uuid::Uuid;

use super::albums::{Album, Albums, Photo};
use super::photos::tree_of;
use crate::common::di::AppState;
use crate::inplace::files::{ensure_folders, own_dav};
use crate::interfaces::errors::AppError;
use crate::interfaces::nextcloud::session::SharedNcSession;
use crate::interfaces::nextcloud::webdav_handler::handle_nc_webdav_own;

/// Nextcloud's default for the setting "Photos upload folder".
const FOLDER: &str = "Photos";

/// A name an upload is about to use. Two uploads of `image.jpg` at once must
/// not both find it free: the later one would replace the other's file.
struct Reserved(Uuid, String);

static RESERVED: LazyLock<Mutex<HashSet<(Uuid, String)>>> = LazyLock::new(Mutex::default);

impl Reserved {
    fn new(user: Uuid, name: &str) -> Option<Self> {
        // The file system of a client may not tell cases apart.
        let key = name.to_lowercase();
        let mut all = RESERVED.lock().unwrap_or_else(PoisonError::into_inner);
        // Not `then_some`: it would make the guard, and drop it, for a name
        // that is taken too, and dropping it frees the name.
        all.insert((user, key.clone())).then(|| Self(user, key))
    }
}

impl Drop for Reserved {
    fn drop(&mut self) {
        let mut all = RESERVED.lock().unwrap_or_else(PoisonError::into_inner);
        all.remove(&(self.0, std::mem::take(&mut self.1)));
    }
}

/// `a.jpg` as the `n`th file of that name: `a (2).jpg`.
fn numbered(name: &str, n: usize) -> String {
    if n == 1 {
        return name.to_owned();
    }
    match name.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() => format!("{stem} ({n}).{ext}"),
        _ => format!("{name} ({n})"),
    }
}

pub(super) async fn put(
    state: &Arc<AppState>,
    session: &SharedNcSession,
    albums: &Albums<'_>,
    album: &Album,
    name: &str,
    req: Request,
) -> Result<Response, AppError> {
    if req.headers().contains_key(header::CONTENT_RANGE) {
        return Err(AppError::bad_request("an upload is a whole file"));
    }
    match albums.photo(album, name).await {
        // A photo of the album. The number alone does not say so: a client's
        // own `12-beach.jpg` must not replace photo 12.
        Ok(photo) if photo.segment() == name => {
            return replace(state, session, &photo, req).await;
        }
        Ok(_) => {}
        Err(e) if e.status_code == StatusCode::NOT_FOUND => {}
        Err(e) => return Err(e),
    }

    ensure_folders(state, session, &[FOLDER]).await?;
    let (subpath, _reserved) = free_name(state, session, name).await?;
    let mut headers = vec![("if-none-match", "*".to_owned())];
    for (key, of) in [
        ("content-type", header::CONTENT_TYPE),
        ("content-length", header::CONTENT_LENGTH),
    ] {
        if let Some(v) = req.headers().get(of).and_then(|v| v.to_str().ok()) {
            headers.push((key, v.to_owned()));
        }
    }
    let mut r = own_dav(state, session, "PUT", &subpath, &headers, req.into_body()).await?;
    if !r.status().is_success() {
        return Ok(r);
    }
    let id = r.headers().get("oc-fileid").cloned();
    let (nc_id, file) = stored(state, id).await?;
    albums.add(album, file).await?;
    // The bare number here, unlike below files/.
    r.headers_mut().insert(
        HeaderName::from_static("oc-fileid"),
        HeaderValue::from(nc_id),
    );
    Ok(r)
}

/// New content for a photo that a collection shows.
pub(super) async fn replace(
    state: &Arc<AppState>,
    session: &SharedNcSession,
    photo: &Photo,
    mut req: Request,
) -> Result<Response, AppError> {
    if photo.by != session.user.id {
        tracing::info!(
            target: "audit",
            event = "photo_album.denied",
            reason = "not_the_contributor",
            caller_id = %session.user.id,
            resource_id = %photo.file.id,
            "👮🏻‍♂️ photo in an album not replaced: someone else added it",
        );
        return Err(AppError::forbidden("someone else added this photo"));
    }
    req.headers_mut().remove("x-oc-mtime");
    let tree = tree_of(state, session.user.clone(), photo).await?;
    handle_nc_webdav_own(state.clone(), req, tree, photo.file.name.clone()).await
}

/// The first free name for `name` in the folder, kept until the guard drops.
async fn free_name(
    state: &Arc<AppState>,
    session: &SharedNcSession,
    name: &str,
) -> Result<(String, Reserved), AppError> {
    for n in 1..10_000 {
        let candidate = numbered(name, n);
        let Some(reserved) = Reserved::new(session.user.id, &candidate) else {
            continue;
        };
        let subpath = format!("{FOLDER}/{candidate}");
        let depth = [("depth", "0".to_owned())];
        match own_dav(state, session, "PROPFIND", &subpath, &depth, Body::empty()).await {
            Ok(r) if r.status() == StatusCode::NOT_FOUND => return Ok((subpath, reserved)),
            Ok(_) => {}
            Err(e) if e.status_code == StatusCode::NOT_FOUND => return Ok((subpath, reserved)),
            Err(e) => return Err(e),
        }
    }
    Err(AppError::conflict("no free name for the photo"))
}

/// Which file has this `OC-FileId`.
async fn stored(state: &AppState, id: Option<HeaderValue>) -> Result<(i64, Uuid), AppError> {
    let unknown = || AppError::internal_error("the uploaded photo has no number");
    let ids = &state.nextcloud.as_ref().ok_or_else(unknown)?.file_ids;
    let id = id
        .as_ref()
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_suffix(ids.instance_id()))
        .and_then(|v| v.parse::<i64>().ok())
        .ok_or_else(unknown)?;
    let file = ids.get_oxicloud_id(id).await.map_err(|_| unknown())?;
    Ok((id, Uuid::parse_str(&file).map_err(|_| unknown())?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_taken_name_gets_a_number_before_its_ending() {
        assert_eq!(numbered("a.jpg", 1), "a.jpg");
        assert_eq!(numbered("a.b.jpg", 2), "a.b (2).jpg");
        assert_eq!(numbered("scan", 3), "scan (3)");
        assert_eq!(numbered(".jpg", 2), ".jpg (2)");
    }

    /// Two uploads of one name at the same time once could have shared it.
    #[test]
    fn a_name_is_reserved_until_the_upload_is_done() {
        let (alice, bob) = (Uuid::new_v4(), Uuid::new_v4());
        let first = Reserved::new(alice, "a.jpg").expect("free");
        assert!(Reserved::new(alice, "A.JPG").is_none());
        assert!(Reserved::new(bob, "a.jpg").is_some());
        drop(first);
        assert!(Reserved::new(alice, "a.jpg").is_some());
    }
}
