//! `/public.php/dav/uploads/{token}/{upload}`: a large file through a public
//! link, in parts
//! ([decision](../../inplace/docs/decisions/nc-resharing-and-link-uploads.md)).
//!
//! The parts are kept by upstream's upload handler, as uploads of the link's
//! maker. Each belongs to its link: the name a visitor gives one is only half
//! of the name it is stored under ([`stored`]), so that no link reaches the
//! parts of another, or the maker's own.
//!
//! The last step, `MOVE` of `.file`, is a write into the shared folder and
//! passes the same rules as a `PUT` there ([`public_dav`]).

use std::time::Duration;

use axum::body::Body;
use axum::http::request::Parts;
use axum::http::{HeaderValue, Method, Request, StatusCode, header};
use axum::response::Response;

use super::link_rights::{CREATE, UPDATE};
use super::multistatus::map_responses;
use super::public_dav::{Jail, Link, No, below, destination, inner_headers, plain};
use crate::common::config::server_base_path;
use crate::infrastructure::services::nextcloud_chunked_upload_service::NextcloudChunkedUploadService;
use crate::interfaces::nextcloud::uploads_handler::handle_nc_uploads;
use crate::interfaces::nextcloud::webdav_handler::nc_href;

const UPLOADS: &str = "/public.php/dav/uploads";
const PREFIX: &str = "link-";

/// The name an upload is stored under, if a visitor may call one so.
fn stored(link: &Link, upload: &str) -> Result<String, No> {
    let usable = !upload.is_empty()
        && upload.len() <= 128
        && !upload.starts_with('.')
        && !upload.contains("..")
        && upload
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'));
    if !usable {
        return Err(StatusCode::BAD_REQUEST.into());
    }
    Ok(format!("{PREFIX}{}-{upload}", link.id))
}

async fn run(
    jail: &Jail<'_>,
    method: Method,
    parts: &Parts,
    body: Body,
    upload: &str,
    rest: &str,
    to: Option<&str>,
) -> Result<Response, No> {
    let mut headers = inner_headers(&parts.headers);
    if let Some(to) = to {
        let to = nc_href(jail.name, to);
        headers.insert(
            "destination",
            HeaderValue::from_str(&to).map_err(|_| StatusCode::BAD_REQUEST)?,
        );
    }
    let mut req = Request::builder()
        .method(method)
        .uri("/")
        .body(body)
        .map_err(|_| StatusCode::BAD_REQUEST)?;
    *req.headers_mut() = headers;
    Box::pin(handle_nc_uploads(
        jail.state.clone(),
        req,
        jail.session.clone(),
        upload.to_owned(),
        rest.to_owned(),
    ))
    .await
    .map_err(|e| No::Status(e.status_code))
}

