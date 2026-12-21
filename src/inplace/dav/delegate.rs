//! Hand a request on to upstream's CalDAV / CardDAV handler under its own
//! path, and map the hrefs in its answer back to Nextcloud's.
//!
//! Upstream already implements the object level — PUT with preconditions,
//! GET, DELETE, calendar-query / multiget / sync-collection REPORTs,
//! PROPPATCH — against the same services and authorization. Re-implementing
//! that here would fork the behaviour; forwarding keeps one implementation
//! and confines this layer to naming.

use std::sync::{Arc, OnceLock};

use axum::{
    Router,
    body::Body,
    extract::Request,
    http::{HeaderValue, Uri, header},
    response::{IntoResponse, Response},
};
use tower::ServiceExt;

use crate::common::di::AppState;
use crate::interfaces::middleware::auth::CurrentCaller;

/// Bodies of rewritten answers (multistatus) are buffered; a calendar-query
/// over a large calendar is the biggest one a client asks for.
pub const MAX_REWRITE_BODY: usize = 256 * 1024 * 1024;

#[derive(Clone, Copy)]
pub enum Upstream {
    Cal,
    Card,
    Web,
}

impl Upstream {
    fn prefix(self) -> &'static str {
        match self {
            Upstream::Cal => "caldav",
            Upstream::Card => "carddav",
            Upstream::Web => "webdav",
        }
    }
}

fn router(state: &Arc<AppState>, which: Upstream) -> Router {
    static CALDAV: OnceLock<Router> = OnceLock::new();
    static CARDDAV: OnceLock<Router> = OnceLock::new();
    static WEBDAV: OnceLock<Router> = OnceLock::new();
    use crate::interfaces::api::handlers::{caldav_handler, carddav_handler, webdav_handler};
    match which {
        Upstream::Cal => CALDAV
            .get_or_init(|| caldav_handler::caldav_routes().with_state(state.clone()))
            .clone(),
        Upstream::Card => CARDDAV
            .get_or_init(|| carddav_handler::carddav_routes().with_state(state.clone()))
            .clone(),
        Upstream::Web => WEBDAV
            .get_or_init(|| webdav_handler::webdav_routes().with_state(state.clone()))
            .clone(),
    }
}

/// Encode a decoded path segment by segment, keeping the separators.
pub fn encode_path(path: &str) -> String {
    path.split('/')
        .map(|s| urlencoding::encode(s).into_owned())
        .collect::<Vec<_>>()
        .join("/")
}

/// Run `inner` through upstream's `which` router as `caller`, the identity
/// upstream's handlers read (`auth_user_from_extensions`).
pub async fn send(
    state: &Arc<AppState>,
    which: Upstream,
    mut inner: Request,
    caller: Option<&Arc<CurrentCaller>>,
) -> Response {
    if let Some(caller) = caller {
        inner.extensions_mut().insert(Arc::clone(caller));
    }
    match router(state, which).oneshot(inner).await {
        Ok(r) => r,
        Err(never) => match never {},
    }
}

/// Forward `req` to `/<caldav|carddav>/<collection>/<rest>` and rewrite
/// `<base>/<caldav|carddav>/<collection>/` to `nc_collection_href` in an XML
/// answer.
pub async fn forward(
    state: &Arc<AppState>,
    which: Upstream,
    req: Request,
    collection: uuid::Uuid,
    rest: &str,
    nc_collection_href: &str,
) -> Response {
    let (parts, body) = req.into_parts();
    let mut path = format!("/{}/{}/", which.prefix(), collection);
    for (i, segment) in rest.split('/').filter(|s| !s.is_empty()).enumerate() {
        if i > 0 {
            path.push('/');
        }
        path.push_str(&urlencoding::encode(segment));
    }
    let uri: Uri = match path.parse() {
        Ok(u) => u,
        Err(_) => return axum::http::StatusCode::BAD_REQUEST.into_response(),
    };
    let mut inner = Request::builder().method(parts.method.clone()).uri(uri);
    for (name, value) in &parts.headers {
        inner = inner.header(name, value);
    }
    let Ok(inner) = inner.body(body) else {
        return axum::http::StatusCode::BAD_REQUEST.into_response();
    };
    let response = send(
        state,
        which,
        inner,
        parts.extensions.get::<Arc<CurrentCaller>>(),
    )
    .await;

    let from = format!(
        "{}/{}/{}/",
        crate::common::config::server_base_path(),
        which.prefix(),
        collection
    );
    map_xml_body(response, |xml| rewrite(xml, &from, nc_collection_href)).await
}

/// Apply `f` to an XML response body (buffered up to [`MAX_REWRITE_BODY`]),
/// fixing `Content-Length`; any other response passes through unchanged.
pub async fn map_xml_body(response: Response, f: impl FnOnce(&str) -> String) -> Response {
    let is_xml = response
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|ct| ct.contains("xml"));
    if !is_xml {
        return response;
    }
    let (mut parts, body) = response.into_parts();
    let Ok(bytes) = axum::body::to_bytes(body, MAX_REWRITE_BODY).await else {
        return axum::http::StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    let rewritten = f(&String::from_utf8_lossy(&bytes));
    parts.headers.remove(header::CONTENT_LENGTH);
    if let Ok(v) = HeaderValue::from_str(&rewritten.len().to_string()) {
        parts.headers.insert(header::CONTENT_LENGTH, v);
    }
    Response::from_parts(parts, Body::from(rewritten))
}

/// Upstream hrefs name the collection by UUID, which cannot occur anywhere
/// else in the document, so a plain substring swap is exact.
fn rewrite(xml: &str, from: &str, to: &str) -> String {
    xml.replace(from, to)
}

#[cfg(test)]
mod tests {
    use super::rewrite;

    #[test]
    fn hrefs_are_mapped_to_the_nextcloud_collection() {
        let x = "<d:href>/caldav/0b6a/ev.ics</d:href><d:href>/caldav/0b6a/</d:href>";
        assert_eq!(
            rewrite(
                x,
                "/caldav/0b6a/",
                "/remote.php/dav/calendars/Alice/personal/"
            ),
            "<d:href>/remote.php/dav/calendars/Alice/personal/ev.ics</d:href>\
             <d:href>/remote.php/dav/calendars/Alice/personal/</d:href>"
        );
    }
}
