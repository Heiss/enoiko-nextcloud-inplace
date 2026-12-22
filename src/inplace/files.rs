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
