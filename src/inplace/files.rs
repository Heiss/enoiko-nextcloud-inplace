//! `/remote.php/dav/files/<uid>/…` methods upstream's Nextcloud handler does
//! not implement.
//!
//! COPY: upstream answers 405 on the Nextcloud surface while its native
//! `/webdav/` implements it fully (Overwrite, Depth, locks, quota, the
//! overlap rules of #906). The Nextcloud path maps 1:1 onto the native one
//! through the session's chroot, so the request is forwarded there instead
//! of re-implementing COPY.
//!
//! MKCOL: upstream's handler checks only for an existing FOLDER, so MKCOL on
//! a file's path created a folder of the same name beside it — two resources
//! under one URL. It also ignored the request body. [`mkcol_refusal`] runs
//! first and answers what Nextcloud answers for both (litmus
//! `mkcol_over_plain`, `mkcol_with_body`).

use std::sync::Arc;

use axum::{
    body::Body,
    extract::Request,
    http::{Method, StatusCode},
    response::Response,
};

use super::dav::delegate::{self, Upstream};
use crate::common::di::AppState;
use crate::interfaces::errors::AppError;
use crate::interfaces::nextcloud::session::{NcSession, SharedNcSession};
use crate::interfaces::nextcloud::webdav_handler::{
    extract_nc_subpath_from_dest, handle_nc_webdav, nc_resolve_or_fallback, nc_to_internal_path,
};

/// `DAV` and `Allow` of OPTIONS on the Nextcloud files surface (seam in
/// upstream's `handle_options`).
pub const NC_DAV_CLASSES: &str = "1, 2, 3";
/// `MS-Author-Via`, which Windows' WebDAV client and Office read before
/// they write over DAV; the reference sends it.
pub const NC_AUTHOR_VIA: &str = "DAV";
pub const NC_ALLOW: &str = "OPTIONS, GET, HEAD, PUT, PATCH, DELETE, MKCOL, COPY, MOVE, LOCK, UNLOCK, PROPFIND, PROPPATCH, REPORT, SEARCH";

/// A request to the caller's own files tree, shares mounted into it
/// included, as a client would send it to `/remote.php/dav/files/<uid>/`.
pub async fn own_dav(
    state: &Arc<AppState>,
    session: &SharedNcSession,
    method: &str,
    subpath: &str,
    headers: &[(&str, String)],
    body: Body,
) -> Result<Response<Body>, AppError> {
    let uri = format!(
        "/remote.php/dav/files/{}/{}",
        urlencoding::encode(&session.raw_username),
        delegate::encode_path(subpath)
    );
    let mut req = Request::builder()
        .method(Method::from_bytes(method.as_bytes()).unwrap_or(Method::GET))
        .uri(uri);
    for (k, v) in headers {
        req = req.header(*k, v);
    }
    let req = req
        .body(body)
        .map_err(|_| AppError::bad_request("invalid path"))?;
    handle_nc_webdav(state.clone(), req, session.clone(), subpath.to_owned()).await
}

/// The Nextcloud number of the item at `path` in the caller's tree, as
/// its clients see it (share mounts included), and whether it is a folder.
pub async fn number_at(
    state: &Arc<AppState>,
    session: &SharedNcSession,
    path: &str,
) -> Option<(i64, bool)> {
    let body = r#"<?xml version="1.0"?><d:propfind xmlns:d="DAV:" xmlns:oc="http://owncloud.org/ns"><d:prop><oc:fileid/><d:resourcetype/></d:prop></d:propfind>"#;
    let r = own_dav(
        state,
        session,
        "PROPFIND",
        path.trim_start_matches('/'),
        &[("depth", "0".to_owned())],
        Body::from(body),
    )
    .await
    .ok()?;
    if r.status() != StatusCode::MULTI_STATUS {
        return None;
    }
    let bytes = axum::body::to_bytes(r.into_body(), 64 * 1024).await.ok()?;
    let xml = String::from_utf8_lossy(&bytes);
    let start = xml.find("fileid>")? + "fileid>".len();
    let end = xml[start..].find('<')?;
    let n = xml[start..start + end].trim().parse().ok()?;
    Some((n, xml.contains("collection")))
}

