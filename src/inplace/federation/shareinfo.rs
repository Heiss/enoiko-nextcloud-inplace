//! `POST /index.php/apps/files_sharing/shareinfo?t=<token>`: what a link
//! holds, as JSON, for the server a federated share went to (step 3 of
//! decision `nc-federation.md`). The reference's recipients ask it before
//! mounting and whenever a mount looks unavailable; a 404 there makes them
//! drop the share.
//!
//! Answered from the link's own `/public.php/webdav`, so every check a
//! visitor meets (password, expiry, the owner still active, the password
//! rate limit) holds here too.

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;

use axum::body::{Body, Bytes};
use axum::extract::State;
use axum::http::{HeaderMap, Method, Request, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use axum::{Json, Router, routing::post};
use base64::Engine;
use serde_json::{Value, json};

use super::mount::{ASK, Entry, parse};
use crate::common::di::AppState;

/// Most entries one answer lists, so a huge tree cannot be walked by one
/// request.
const MOST: usize = 5_000;

pub fn public_routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/index.php/apps/files_sharing/shareinfo", post(shareinfo))
        .route("/apps/files_sharing/shareinfo", post(shareinfo))
}

fn error(status: StatusCode) -> Response {
    (status, Json(json!({ "data": [], "status": "error" }))).into_response()
}

/// A PROPFIND of the link's `/public.php/webdav` at `path`.
async fn list(
    state: &Arc<AppState>,
    token: &str,
    password: &str,
    path: &str,
    depth: &str,
) -> Result<Vec<Entry>, StatusCode> {
    let auth = base64::engine::general_purpose::STANDARD.encode(format!("{token}:{password}"));
    let uri = format!(
        "/public.php/webdav/{}",
        crate::inplace::dav::delegate::encode_path(path)
    );
    let req = Request::builder()
        .method(Method::from_bytes(b"PROPFIND").map_err(|_| StatusCode::BAD_REQUEST)?)
        .uri(uri)
        .header(header::AUTHORIZATION, format!("Basic {auth}"))
        .header("Depth", depth)
        .header(header::CONTENT_TYPE, "application/xml")
        .body(Body::from(ASK))
        .map_err(|_| StatusCode::BAD_REQUEST)?;
    let r = crate::inplace::public_dav::webdav(State(state.clone()), req).await;
    if r.status() != StatusCode::MULTI_STATUS {
        return Err(r.status());
    }
    let body = axum::body::to_bytes(r.into_body(), 64 * 1024 * 1024)
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    Ok(parse(&body, "/public.php/webdav"))
}

/// One node as the reference writes it.
fn node(e: &Entry, parent: i64, root: u32) -> Value {
    // The sender's view: everything the link grants plus resharing; a
    // file cannot have anything created in it.
    let perms = match e.is_dir {
        true => root | 16,
        false => (root | 16) & !4,
    };
    let name = e
        .name
        .clone()
        .or_else(|| e.path.rsplit('/').next().map(str::to_owned))
        .unwrap_or_default();
    json!({
        "id": e.fileid.as_deref().and_then(|i| i.parse::<i64>().ok()).unwrap_or(0),
        "parentId": parent,
        "mtime": e.modified.as_deref()
            .and_then(|d| chrono::DateTime::parse_from_rfc2822(d).ok())
            .map_or(0, |d| d.timestamp()),
        "name": name,
        "permissions": perms,
        "mimetype": if e.is_dir {
            "httpd/unix-directory".to_owned()
        } else {
            e.content_type.clone().unwrap_or_default()
        },
        "size": e.size.as_deref().or(e.length.as_deref())
            .and_then(|s| s.parse::<i64>().ok()).unwrap_or(0),
        "type": if e.is_dir { "dir" } else { "file" },
        "etag": e.etag.as_deref().unwrap_or("").trim_matches('"'),
    })
}

