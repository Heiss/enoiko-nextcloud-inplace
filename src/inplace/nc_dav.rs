//! Run a WebDAV request on an account's Nextcloud file tree from inside
//! the layer, through upstream's Nextcloud handler (and with it the
//! layer's share mounts), as the account's own client would. Used where
//! an OCS API works on files by path: Notes, direct editing.

use std::sync::Arc;

use axum::{body::Body, extract::Request, http::Method, response::Response};

use super::dav::delegate;
use crate::common::di::AppState;
use crate::interfaces::errors::AppError;
use crate::interfaces::nextcloud::session::SharedNcSession;
use crate::interfaces::nextcloud::webdav_handler;

/// `subpath` is relative to the session's root, decoded.
pub(super) async fn call(
    state: &Arc<AppState>,
    session: &SharedNcSession,
    method: &str,
    subpath: &str,
    headers: &[(&str, String)],
    body: Body,
) -> Result<Response, AppError> {
    let subpath = subpath.trim_start_matches('/');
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
    webdav_handler::handle_nc_webdav(state.clone(), req, session.clone(), subpath.to_owned()).await
}