/// Create the folder `path` in the caller's tree, and its parents, where
/// missing.
pub async fn ensure_folders(
    state: &Arc<AppState>,
    session: &SharedNcSession,
    path: &[&str],
) -> Result<(), AppError> {
    let mut sub = String::new();
    for seg in path {
        if !sub.is_empty() {
            sub.push('/');
        }
        sub.push_str(seg);
        match own_dav(state, session, "MKCOL", &sub, &[], Body::empty()).await {
            // 405: exists already.
            Ok(r) if r.status().is_success() || r.status() == StatusCode::METHOD_NOT_ALLOWED => {}
            Ok(r) => return Err(write_refused(r.status())),
            Err(e) if e.status_code == StatusCode::METHOD_NOT_ALLOWED => {}
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

/// The error for a write to the tree that was answered with `status`.
pub fn write_refused(status: StatusCode) -> AppError {
    let kind = match status {
        StatusCode::LOCKED => "Locked",
        StatusCode::INSUFFICIENT_STORAGE => "QuotaExceeded",
        StatusCode::PRECONDITION_FAILED => "PreconditionFailed",
        StatusCode::NOT_FOUND => "NotFound",
        _ => "WriteFailed",
    };
    AppError::new(status, format!("write failed ({status})"), kind)
}

/// The answer to a write that an active lock forbids, if any: 423 when the
/// resource (or a depth-infinity ancestor) is locked and the `If` header
/// does not present the token, 412 when the `If` header is false. PUT and
/// PATCH are checked by upstream already, COPY by the native surface it is
/// forwarded to.
///
/// A Nextcloud user lock (`files_lock`) held by someone else refuses with
/// 423 first, for PUT, PATCH, DELETE, MOVE, COPY and user LOCK/UNLOCK.
pub fn lock_refusal(
    state: &AppState,
    req: &Request<Body>,
    session: &NcSession,
    subpath: &str,
) -> Result<LockCheck, AppError> {
    let user_lock = super::file_locks::intent(req, session, subpath);
    Ok(LockCheck {
        user_lock,
        native: native_lock_refusal(state, req, session, subpath)?,
    })
}

/// The two lock checks: the native one is decided already, the user lock
/// needs the database.
pub struct LockCheck {
    user_lock: Option<super::file_locks::Intent>,
    native: Option<Response<Body>>,
}

impl LockCheck {
    pub async fn check(
        self,
        state: &Arc<AppState>,
        session: &NcSession,
    ) -> Result<Option<Response<Body>>, AppError> {
        if let Some(intent) = self.user_lock
            && let Some(refused) = super::file_locks::refusal(state, session, intent).await?
        {
            return Ok(Some(refused));
        }
        Ok(self.native)
    }
}

fn native_lock_refusal(
    state: &AppState,
    req: &Request<Body>,
    session: &NcSession,
    subpath: &str,
) -> Result<Option<Response<Body>>, AppError> {
    use crate::interfaces::api::handlers::webdav_handler::enforce_native_lock;
    let method = req.method().as_str();
    if !matches!(method, "DELETE" | "MOVE" | "PROPPATCH" | "MKCOL") {
        return Ok(None);
    }
    let chroot = session.require_chroot()?;
    let if_header = req.headers().get("if").and_then(|v| v.to_str().ok());
    let store = &state.webdav_lock_store;
    let mut paths = vec![nc_to_internal_path(chroot, subpath)?];
    if method == "MOVE"
        && let Some(dest) = req
            .headers()
            .get("destination")
            .and_then(|v| v.to_str().ok())
            .and_then(|d| extract_nc_subpath_from_dest(d, &session.raw_username))
    {
        paths.push(nc_to_internal_path(chroot, &dest)?);
    }
    Ok(paths
        .iter()
        .find_map(|p| enforce_native_lock(store, if_header, p.trim_end_matches('/'), None)))
}

/// LOCK or UNLOCK `subpath` on the native surface, with the lock root's
/// href rewritten back to the Nextcloud URL.
pub async fn forward_lock(
    state: Arc<AppState>,
    req: Request<Body>,
    session: &NcSession,
    subpath: &str,
) -> Result<Response<Body>, AppError> {
    if super::file_locks::is_user_lock(&req) {
        let lock = req.method().as_str() == "LOCK";
        return super::file_locks::user_lock(&state, lock, session, subpath).await;
    }
    let chroot = session.require_chroot()?;
    let internal = nc_to_internal_path(chroot, subpath)?;
    let (parts, body) = req.into_parts();
    let body = axum::body::to_bytes(body, MAX_LOCK_BODY)
        .await
        .map_err(|_| AppError::payload_too_large("LOCK body too large"))?;
    let mut inner = Request::builder()
        .method(parts.method.clone())
        .uri(format!("/webdav/{}", delegate::encode_path(&internal)));
    for name in ["depth", "timeout", "if", "lock-token", "content-type"] {
        if let Some(v) = parts.headers.get(name) {
            inner = inner.header(name, v);
        }
    }
    let inner = inner
        .body(Body::from(body))
        .map_err(|_| AppError::bad_request("Invalid path"))?;
    let resp = delegate::send(&state, Upstream::Web, inner, Some(&session.user)).await;
    if parts.method.as_str() != "LOCK" {
        return Ok(resp);
    }
    let (mut head, body) = resp.into_parts();
    let bytes = axum::body::to_bytes(body, MAX_LOCK_BODY)
        .await
        .map_err(|_| AppError::internal_error("LOCK response too large"))?;
    let text = String::from_utf8_lossy(&bytes);
    let href =
        crate::interfaces::nextcloud::webdav_handler::nc_href(&session.raw_username, subpath);
    let rewritten = rewrite_lockroot(&text, &href);
    head.headers.remove(axum::http::header::CONTENT_LENGTH);
    Ok(Response::from_parts(head, Body::from(rewritten)))
}

const MAX_LOCK_BODY: usize = 64 * 1024;

/// Replace the `D:lockroot` href of a native LOCK answer, keeping a
/// collection's trailing slash.
fn rewrite_lockroot(xml: &str, nc_href: &str) -> String {
    const OPEN: &str = "<D:lockroot><D:href>";
    let Some(start) = xml.find(OPEN).map(|i| i + OPEN.len()) else {
        return xml.to_owned();
    };
    let Some(len) = xml[start..].find("</D:href>") else {
        return xml.to_owned();
    };
    let old = &xml[start..start + len];
    let mut href = nc_href.trim_end_matches('/').to_owned();
    if old.ends_with('/') {
        href.push('/');
    }
    format!(
        "{}{}{}",
        &xml[..start],
        super::dav::xml::escape(&href),
        &xml[start + len..]
    )
}

/// Largest MKCOL body read to tell "empty" from "has a body".
const MAX_MKCOL_BODY: usize = 4096;

/// COPY `subpath` to the `Destination` header, both on the Nextcloud surface.
pub async fn handle_copy(
    state: Arc<AppState>,
    req: Request<Body>,
    session: &NcSession,
    subpath: &str,
) -> Result<Response<Body>, AppError> {
    if let Some(added) =
        super::dav::photos::add_by_copy(&state, req.headers(), session, subpath).await?
    {
        return Ok(added);
    }
    let chroot = session.require_chroot()?;
    let destination = req
        .headers()
        .get("destination")
        .and_then(|v| v.to_str().ok())
        .ok_or_else(|| AppError::bad_request("Missing Destination header"))?
        .to_owned();
    let dest_subpath = extract_nc_subpath_from_dest(&destination, &session.raw_username)
        .ok_or_else(|| AppError::bad_request("Invalid Destination URL"))?;
    let src = nc_to_internal_path(chroot, subpath)?;
    let dst = nc_to_internal_path(chroot, &dest_subpath)?;

    let mut inner = Request::builder()
        .method("COPY")
        .uri(format!("/webdav/{}", delegate::encode_path(&src)));
    for name in ["depth", "overwrite", "if"] {
        if let Some(v) = req.headers().get(name) {
            inner = inner.header(name, v);
        }
    }
    let inner = inner
        .header(
            "destination",
            format!(
                "{}/webdav/{}",
                crate::common::config::server_base_path(),
                delegate::encode_path(&dst)
            ),
        )
        .body(Body::empty())
        .map_err(|_| AppError::bad_request("Invalid path"))?;
    let resp = delegate::send(&state, Upstream::Web, inner, Some(&session.user)).await;
    // Native COPY answers 201/204 with no body, or an error; pass the status
    // through. A 405 here would mean the native surface refused the scope.
    if resp.status() == StatusCode::METHOD_NOT_ALLOWED {
        tracing::warn!(target: "oxicloud::inplace", src, dst, "native COPY refused the path");
    }
    Ok(resp)
}

/// The answer to a MKCOL that must not reach upstream's handler, if any.
///
/// Nextcloud (sabre/dav) answers 415 to a MKCOL with a body (RFC 4918
/// §9.3: extended MKCOL is not supported) and 405 when ANY resource exists
/// at the URL, file or folder. Consumes the body, which upstream's MKCOL
/// does not read. Existence is probed without an authz check, as upstream's
/// own folder probe does: the path is inside the caller's chroot.
pub async fn mkcol_refusal(
    state: &Arc<AppState>,
    req: Request<Body>,
    session: &NcSession,
    subpath: &str,
) -> Result<Option<Response<Body>>, AppError> {
    let body = axum::body::to_bytes(req.into_body(), MAX_MKCOL_BODY)
        .await
        .map_err(|_| AppError::unsupported_media_type("MKCOL request body is not supported"))?;
    if !body.is_empty() {
        return Ok(Some(status(StatusCode::UNSUPPORTED_MEDIA_TYPE)));
    }
    let chroot = session.require_chroot()?;
    let path = nc_to_internal_path(chroot, subpath)?;
    if !subpath.trim_matches('/').is_empty()
        && nc_resolve_or_fallback(state, &path, chroot.drive_id)
            .await
            .is_some()
    {
        return Ok(Some(status(StatusCode::METHOD_NOT_ALLOWED)));
    }
    Ok(None)
}

fn status(code: StatusCode) -> Response<Body> {
    let mut resp = Response::new(Body::empty());
    *resp.status_mut() = code;
    resp
}

/// Nextcloud refuses a modification time within the first day of the epoch
/// ("must be a valid positive unix timestamp greater than one day").
pub const NC_MTIME_FLOOR_EXCLUSIVE: i64 = 86_400;

/// `X-OC-Mtime` as Nextcloud reads it: integer seconds, or decimal seconds
/// rounded down. `None` for anything else (upstream then ignores the
/// header).
pub fn parse_nc_mtime(raw: &str) -> Option<i64> {
    let raw = raw.trim();
    if let Ok(secs) = raw.parse::<i64>() {
        return Some(secs);
    }
    let (int, frac) = raw.split_once('.')?;
    if int.is_empty() || !frac.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let secs = int.parse::<i64>().ok()?;
    // Rounded toward negative infinity, as PHP's (int) of a positive float
    // truncates and anything not positive is refused anyway.
    Some(if secs < 0 && frac.bytes().any(|b| b != b'0') {
        secs - 1
    } else {
        secs
    })
}

/// Why a Nextcloud-surface mtime is refused. `reason` keys are stable.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NcMtimeRejection {
    /// Not after 1970-01-02T00:00:00Z: zero, negative or uninitialised
    /// clocks, refused by Nextcloud too.
    WithinFirstDay,
    /// Upstream's one-hour future slack, kept (Nextcloud has none).
    TooFarFuture,
}

impl NcMtimeRejection {
    pub fn reason(self) -> &'static str {
        match self {
            Self::WithinFirstDay => "mtime_within_first_day",
            Self::TooFarFuture => {
                crate::application::dtos::timestamp_helpers::ClientMtimeRejection::TooFarFuture
                    .reason()
            }
        }
    }

    pub fn message(self) -> &'static str {
        match self {
            Self::WithinFirstDay => {
                "X-OC-Mtime must be a valid positive unix timestamp greater than one day"
            }
            Self::TooFarFuture => {
                crate::application::dtos::timestamp_helpers::ClientMtimeRejection::TooFarFuture
                    .message()
            }
        }
    }
}

