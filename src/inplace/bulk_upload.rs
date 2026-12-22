//! `POST /remote.php/dav/bulk`: the desktop client uploads many small
//! files in one request, as Nextcloud's `dav.bulkupload` 1.0.
//!
//! The body is `multipart/related`; each part carries `X-File-Path`
//! (relative to the account's files), `Content-Length`, a hash
//! (`X-File-MD5`, or `OC-Checksum: <ALG>:<hex>`) and an mtime
//! (`X-File-Mtime` or `X-OC-Mtime`). Measured on the reference:
//!
//! * The answer is a JSON object keyed by path:
//!   `{error: false, etag, fileid, permissions}` or
//!   `{error: true, message}`. A missing parent folder is an error for
//!   that file only (no folder is created).
//! * A part whose hash does not match, or a malformed body, stops the
//!   request with 400 and the files written so far.
//!
//! Each part is written through the account's own WebDAV tree (shares
//! mounted into it included) by `files::own_dav`, so it gets the same
//! permission checks, quota, versions and activity as a single PUT; the
//! hash is checked before anything is written. Decision:
//! `inplace/docs/decisions/nc-bulk-upload.md`.

use std::sync::Arc;

use axum::{
    Router,
    body::{Body, Bytes},
    extract::State,
    http::{HeaderMap, HeaderValue, StatusCode, header},
    middleware,
    response::{IntoResponse, Response},
    routing::post,
};
use serde_json::{Map, Value, json};

use super::files;
use crate::application::ports::scope_ports::{Access, Condition, Op, Scope};
use crate::application::services::scope_table::{PolicyRegistry, Site};
use crate::common::di::AppState;
use crate::interfaces::nextcloud::basic_auth_middleware::basic_auth_middleware;
use crate::interfaces::nextcloud::session::SharedNcSession;

const BULK: &str = "/remote.php/dav/bulk";

/// The whole request is held in memory; the client sends small files in
/// batches far below this.
const MAX_BODY: usize = 256 * 1024 * 1024;

pub fn routes(state: Arc<AppState>) -> Router<Arc<AppState>> {
    Router::new()
        .route(BULK, post(bulk))
        .layer(axum::extract::DefaultBodyLimit::max(MAX_BODY))
        .route_layer(middleware::from_fn_with_state(
            state.clone(),
            crate::interfaces::middleware::policy::policy_gate_layer,
        ))
        .layer(middleware::from_fn_with_state(state, basic_auth_middleware))
}

/// Writes files, so it needs what a PUT over WebDAV needs.
pub fn declare_policies(reg: &mut PolicyRegistry) {
    reg.declare(
        Site::Exact(Op::Rest("POST", BULK)),
        vec![Condition::scope(Scope::Files, Access::ReadWrite)],
    );
}

pub fn non_spec_ops() -> Vec<Op> {
    vec![Op::Rest("POST", BULK)]
}

/// One part of the body.
#[derive(Debug, PartialEq)]
struct Part<'a> {
    path: String,
    mtime: Option<String>,
    content: &'a [u8],
}

/// Nextcloud's boundary rule: `multipart/related; boundary=<b>`, quotes
/// allowed.
fn boundary(content_type: &str) -> Option<String> {
    let (mime, rest) = content_type.split_once(';')?;
    let (key, value) = rest.split_once('=')?;
    if mime.trim() != "multipart/related" || key.trim() != "boundary" {
        return None;
    }
    let value = value.trim();
    let value = value
        .strip_prefix('"')
        .and_then(|v| v.strip_suffix('"'))
        .unwrap_or(value);
    (!value.is_empty()).then(|| value.to_owned())
}

