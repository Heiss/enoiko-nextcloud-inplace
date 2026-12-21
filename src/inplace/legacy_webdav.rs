//! `/remote.php/webdav/`, Nextcloud's pre-v2 file endpoint, served in place.
//!
//! Nextcloud still serves the user's tree there, with hrefs under
//! `/remote.php/webdav/`, and older or third-party clients (password
//! managers, office apps, rclone setups, scripts) are configured with that
//! URL. Upstream answered every method with a 301 to `/remote.php/dav/files/…`
//! — a redirect a PROPFIND, PUT or MOVE client does not follow — and built
//! the target from the lowercase username.
//!
//! Each request is handed to upstream's Nextcloud WebDAV handler as the
//! equivalent `/remote.php/dav/files/<uid>/…` request (`Destination`
//! included), and the `<d:href>` values of an XML answer are mapped back.
//! Only hrefs are touched, so a property value that happens to contain the
//! path is left alone.

use std::sync::Arc;

use axum::body::Body;
use axum::extract::{Path, Request, State};
use axum::http::{HeaderValue, Uri};
use axum::response::{IntoResponse, Response};

use super::dav::delegate;
use crate::common::di::AppState;
use crate::interfaces::nextcloud::session::SharedNcSession;
use crate::interfaces::nextcloud::webdav_handler;

const LEGACY: &str = "/remote.php/webdav";

fn files_prefix(uid: &str) -> String {
    format!(
        "{}/remote.php/dav/files/{}",
        crate::common::config::server_base_path(),
        urlencoding::encode(uid)
    )
}

fn legacy_prefix() -> String {
    format!("{}{LEGACY}", crate::common::config::server_base_path())
}

/// Map a legacy `Destination` (absolute URL or path) onto the files tree;
/// anything else is returned unchanged and rejected downstream.
fn map_destination(dest: &str, uid: &str) -> String {
    let (origin, path) = match dest.split_once("://") {
        Some((scheme, rest)) => {
            let at = rest.find('/').unwrap_or(rest.len());
            (format!("{scheme}://{}", &rest[..at]), &rest[at..])
        }
        None => (String::new(), dest),
    };
    let legacy = legacy_prefix();
    match path.strip_prefix(&legacy) {
        Some(tail) if tail.is_empty() || tail.starts_with('/') => {
            format!("{origin}{}{tail}", files_prefix(uid))
        }
        _ => dest.to_owned(),
    }
}

/// Rewrite `<d:href>` values from the files tree to the legacy tree.
fn map_hrefs(xml: &str, uid: &str) -> String {
    xml.replace(
        &format!("<d:href>{}", files_prefix(uid)),
        &format!("<d:href>{}", legacy_prefix()),
    )
}

async fn serve(
    state: Arc<AppState>,
    session: SharedNcSession,
    mut req: Request<Body>,
    subpath: String,
) -> Response {
    let uid = session.raw_username.clone();
    // The handler reads the path from `subpath`; the URI is kept consistent
    // for anything downstream that logs or inspects it. Request URIs arrive
    // with the deployment base path already stripped.
    let mut target = format!("/remote.php/dav/files/{}", urlencoding::encode(&uid));
    target.push_str(req.uri().path().strip_prefix(LEGACY).unwrap_or(""));
    if let Some(q) = req.uri().query() {
        target.push('?');
        target.push_str(q);
    }
    if let Ok(uri) = target.parse::<Uri>() {
        *req.uri_mut() = uri;
    }
    if let Some(dest) = req
        .headers()
        .get("destination")
        .and_then(|v| v.to_str().ok())
        .map(|d| map_destination(d, &uid))
        && let Ok(v) = HeaderValue::from_str(&dest)
    {
        req.headers_mut().insert("destination", v);
    }
    let response = match webdav_handler::handle_nc_webdav(state, req, session, subpath).await {
        Ok(r) => r,
        Err(e) => return e.into_response(),
    };
    delegate::map_xml_body(response, |xml| map_hrefs(xml, &uid)).await
}

/// `/remote.php/webdav/{*subpath}`.
pub async fn handle(
    State(state): State<Arc<AppState>>,
    Path(subpath): Path<String>,
    session: SharedNcSession,
    req: Request<Body>,
) -> Response {
    // #315: a segment that decodes to a separator is refused, as upstream's
    // other Nextcloud file routes do.
    if crate::interfaces::api::handlers::dav_paths::decode_and_validate_path(req.uri().path())
        .is_err()
    {
        return (
            axum::http::StatusCode::BAD_REQUEST,
            "Invalid or unsafe path in URL",
        )
            .into_response();
    }
    serve(state, session, req, subpath).await
}

/// `/remote.php/webdav` and `/remote.php/webdav/`.
pub async fn handle_root(
    State(state): State<Arc<AppState>>,
    session: SharedNcSession,
    req: Request<Body>,
) -> Response {
    serve(state, session, req, String::new()).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn destination_maps_onto_the_files_tree() {
        assert_eq!(
            map_destination("https://h.example/remote.php/webdav/a/b.txt", "Alice"),
            "https://h.example/remote.php/dav/files/Alice/a/b.txt"
        );
        assert_eq!(
            map_destination("/remote.php/webdav/x", "bob"),
            "/remote.php/dav/files/bob/x"
        );
        // Not a legacy path: left for the handler to reject.
        assert_eq!(
            map_destination("/remote.php/webdavx/x", "bob"),
            "/remote.php/webdavx/x"
        );
    }

    #[test]
    fn only_hrefs_are_mapped() {
        let xml = "<d:href>/remote.php/dav/files/bob/a.txt</d:href>\
                   <oc:note>/remote.php/dav/files/bob/a.txt</oc:note>";
        assert_eq!(
            map_hrefs(xml, "bob"),
            "<d:href>/remote.php/webdav/a.txt</d:href>\
             <oc:note>/remote.php/dav/files/bob/a.txt</oc:note>"
        );
    }
}
