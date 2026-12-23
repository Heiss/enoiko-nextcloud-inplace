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

/// What Nextcloud (sabre/http's `encodePath`) leaves unencoded in a path
/// segment besides letters and digits: `name (2)` is `name%20(2)` in its
/// hrefs, and clients that compare hrefs as strings expect exactly that.
const SEGMENT: &percent_encoding::AsciiSet = &percent_encoding::NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'.')
    .remove(b'_')
    .remove(b'~')
    .remove(b'(')
    .remove(b')')
    .remove(b':')
    .remove(b'@');

/// One decoded path segment, encoded as Nextcloud encodes it in an href.
/// Seam: `interfaces::nextcloud::webdav_handler::nc_href_into`.
pub fn encode_segment(segment: &str) -> std::borrow::Cow<'_, str> {
    percent_encoding::utf8_percent_encode(segment, SEGMENT).into()
}

/// Encode a decoded path segment by segment, keeping the separators.
pub fn encode_path(path: &str) -> String {
    path.split('/')
        .map(encode_segment)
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
    let (parts, mut body) = req.into_parts();
    // The client's object names (`super::names`).
    let pool = state.db_pool.clone();
    let ext = match which {
        Upstream::Cal => ".ics",
        Upstream::Card => ".vcf",
        Upstream::Web => "",
    };
    let object = (!ext.is_empty() && !rest.is_empty() && !rest.contains('/')).then_some(rest);
    let mut target = rest.to_owned();
    let mut renamed: Option<(String, String)> = None;
    if let Some(pool) = pool.as_deref().filter(|_| !ext.is_empty()) {
        let method = parts.method.as_str();
        if method == "PUT"
            && let Some(name) = object
        {
            let Ok(bytes) = axum::body::to_bytes(body, MAX_REWRITE_BODY).await else {
                return axum::http::StatusCode::PAYLOAD_TOO_LARGE.into_response();
            };
            let up = super::names::uid_in(&String::from_utf8_lossy(&bytes))
                .and_then(|uid| super::names::upstream_name(&uid, ext));
            if let Some(up) = up.filter(|u| u != name) {
                target = up.clone();
                renamed = Some((name.to_owned(), up));
            }
            body = Body::from(bytes);
        } else if method == "REPORT" {
            let Ok(bytes) = axum::body::to_bytes(body, MAX_REWRITE_BODY).await else {
                return axum::http::StatusCode::PAYLOAD_TOO_LARGE.into_response();
            };
            let to_upstream: std::collections::HashMap<String, String> =
                super::names::all(pool, collection)
                    .await
                    .into_iter()
                    .map(|(up, name)| (name, up))
                    .collect();
            body = if to_upstream.is_empty() {
                Body::from(bytes)
            } else {
                let text = String::from_utf8_lossy(&bytes);
                Body::from(super::names::rename_hrefs(
                    &text,
                    nc_collection_href,
                    &to_upstream,
                ))
            };
        } else if let Some(name) = object
            && let Some(up) = super::names::upstream_for(pool, collection, name).await
        {
            target = up.clone();
            renamed = Some((name.to_owned(), up));
        }
    }
    let rest = target.as_str();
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

    if let (Some(pool), Some((name, up))) = (pool.as_deref(), &renamed)
        && response.status().is_success()
    {
        match parts.method.as_str() {
            "PUT" => super::names::record(pool, collection, name, up).await,
            "DELETE" => super::names::forget(pool, collection, up).await,
            _ => {}
        }
    }
    let to_client = match pool.as_deref().filter(|_| !ext.is_empty()) {
        Some(pool) => super::names::all(pool, collection).await,
        None => Default::default(),
    };
    let from = format!(
        "{}/{}/{}/",
        crate::common::config::server_base_path(),
        which.prefix(),
        collection
    );
    map_xml_body(response, |xml| {
        let xml = rewrite(xml, &from, nc_collection_href);
        super::names::rename_hrefs(&xml, nc_collection_href, &to_client)
    })
    .await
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
    use super::{encode_path, encode_segment, rewrite};

    /// Nextcloud's hrefs keep parentheses, ':' and '@'; Enoiko encoded
    /// them, so Behat's "should see following elements" missed
    /// `/foo%20(2)/`.
    #[test]
    fn segments_are_encoded_as_nextcloud_does() {
        assert_eq!(encode_segment("foo (2)"), "foo%20(2)");
        assert_eq!(encode_segment("a:b@c~d.e_f-g"), "a:b@c~d.e_f-g");
        assert_eq!(encode_segment("ä#?&+"), "%C3%A4%23%3F%26%2B");
        assert_eq!(encode_path("x y/z (1).txt"), "x%20y/z%20(1).txt");
    }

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
