//! What a WebDAV request is answered with when it fails, as Nextcloud
//! writes it: a `d:error` document with Sabre's name for the failure.
//!
//! Clients read it: the desktop client shows `s:message` to its user, and
//! tells by `s:exception` a folder it may not write to from a server that is
//! in maintenance. Upstream answers its JSON error, plain text or nothing.
//!
//! Also the headers Nextcloud puts on everything below `remote.php`, and a
//! download that is always one (`Content-Disposition`).
//!
//! Decision: `inplace/docs/decisions/nc-dav-errors.md`.

use axum::body::Body;
use axum::extract::Request;
use axum::http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode, header};
use axum::middleware::Next;
use axum::response::Response;

use super::xml::escape;

const CHALLENGE: &str = "Basic realm=\"Nextcloud\", charset=\"UTF-8\"";

/// An upstream error is a line of JSON or text.
const MAX_ERROR: usize = 64 * 1024;

/// Seam (nextcloud/routes.rs): around every route of the Nextcloud surface.
pub async fn layer(req: Request, next: Next) -> Response {
    let path = req.uri().path();
    let remote = path.starts_with("/remote.php/");
    if !remote && !path.starts_with("/public.php/") {
        return next.run(req).await;
    }
    let method = req.method().clone();
    let anonymous = !req.headers().contains_key(header::AUTHORIZATION);
    let below_dav = path.starts_with("/remote.php/dav/");
    let name = file_name(path)
        .filter(|_| method == Method::GET || method == Method::HEAD)
        .map(str::to_owned);

    let missing = missing(path);
    // Upstream refuses an encoded backslash before a handler sees the name.
    let backslash = (method == Method::PUT || method.as_str() == "MKCOL")
        && path.to_ascii_lowercase().contains("%5c");

    let mut r = next.run(req).await;
    if anonymous && below_dav && r.status() == StatusCode::NOT_FOUND && is_bare(r.headers()) {
        // An address nobody serves is not told apart without a sign-in.
        *r.status_mut() = StatusCode::UNAUTHORIZED;
    }
    if remote && r.status() == StatusCode::UNAUTHORIZED {
        r.headers_mut().insert(
            header::WWW_AUTHENTICATE,
            HeaderValue::from_static(CHALLENGE),
        );
    }
    if backslash && r.status() == StatusCode::BAD_REQUEST {
        r = invalid_path(BACKSLASH);
    }
    headers(r.headers_mut());
    if r.status().is_client_error() || r.status().is_server_error() {
        return if method == Method::HEAD {
            r
        } else {
            explain(r, method.as_str(), missing).await
        };
    }
    if let Some(name) = name.filter(|_| r.headers().contains_key(header::ETAG))
        && let Some(value) = disposition(&name)
    {
        r.headers_mut().insert(header::CONTENT_DISPOSITION, value);
    }
    r
}

/// The last part of an address below one of the trees that hold files. A
/// link to a single file is its token and has no name there.
fn file_name(path: &str) -> Option<&str> {
    let below = [
        "/remote.php/dav/files/",
        "/remote.php/webdav",
        "/public.php/dav/files/",
        "/public.php/webdav",
        "/remote.php/dav/calendars/",
        "/remote.php/dav/addressbooks/users/",
    ]
    .iter()
    .find_map(|p| path.strip_prefix(p))?;
    below
        .rsplit_once('/')
        .map(|(_, name)| name)
        .filter(|n| !n.is_empty())
}

/// What Nextcloud says when there is nothing at `path`: people read it in
/// the clients. It says no more than the address does.
fn missing(path: &str) -> Option<String> {
    let path = urlencoding::decode(path).ok()?;
    let below = |prefix: &str| path.strip_prefix(prefix).map(|r| r.trim_end_matches('/'));
    if let Some(file) = below("/remote.php/dav/files/") {
        let (_, file) = file.split_once('/')?;
        return Some(format!("File with name /{file} could not be located"));
    }
    if let Some(file) = below("/remote.php/webdav/") {
        return Some(format!("File with name {file} could not be located"));
    }
    let (rest, what, object) = [
        ("/remote.php/dav/calendars/", "Node", "Calendar object"),
        ("/remote.php/caldav/calendars/", "Node", "Calendar object"),
        ("/remote.php/dav/addressbooks/users/", "Addressbook", "Card"),
        ("/remote.php/carddav/addressbooks/", "Addressbook", "Card"),
    ]
    .into_iter()
    .find_map(|(prefix, what, object)| Some((below(prefix)?, what, object)))?;
    let mut parts = rest.split('/').skip(1);
    let collection = parts.next()?;
    Some(match parts.next() {
        Some(_) => format!("{object} not found"),
        None => format!("{what} with name '{collection}' could not be found"),
    })
}