/// Read the next part at `pos`, checking its hash. `Ok(None)` at the
/// closing boundary.
fn next_part<'a>(body: &'a [u8], pos: &mut usize, bnd: &str) -> Result<Option<Part<'a>>, String> {
    let open = format!("--{bnd}\r\n");
    let close = format!("--{bnd}--\r\n");
    let rest = &body[*pos..];
    if rest.starts_with(close.as_bytes()) {
        return Ok(None);
    }
    if !rest.starts_with(open.as_bytes()) {
        return Err("Boundary not found where it should be.".into());
    }
    *pos += open.len();
    let mut headers: Vec<(String, String)> = Vec::new();
    loop {
        let rest = &body[*pos..];
        let Some(end) = rest.windows(2).position(|w| w == b"\r\n") else {
            return Err("An error occurred while reading headers of a part".into());
        };
        let line = &rest[..end];
        *pos += end + 2;
        if line.is_empty() {
            break;
        }
        let line = std::str::from_utf8(line)
            .map_err(|_| "An error occurred while parsing headers of a part".to_owned())?;
        let Some((k, v)) = line.split_once(':') else {
            return Err("An error occurred while reading headers of a part".into());
        };
        headers.push((k.trim().to_ascii_lowercase(), v.trim().to_owned()));
    }
    let get = |name: &str| {
        headers
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
    };
    let length: usize = get("content-length")
        .ok_or("The Content-Length header must not be null.")?
        .parse()
        .unwrap_or(0);
    let (algorithm, hash) = match (get("oc-checksum"), get("x-file-md5")) {
        (Some(c), _) if !c.is_empty() => c
            .split_once(':')
            .map(|(a, h)| (a.to_ascii_lowercase(), h.to_ascii_lowercase()))
            .ok_or("No hash provided.")?,
        (_, Some(m)) if !m.is_empty() => ("md5".to_owned(), m.to_ascii_lowercase()),
        _ => return Err("The hash headers must not be null.".into()),
    };
    if body.len() < *pos + length {
        return Err("Unexpected EOF while reading stream.".into());
    }
    let content = &body[*pos..*pos + length];
    let computed = digest(&algorithm, content).ok_or("No hash provided.")?;
    if computed != hash {
        return Err(format!(
            "Computed {algorithm} hash is incorrect ({computed})."
        ));
    }
    *pos += length;
    // The CRLF closing the part's content.
    if body[*pos..].starts_with(b"\r\n") {
        *pos += 2;
    }
    let path = get("x-file-path").unwrap_or("").to_owned();
    let mtime = get("x-file-mtime")
        .or_else(|| get("x-oc-mtime"))
        .map(str::to_owned);
    Ok(Some(Part {
        path,
        mtime,
        content,
    }))
}

fn digest(algorithm: &str, data: &[u8]) -> Option<String> {
    use sha2::Digest as _;
    Some(match algorithm {
        "md5" => hex::encode(md5::Md5::digest(data)),
        "sha1" => hex::encode(sha1::Sha1::digest(data)),
        "sha256" => hex::encode(sha2::Sha256::digest(data)),
        _ => return None,
    })
}

async fn bulk(
    State(state): State<Arc<AppState>>,
    session: SharedNcSession,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let Some(bnd) = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .and_then(boundary)
    else {
        return answer(StatusCode::BAD_REQUEST, Map::new());
    };
    let mut written = Map::new();
    let mut pos = 0;
    loop {
        let part = match next_part(&body, &mut pos, &bnd) {
            Ok(Some(p)) => p,
            Ok(None) => break,
            Err(e) => {
                tracing::warn!(target: "oxicloud::inplace", error = %e, "bulk upload refused");
                return answer(StatusCode::BAD_REQUEST, written);
            }
        };
        let entry = write(&state, &session, &part).await;
        written.insert(part.path, entry);
    }
    answer(StatusCode::OK, written)
}

fn answer(status: StatusCode, written: Map<String, Value>) -> Response {
    let body = if written.is_empty() {
        "[]".to_owned()
    } else {
        Value::Object(written).to_string()
    };
    let mut r = (status, body).into_response();
    r.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json; charset=utf-8"),
    );
    r
}

/// Write one file and describe it as Nextcloud does.
async fn write(state: &Arc<AppState>, session: &SharedNcSession, part: &Part<'_>) -> Value {
    let sub = part.path.trim_start_matches('/');
    let failed = |message: String| json!({ "error": true, "message": message });
    if sub.is_empty() || sub.ends_with('/') {
        return failed(format!("Could not create path \"{}\"", part.path));
    }
    let mut put_headers = vec![("content-length", part.content.len().to_string())];
    if let Some(m) = &part.mtime {
        put_headers.push(("x-oc-mtime", m.clone()));
    }
    let put = files::own_dav(
        state,
        session,
        "PUT",
        sub,
        &put_headers,
        Body::from(part.content.to_vec()),
    )
    .await;
    match put {
        Ok(r) if r.status().is_success() => {}
        Ok(r) => {
            return failed(format!(
                "Could not create path \"/{}/files/{sub}\" ({})",
                session.raw_username,
                r.status().as_u16()
            ));
        }
        Err(e) => return failed(e.message),
    }
    match described(state, session, sub).await {
        Some((etag, fileid, permissions)) => json!({
            "error": false,
            "etag": etag,
            "fileid": fileid,
            "permissions": permissions,
        }),
        None => failed(format!("Could not read back \"{}\"", part.path)),
    }
}