pub(super) async fn serve(
    jail: &Jail<'_>,
    link: &Link,
    base: &str,
    parts: &Parts,
    body: Body,
) -> Result<Response, No> {
    // Parts take space before anybody knows where they go, so a link that
    // takes no files takes none of these either. Nextcloud refuses at the end.
    if !link.is_folder() || !link.may(CREATE) && !link.may(UPDATE) {
        return Err(StatusCode::FORBIDDEN.into());
    }
    let from = format!("{UPLOADS}/{}", urlencoding::encode(&link.share.token));
    let path = below(parts.uri.path(), &from)?;
    let (upload, rest) = path.split_once('/').unwrap_or((&path, ""));
    if upload.is_empty() {
        return Err(StatusCode::METHOD_NOT_ALLOWED.into());
    }
    let id = stored(link, upload)?;
    let uploads = &jail
        .state
        .nextcloud
        .as_ref()
        .ok_or(No::Unknown)?
        .chunked_uploads;
    let maker = &link.maker.username;
    let method = parts.method.clone();
    if method.as_str() == "MKCOL" {
        if !rest.is_empty() {
            return Err(StatusCode::FORBIDDEN.into());
        }
        if uploads.session_exists(maker, &id).await {
            return Err(StatusCode::METHOD_NOT_ALLOWED.into());
        }
        forget_old(uploads, maker).await;
        return run(jail, method, parts, body, &id, "", None).await;
    }
    if !uploads.session_exists(maker, &id).await {
        return Err(StatusCode::NOT_FOUND.into());
    }
    match (method.as_str(), rest) {
        ("PROPFIND", "") => {
            let r = run(jail, method, parts, Body::empty(), &id, "", None).await?;
            let inside = format!(
                "{}/remote.php/dav/uploads/{}/{id}",
                server_base_path(),
                jail.name
            );
            let outside = format!("{}{from}/{upload}", server_base_path());
            Ok(map_responses(r, move |b| {
                String::from_utf8_lossy(&b)
                    .replace(&inside, &outside)
                    .into_bytes()
            }))
        }
        ("DELETE", "") => run(jail, method, parts, Body::empty(), &id, "", None).await,
        // Upstream checks the quota before it takes a part whose size it knows.
        ("PUT", part) if is_part(part) => {
            if !parts.headers.contains_key(header::CONTENT_LENGTH) {
                return Err(StatusCode::LENGTH_REQUIRED.into());
            }
            run(jail, method, parts, body, &id, part, None).await
        }
        ("PUT", _) => Err(StatusCode::BAD_REQUEST.into()),
        ("MOVE", ".file") => {
            let to = destination(&parts.headers, base)?;
            let have: u64 = uploads
                .list_chunks(maker, &id)
                .await
                .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
                .map_or(0, |l| l.chunks.iter().map(|c| c.size).sum());
            let said = parts.headers.get("oc-total-length");
            if said.is_some_and(|v| v.to_str().ok().and_then(|v| v.parse().ok()) != Some(have)) {
                return Err(StatusCode::BAD_REQUEST.into());
            }
            let place = jail.place(link, &parts.headers, &to).await?;
            if place.replaces && parts.headers.get("overwrite").is_some_and(|v| v == "F") {
                return Err(StatusCode::PRECONDITION_FAILED.into());
            }
            let r = run(jail, method, parts, body, &id, rest, Some(&place.path)).await?;
            // As for a file sent in one piece.
            if place.replaces && r.status() == StatusCode::CREATED {
                let (mut head, body) = r.into_parts();
                head.status = StatusCode::NO_CONTENT;
                return Ok(Response::from_parts(head, body));
            }
            Ok(r)
        }
        ("OPTIONS", _) => Ok(plain(StatusCode::OK)),
        _ => Err(StatusCode::METHOD_NOT_ALLOWED.into()),
    }
}

/// How long parts wait for the next, as on Nextcloud.
const KEPT: Duration = Duration::from_secs(24 * 3600);

/// Take away what visitors began and left. Upstream keeps the parts of its
/// own users for good; a stranger's would fill the disk.
async fn forget_old(uploads: &NextcloudChunkedUploadService, maker: &str) {
    let Ok(one) = uploads.safe_chunk_path(maker, "any", "1") else {
        return;
    };
    let Some(all) = one.parent().and_then(|p| p.parent()) else {
        return;
    };
    let Ok(mut dir) = tokio::fs::read_dir(all).await else {
        return;
    };
    while let Ok(Some(entry)) = dir.next_entry().await {
        let name = entry.file_name().to_string_lossy().into_owned();
        let old = match entry.metadata().await.and_then(|m| m.modified()) {
            Ok(at) => at.elapsed().is_ok_and(|age| age > KEPT),
            Err(_) => false,
        };
        if old && name.starts_with(PREFIX) {
            let _ = uploads.cleanup(maker, &name).await;
        }
    }
}

/// Parts are numbered from 1; upstream puts them together in that order.
fn is_part(name: &str) -> bool {
    name.len() <= 20 && !name.is_empty() && name.bytes().all(|b| b.is_ascii_digit())
}

#[cfg(test)]
mod tests {
    use super::*;

    // Only what visitors left, and only when it is old.
    #[tokio::test]
    async fn what_visitors_left_goes_after_a_day() {
        let dir = tempfile::tempdir().unwrap();
        let uploads = NextcloudChunkedUploadService::new(dir.path().to_path_buf());
        for name in ["link-a", "link-b", "own"] {
            uploads.create_session("u", name).await.unwrap();
        }
        let old = std::time::SystemTime::now() - KEPT - Duration::from_secs(60);
        for name in ["link-a", "own"] {
            std::fs::File::open(dir.path().join("u").join(name))
                .and_then(|f| f.set_modified(old))
                .unwrap();
        }
        forget_old(&uploads, "u").await;
        assert!(!uploads.session_exists("u", "link-a").await);
        assert!(uploads.session_exists("u", "link-b").await);
        assert!(uploads.session_exists("u", "own").await);
    }

    #[test]
    fn parts_have_numbers() {
        for ok in ["1", "00001", "10000"] {
            assert!(is_part(ok), "{ok}");
        }
        for no in ["", ".file", ".assembled", "a", "1/2", "../1", "-1"] {
            assert!(!is_part(no), "{no}");
        }
    }
}