fn is_bare(headers: &HeaderMap) -> bool {
    !headers.contains_key(header::CONTENT_TYPE)
}

/// `raw` is the last part of the address, percent-encoded by the client.
fn disposition(raw: &str) -> Option<HeaderValue> {
    let name = urlencoding::decode(raw).ok()?;
    let name = urlencoding::encode(&name);
    HeaderValue::from_str(&format!(
        "attachment; filename*=UTF-8''{name}; filename=\"{name}\""
    ))
    .ok()
}

fn headers(h: &mut HeaderMap) {
    for (name, value) in [
        ("x-frame-options", "SAMEORIGIN"),
        ("x-permitted-cross-domain-policies", "none"),
        ("x-robots-tag", "noindex, nofollow"),
    ] {
        h.insert(
            HeaderName::from_static(name),
            HeaderValue::from_static(value),
        );
    }
    if !h.contains_key(header::CONTENT_SECURITY_POLICY) {
        h.insert(
            header::CONTENT_SECURITY_POLICY,
            HeaderValue::from_static("default-src 'none';"),
        );
    }
}

/// Write the document, unless the answer has one.
async fn explain(r: Response, method: &str, missing: Option<String>) -> Response {
    let kind = r
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_owned();
    if kind.contains("xml") || kind.starts_with("text/html") {
        return r;
    }
    let (mut parts, body) = r.into_parts();
    let bytes = axum::body::to_bytes(body, MAX_ERROR)
        .await
        .unwrap_or_default();
    let told = if kind.starts_with("application/json") {
        let json = serde_json::from_slice::<serde_json::Value>(&bytes).ok();
        // Not a failure of upstream's: bulk upload tells per file.
        if json.as_ref().is_some_and(|v| v.get("message").is_none()) {
            return Response::from_parts(parts, Body::from(bytes));
        }
        json.and_then(|v| v["message"].as_str().map(str::to_owned))
    } else {
        String::from_utf8(bytes.to_vec()).ok()
    };
    let message = missing
        .filter(|_| parts.status == StatusCode::NOT_FOUND)
        .or(told)
        .filter(|m| !m.is_empty())
        .unwrap_or_else(|| default_message(parts.status, method));
    parts.headers.remove(header::CONTENT_LENGTH);
    parts.headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/xml; charset=utf-8"),
    );
    let xml = document(exception(parts.status), &message);
    Response::from_parts(parts, Body::from(xml))
}

pub const BACKSLASH: &str = "\"\\\" is not allowed inside a file or folder name.";

/// A name Nextcloud does not take, in its own words.
pub fn invalid_path(reason: &str) -> Response {
    let reason = escape(reason);
    let xml = format!(
        "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n\
         <d:error xmlns:d=\"DAV:\" xmlns:s=\"http://sabredav.org/ns\" \
         xmlns:o=\"http://owncloud.org/ns\">\n  \
         <s:exception>OCA\\DAV\\Connector\\Sabre\\Exception\\InvalidPath</s:exception>\n  \
         <s:message>{reason}</s:message>\n  \
         <o:retry xmlns:o=\"o:\">false</o:retry>\n  \
         <o:reason xmlns:o=\"o:\">{reason}</o:reason>\n</d:error>\n"
    );
    let mut r = Response::new(Body::from(xml));
    *r.status_mut() = StatusCode::BAD_REQUEST;
    r.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/xml; charset=utf-8"),
    );
    r
}