async fn shareinfo(
    State(state): State<Arc<AppState>>,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let p = crate::inplace::shares::params(&uri, &headers, &body);
    let Some(token) = p.get("t").filter(|t| !t.is_empty()) else {
        return error(StatusCode::NOT_FOUND);
    };
    let password = p.get("password").map_or("", String::as_str);
    // -1: the whole tree; n: n levels below the shared item.
    let levels: i64 = p.get("depth").and_then(|d| d.parse().ok()).unwrap_or(-1);
    let refused = |s: StatusCode| match s {
        StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => error(StatusCode::FORBIDDEN),
        StatusCode::TOO_MANY_REQUESTS => error(StatusCode::TOO_MANY_REQUESTS),
        _ => error(StatusCode::NOT_FOUND),
    };
    // An unknown token is 404, a wrong password 403, as on the reference;
    // the WebDAV answer asks for credentials in both cases.
    let known = match state.db_pool.as_deref() {
        Some(pool) => sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS (SELECT 1 FROM storage.shares WHERE token = $1)",
        )
        .bind(token)
        .fetch_one(pool)
        .await
        .unwrap_or(false),
        None => false,
    };
    if !known {
        return error(StatusCode::NOT_FOUND);
    }
    let top = match list(&state, token, password, "", "0").await {
        Ok(e) => e,
        Err(s) => return refused(s),
    };
    let Some(root) = top.into_iter().next() else {
        return error(StatusCode::NOT_FOUND);
    };
    let granted = root.granted();
    let root_id = root
        .fileid
        .as_deref()
        .and_then(|i| i.parse().ok())
        .unwrap_or(0);
    let mut out = node(&root, -1, granted);
    if levels != 0 && root.is_dir {
        // Breadth first, each folder listed once, at most MOST entries.
        let mut children: HashMap<String, Vec<Value>> = HashMap::new();
        let mut queue = VecDeque::from([(String::new(), root_id, 1i64)]);
        let mut seen = 1usize;
        let mut order = Vec::new();
        while let Some((path, id, level)) = queue.pop_front() {
            if seen >= MOST {
                break;
            }
            let listed = match list(&state, token, password, &path, "1").await {
                Ok(e) => e,
                Err(_) => continue,
            };
            let mut mine = Vec::new();
            for e in listed.into_iter().filter(|e| e.path != path) {
                seen += 1;
                let child_id = e
                    .fileid
                    .as_deref()
                    .and_then(|i| i.parse().ok())
                    .unwrap_or(0);
                if e.is_dir && (levels < 0 || level < levels) {
                    queue.push_back((e.path.clone(), child_id, level + 1));
                }
                mine.push((e.path.clone(), node(&e, id, granted)));
                if seen >= MOST {
                    break;
                }
            }
            order.push(path.clone());
            children.insert(
                path,
                mine.into_iter()
                    .map(|(p, mut v)| {
                        v["_path"] = Value::String(p);
                        v
                    })
                    .collect(),
            );
        }
        // Nest each folder's children into it, deepest first.
        for path in order.iter().rev() {
            let Some(mut list) = children.remove(path) else {
                continue;
            };
            for v in &mut list {
                if let Some(Value::String(p)) = v.get("_path").cloned()
                    && let Some(kids) = children.remove(&p)
                {
                    v["children"] = Value::Array(kids);
                }
            }
            children.insert(path.clone(), list);
        }
        let mut top = children.remove("").unwrap_or_default();
        strip(&mut top);
        out["children"] = Value::Array(top);
    }
    (
        StatusCode::OK,
        Json(json!({ "data": out, "status": "success" })),
    )
        .into_response()
}

/// Drop the bookkeeping field from every node.
fn strip(list: &mut [Value]) {
    for v in list {
        if let Value::Object(m) = v {
            m.remove("_path");
            if let Some(Value::Array(kids)) = m.get_mut("children") {
                strip(kids);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Measured on the reference: a folder link with 31 lists itself with
    // 31 and its files with 27, ETags without quotes.
    #[test]
    fn nodes_look_like_the_references() {
        let e = Entry {
            path: "a.txt".into(),
            etag: Some("\"0aae\"".into()),
            length: Some("3".into()),
            content_type: Some("text/plain".into()),
            fileid: Some("373".into()),
            ..Entry::default()
        };
        let v = node(&e, 372, 15);
        assert_eq!(v["id"], 373);
        assert_eq!(v["parentId"], 372);
        assert_eq!(v["permissions"], 27);
        assert_eq!(v["name"], "a.txt");
        assert_eq!(v["etag"], "0aae");
        assert_eq!(v["type"], "file");
        assert_eq!(v["size"], 3);
    }
}