/// `(etag, oc:id, oc:permissions)` of the file at `sub`, as PROPFIND
/// answers them.
async fn described(
    state: &Arc<AppState>,
    session: &SharedNcSession,
    sub: &str,
) -> Option<(String, String, String)> {
    let body = r#"<?xml version="1.0"?><d:propfind xmlns:d="DAV:" xmlns:oc="http://owncloud.org/ns"><d:prop><d:getetag/><oc:id/><oc:permissions/></d:prop></d:propfind>"#;
    let r = files::own_dav(
        state,
        session,
        "PROPFIND",
        sub,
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
    let etag = element(&xml, "getetag")?.trim_matches('"').to_owned();
    Some((etag, element(&xml, "id")?, element(&xml, "permissions")?))
}

/// The text of the first `<prefix:name>` element in a multistatus.
fn element(xml: &str, name: &str) -> Option<String> {
    let open = format!(":{name}>");
    let start = xml.find(&open)? + open.len();
    let end = xml[start..].find('<')?;
    Some(
        xml[start..start + end]
            .replace("&quot;", "\"")
            .replace("&amp;", "&"),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn body(parts: &[(&str, &[u8], Option<&str>)]) -> Vec<u8> {
        let mut out = Vec::new();
        for (path, data, hash) in parts {
            let md5 = hash.map_or_else(|| digest("md5", data).unwrap(), str::to_owned);
            out.extend_from_slice(
                format!(
                    "--b1\r\nX-File-Path: {path}\r\nX-File-MD5: {md5}\r\nX-File-Mtime: 1700000000\r\nContent-Length: {}\r\n\r\n",
                    data.len()
                )
                .as_bytes(),
            );
            out.extend_from_slice(data);
            out.extend_from_slice(b"\r\n");
        }
        out.extend_from_slice(b"--b1--\r\n");
        out
    }

    #[test]
    fn boundary_as_nextcloud_reads_it() {
        assert_eq!(
            boundary("multipart/related; boundary=\"abc\"").as_deref(),
            Some("abc")
        );
        assert_eq!(
            boundary("multipart/related; boundary=abc").as_deref(),
            Some("abc")
        );
        assert_eq!(boundary("multipart/form-data; boundary=abc"), None);
        assert_eq!(boundary("multipart/related"), None);
    }

    // Content containing a CRLF and the boundary text must come through
    // whole: the part ends by length, not by searching.
    #[test]
    fn parts_are_cut_by_length() {
        let tricky: &[u8] = b"a\r\n--b1\r\nb";
        let b = body(&[("/x.txt", tricky, None), ("/y.txt", b"", None)]);
        let mut pos = 0;
        let p = next_part(&b, &mut pos, "b1").unwrap().unwrap();
        assert_eq!((p.path.as_str(), p.content), ("/x.txt", tricky));
        assert_eq!(p.mtime.as_deref(), Some("1700000000"));
        let p = next_part(&b, &mut pos, "b1").unwrap().unwrap();
        assert_eq!((p.path.as_str(), p.content), ("/y.txt", &b""[..]));
        assert_eq!(next_part(&b, &mut pos, "b1").unwrap(), None);
    }

    // A wrong hash must stop the request before anything of that part
    // is written: the client would otherwise believe a corrupt file synced.
    #[test]
    fn a_wrong_hash_stops() {
        let b = body(&[("/x.txt", b"data", Some("00000000000000000000000000000000"))]);
        let mut pos = 0;
        let e = next_part(&b, &mut pos, "b1").unwrap_err();
        assert!(e.starts_with("Computed md5 hash is incorrect"), "{e}");
    }

    #[test]
    fn oc_checksum_header() {
        let data = b"x";
        let sha1 = digest("sha1", data).unwrap();
        let raw = format!(
            "--b1\r\nX-File-Path: /d.txt\r\nOC-Checksum: SHA1:{sha1}\r\nContent-Length: 1\r\n\r\nx\r\n--b1--\r\n"
        );
        let mut pos = 0;
        let p = next_part(raw.as_bytes(), &mut pos, "b1").unwrap().unwrap();
        assert_eq!(p.content, b"x");
        let missing = "--b1\r\nX-File-Path: /d.txt\r\nContent-Length: 1\r\n\r\nx\r\n--b1--\r\n";
        let mut pos = 0;
        assert!(next_part(missing.as_bytes(), &mut pos, "b1").is_err());
    }

    #[test]
    fn element_reads_multistatus_text() {
        let xml = r#"<d:getetag>&quot;abc&quot;</d:getetag><oc:id>00000001oc</oc:id><oc:permissions>RGDNVW</oc:permissions>"#;
        assert_eq!(element(xml, "getetag").as_deref(), Some("\"abc\""));
        assert_eq!(element(xml, "id").as_deref(), Some("00000001oc"));
        assert_eq!(element(xml, "permissions").as_deref(), Some("RGDNVW"));
    }
}