/// Nextcloud's lower bound, upstream's upper bound.
pub fn validate_nc_mtime(secs: i64, now_secs: i64) -> Result<i64, NcMtimeRejection> {
    use crate::application::dtos::timestamp_helpers::CLIENT_MTIME_FUTURE_SLACK_SECS;
    if secs <= NC_MTIME_FLOOR_EXCLUSIVE {
        return Err(NcMtimeRejection::WithinFirstDay);
    }
    if secs > now_secs + CLIENT_MTIME_FUTURE_SLACK_SECS {
        return Err(NcMtimeRejection::TooFarFuture);
    }
    Ok(secs)
}

/// Mirror `ETag` into `OC-ETag` where upstream set only the former.
///
/// Nextcloud sends `OC-ETag` on every file GET and HEAD, and its desktop
/// client prefers it to `ETag` (a proxy may rewrite or weaken the standard
/// header, never the custom one). Upstream sets it on writes only. Applied
/// to the Nextcloud surface as a response map (seam in
/// `interfaces/nextcloud/routes.rs`), so no handler is touched.
pub async fn oc_etag(mut resp: Response) -> Response {
    let headers = resp.headers_mut();
    if !headers.contains_key("oc-etag")
        && let Some(etag) = headers.get(axum::http::header::ETAG).cloned()
    {
        headers.insert("oc-etag", etag);
    }
    resp
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: i64 = 1_797_897_600;

    /// Regression: upstream refused every mtime before 2000 with 400, so an
    /// old file could not be synced; Nextcloud 35 takes anything after the
    /// first day of 1970 and refuses the rest.
    #[test]
    fn nc_mtime_bounds_follow_nextcloud() {
        assert_eq!(validate_nc_mtime(631_152_000, NOW), Ok(631_152_000)); // 1990
        assert_eq!(validate_nc_mtime(86_401, NOW), Ok(86_401));
        for bad in [86_400, 1, 0, -5] {
            assert_eq!(
                validate_nc_mtime(bad, NOW),
                Err(NcMtimeRejection::WithinFirstDay)
            );
        }
        assert_eq!(validate_nc_mtime(NOW + 3_600, NOW), Ok(NOW + 3_600));
        assert_eq!(
            validate_nc_mtime(NOW + 3_601, NOW),
            Err(NcMtimeRejection::TooFarFuture)
        );
    }

    #[test]
    fn lockroot_points_back_at_the_nextcloud_url() {
        let native = "<D:prop><D:lockdiscovery><D:activelock><D:lockroot><D:href>/webdav/admin/a%20b/</D:href></D:lockroot></D:activelock></D:lockdiscovery></D:prop>";
        let out = rewrite_lockroot(native, "/remote.php/dav/files/admin/a%20b");
        assert!(
            out.contains("<D:lockroot><D:href>/remote.php/dav/files/admin/a%20b/</D:href>"),
            "{out}"
        );
        let file = "<D:lockroot><D:href>/webdav/admin/f&amp;g</D:href></D:lockroot>";
        assert_eq!(
            rewrite_lockroot(file, "/remote.php/dav/files/admin/f&g"),
            "<D:lockroot><D:href>/remote.php/dav/files/admin/f&amp;g</D:href></D:lockroot>"
        );
    }

    #[test]
    fn nc_mtime_parses_integers_and_decimals() {
        assert_eq!(parse_nc_mtime("1767225600"), Some(1_767_225_600));
        assert_eq!(parse_nc_mtime("1767225600.7"), Some(1_767_225_600));
        assert_eq!(parse_nc_mtime(" 42 "), Some(42));
        assert_eq!(parse_nc_mtime("-5.5"), Some(-6));
        for bad in ["abc", "", ".5", "1.x", "1e9"] {
            assert_eq!(parse_nc_mtime(bad), None, "{bad}");
        }
    }
}