fn default_message(status: StatusCode, method: &str) -> String {
    match status {
        StatusCode::NOT_IMPLEMENTED => format!(
            "There was no plugin in the system that was willing to handle this {method} method."
        ),
        _ => status.canonical_reason().unwrap_or("").to_owned(),
    }
}

fn document(exception: &str, message: &str) -> String {
    let message = crate::inplace::rich_workspace::xml_text(message.as_bytes());
    format!(
        "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n\
         <d:error xmlns:d=\"DAV:\" xmlns:s=\"http://sabredav.org/ns\">\n  \
         <s:exception>{exception}</s:exception>\n  \
         <s:message>{}</s:message>\n</d:error>\n",
        escape(&message)
    )
}

fn exception(status: StatusCode) -> &'static str {
    match status.as_u16() {
        400 => "Sabre\\DAV\\Exception\\BadRequest",
        401 => "Sabre\\DAV\\Exception\\NotAuthenticated",
        403 => "Sabre\\DAV\\Exception\\Forbidden",
        404 => "Sabre\\DAV\\Exception\\NotFound",
        405 => "Sabre\\DAV\\Exception\\MethodNotAllowed",
        409 => "Sabre\\DAV\\Exception\\Conflict",
        412 => "Sabre\\DAV\\Exception\\PreconditionFailed",
        413 => "OCA\\DAV\\Connector\\Sabre\\Exception\\EntityTooLarge",
        415 => "Sabre\\DAV\\Exception\\UnsupportedMediaType",
        416 => "Sabre\\DAV\\Exception\\RequestedRangeNotSatisfiable",
        423 => "Sabre\\DAV\\Exception\\Locked",
        501 => "Sabre\\DAV\\Exception\\NotImplemented",
        503 => "Sabre\\DAV\\Exception\\ServiceUnavailable",
        507 => "Sabre\\DAV\\Exception\\InsufficientStorage",
        _ => "Sabre\\DAV\\Exception",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_is_missing() {
        for (path, says) in [
            (
                "/remote.php/dav/files/ann/a%20b/c",
                "File with name /a b/c could not be located",
            ),
            (
                "/remote.php/dav/calendars/ann/x/",
                "Node with name 'x' could not be found",
            ),
            (
                "/remote.php/dav/calendars/ann/x/y.ics",
                "Calendar object not found",
            ),
            (
                "/remote.php/carddav/addressbooks/ann/x",
                "Addressbook with name 'x' could not be found",
            ),
        ] {
            assert_eq!(missing(path).as_deref(), Some(says));
        }
        assert_eq!(missing("/remote.php/dav/calendars/ann"), None);
    }

    #[test]
    fn a_token_is_no_file_name() {
        assert_eq!(file_name("/public.php/dav/files/tOkEn"), None);
        assert_eq!(
            file_name("/public.php/dav/files/tOkEn/a.txt"),
            Some("a.txt")
        );
        assert_eq!(file_name("/remote.php/webdav/a.txt"), Some("a.txt"));
        assert_eq!(file_name("/remote.php/dav/files/ann/"), None);
        assert_eq!(file_name("/remote.php/dav/uploads/ann/a"), None);
    }

    #[test]
    fn a_download_is_named_as_nextcloud_names_it() {
        // Measured on the reference.
        assert_eq!(
            disposition("%C3%BC%20%22q%22.txt").unwrap(),
            "attachment; filename*=UTF-8''%C3%BC%20%22q%22.txt; \
             filename=\"%C3%BC%20%22q%22.txt\""
        );
    }

    #[tokio::test]
    async fn an_error_in_json_becomes_sabres_document() {
        let r = Response::builder()
            .status(404)
            .header("content-type", "application/json")
            .body(Body::from(r#"{"message":"a <b>","error":"x"}"#))
            .unwrap();
        let r = explain(r, "GET", None).await;
        assert_eq!(
            r.headers()["content-type"],
            "application/xml; charset=utf-8"
        );
        let b = axum::body::to_bytes(r.into_body(), 4096).await.unwrap();
        let text = String::from_utf8(b.to_vec()).unwrap();
        assert!(text.contains("<s:exception>Sabre\\DAV\\Exception\\NotFound</s:exception>"));
        assert!(text.contains("<s:message>a &lt;b&gt;</s:message>"));
    }
}
