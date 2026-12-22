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

use axum::{body::Body, extract::Request, http::StatusCode, response::Response};

use super::dav::delegate::{self, Upstream};
use crate::common::di::AppState;
use crate::interfaces::errors::AppError;
use crate::interfaces::nextcloud::session::NcSession;
use crate::interfaces::nextcloud::webdav_handler::{
    extract_nc_subpath_from_dest, nc_resolve_or_fallback, nc_to_internal_path,
};

/// Largest MKCOL body read to tell "empty" from "has a body".
const MAX_MKCOL_BODY: usize = 4096;

/// COPY `subpath` to the `Destination` header, both on the Nextcloud surface.
pub async fn handle_copy(
    state: Arc<AppState>,
    req: Request<Body>,
    session: &NcSession,
    subpath: &str,
) -> Result<Response<Body>, AppError> {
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
