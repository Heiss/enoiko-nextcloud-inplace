//! LOCK, UNLOCK and PROPPATCH inside a federated mount (decision
//! `nc-federation.md`, step 4).
//!
//! Measured between two Nextcloud 35.0.4 servers: a recipient's LOCK on an
//! item of a mounted share is the recipient server's own (the owner's
//! server never hears of it and its owner can still write), and holds
//! against the recipient's writes without the token (423); a favorite set
//! by PROPPATCH stays at the recipient's server too; `lastmodified` is
//! carried to the owner's file.
//!
//! Here locks go into upstream's lock store under a key of their own per
//! mount ([`key`]), so a depth-infinity lock on a folder covers what is in
//! it; favorites go into `inplace.nc_remote_favorites` (layer schema step
//! 31) and the rest of a PROPPATCH goes to the sender.

use std::collections::HashSet;

use axum::body::Body;
use axum::http::{Request, Response, StatusCode, header};
use bytes::Buf;
use uuid::Uuid;

use super::mount::Mount;
use crate::application::adapters::webdav_adapter::{LockInfo, WebDavAdapter};
use crate::common::di::AppState;
use crate::inplace::outbound::REMOTE_SERVERS;
use crate::interfaces::api::handlers::webdav_handler::enforce_native_lock;
use crate::interfaces::errors::AppError;
use crate::interfaces::nextcloud::session::SharedNcSession;
use crate::interfaces::nextcloud::webdav_handler::{nc_collection_href, nc_href};

const MAX_BODY: usize = 64 * 1024;
const OC: &str = "http://owncloud.org/ns";

/// The lock store's key for `rest` inside the mount `id`. Its parent
/// walk (`/` by `/`) ends at the mount's root, so a root lock with depth
/// infinity covers the whole share, and no native path looks like it.
pub(super) fn key(id: i64, rest: &str) -> String {
    match rest.trim_matches('/') {
        "" => format!("nc-remote:{id}"),
        r => format!("nc-remote:{id}/{r}"),
    }
}

/// The methods a lock holds against.
pub(super) fn writes(method: &str) -> bool {
    matches!(
        method,
        "PUT" | "DELETE" | "MOVE" | "PROPPATCH" | "MKCOL" | "PATCH"
    )
}

/// 423 when `rest` in `m` is locked and the request does not carry the
/// lock's token, as upstream answers for a native lock.
pub(super) fn refusal(
    state: &AppState,
    req: &Request<Body>,
    m: &Mount,
    rest: &str,
) -> Option<Response<Body>> {
    let if_header = req.headers().get("if").and_then(|v| v.to_str().ok());
    enforce_native_lock(&state.webdav_lock_store, if_header, &key(m.id, rest), None)
}

fn href(session: &SharedNcSession, m: &Mount, rest: &str, is_dir: bool) -> String {
    let local = match rest.trim_matches('/') {
        "" => m.mountpoint.clone(),
        r => format!("{}/{r}", m.mountpoint),
    };
    match is_dir {
        true => nc_collection_href(&session.raw_username, &local),
        false => nc_href(&session.raw_username, &local),
    }
}

fn lock_answer(info: &LockInfo, href: &str) -> Result<Response<Body>, AppError> {
    let mut body = Vec::new();
    WebDavAdapter::generate_lock_response(&mut body, info, href)
        .map_err(|e| AppError::internal_error(format!("LOCK response: {e}")))?;
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "application/xml; charset=utf-8")
        .header("Lock-Token", format!("<{}>", info.token))
        .body(Body::from(body))
        .map_err(|e| AppError::internal_error(e.to_string()))
}

/// LOCK `rest` in `m` (a refresh when it carries a token).
pub(super) async fn lock(
    state: &AppState,
    session: &SharedNcSession,
    m: &Mount,
    rest: &str,
    is_dir: bool,
    req: Request<Body>,
) -> Result<Response<Body>, AppError> {
    let (depth, timeout, refresh) = {
        let header_of = |n: &str| {
            req.headers()
                .get(n)
                .and_then(|v| v.to_str().ok())
                .map(str::to_owned)
        };
        (
            header_of("depth").unwrap_or_else(|| "infinity".into()),
            header_of("timeout"),
            header_of("if"),
        )
    };
    let body = axum::body::to_bytes(req.into_body(), MAX_BODY)
        .await
        .map_err(|_| AppError::payload_too_large("LOCK body too large"))?;
    let store = &state.webdav_lock_store;
    let href = href(session, m, rest, is_dir);
    if let Some(token) = refresh {
        let token = token.trim().trim_start_matches("(<").trim_end_matches(">)");
        let entry = store
            .refresh(token, timeout.as_deref())
            .filter(|e| e.path == key(m.id, rest))
            .ok_or_else(|| {
                AppError::precondition_failed(format!("Lock token not found or expired: {token}"))
            })?;
        return lock_answer(&entry.info, &href);
    }
    if body.is_empty() {
        return Err(AppError::bad_request("Invalid LOCK request"));
    }
    let (scope, type_, owner) = WebDavAdapter::parse_lockinfo(body.reader())
        .map_err(|e| AppError::bad_request(format!("Failed to parse LOCK request: {e}")))?;
    let info = LockInfo {
        token: format!("opaquelocktoken:{}", Uuid::new_v4()),
        owner: owner.or_else(|| Some(session.user.id.to_string())),
        depth,
        timeout,
        scope,
        type_,
    };
    let entry = store
        .acquire(&key(m.id, rest), info, Some(session.user.id))
        .map_err(|e| {
            AppError::locked(format!("Resource already locked by token {}", e.info.token))
        })?;
    lock_answer(&entry.info, &href)
}

/// UNLOCK: only the user who took the lock, and only on its own path.
pub(super) fn unlock(
    state: &AppState,
    session: &SharedNcSession,
    m: &Mount,
    rest: &str,
    req: &Request<Body>,
) -> Result<Response<Body>, AppError> {
    let token = req
        .headers()
        .get("lock-token")
        .and_then(|v| v.to_str().ok())
        .ok_or_else(|| AppError::bad_request("Lock-Token header required"))?
        .trim()
        .trim_start_matches('<')
        .trim_end_matches('>')
        .to_owned();
    let store = &state.webdav_lock_store;
    let gone = || AppError::conflict(format!("Lock token not found or already expired: {token}"));
    let entry = store.get_by_token(&token).ok_or_else(gone)?;
    if entry.path != key(m.id, rest) || entry.caller_user_id != Some(session.user.id) {
        tracing::info!(
            target: "audit",
            event = "webdav.unlock_denied",
            reason = "not_lock_owner",
            caller_id = %session.user.id,
            token = %token,
            "👮🏻‍♂️ UNLOCK refused inside a federated share: caller does not own the lock",
        );
        return Err(gone());
    }
    store.release(&token);
    Response::builder()
        .status(StatusCode::NO_CONTENT)
        .body(Body::empty())
        .map_err(|e| AppError::internal_error(e.to_string()))
}

/// The props a PROPPATCH sets or removes: `(set, namespace, name, value)`.
pub(crate) fn changes(body: &[u8]) -> Vec<(bool, String, String, String)> {
    use quick_xml::events::Event;
    use quick_xml::name::ResolveResult;
    let mut reader = quick_xml::NsReader::from_reader(body);
    let mut buf = Vec::new();
    let mut out = Vec::new();
    let mut set = true;
    let mut in_prop = false;
    let mut current: Option<(String, String)> = None;
    let mut text = String::new();
    loop {
        let Ok((ns, ev)) = reader.read_resolved_event_into(&mut buf) else {
            return out;
        };
        let ns = match ns {
            ResolveResult::Bound(n) => String::from_utf8_lossy(n.as_ref()).into_owned(),
            _ => String::new(),
        };
        let empty = matches!(ev, Event::Empty(_));
        match ev {
            Event::Start(e) | Event::Empty(e) if current.is_none() => {
                let local = String::from_utf8_lossy(e.local_name().as_ref()).into_owned();
                match (ns.as_str(), local.as_str(), in_prop) {
                    ("DAV:", "set", false) => set = true,
                    ("DAV:", "remove", false) => set = false,
                    ("DAV:", "prop", false) if !empty => in_prop = true,
                    (_, _, true) if empty => out.push((set, ns, local, String::new())),
                    (_, _, true) => {
                        current = Some((ns, local));
                        text.clear();
                    }
                    _ => {}
                }
            }
            Event::Text(t) => text.push_str(&t.decode().unwrap_or_default()),
            Event::End(e) => {
                let local = String::from_utf8_lossy(e.local_name().as_ref()).into_owned();
                match current.take() {
                    Some((cns, cl)) if cl == local && cns == ns => {
                        out.push((set, cns, cl, text.trim().to_owned()));
                    }
                    Some(c) => current = Some(c),
                    None if ns == "DAV:" && local == "prop" => in_prop = false,
                    None => {}
                }
            }
            Event::Eof => return out,
            _ => {}
        }
        buf.clear();
    }
}

/// PROPPATCH inside a mount: the favorite is the user's, here; anything
/// else is the sender's file's and goes there.
pub(super) async fn proppatch(
    state: &AppState,
    session: &SharedNcSession,
    m: &Mount,
    rest: &str,
    is_dir: bool,
    req: Request<Body>,
) -> Result<Response<Body>, AppError> {
    let body = axum::body::to_bytes(req.into_body(), MAX_BODY)
        .await
        .map_err(|_| AppError::payload_too_large("PROPPATCH body too large"))?;
    let all = changes(&body);
    let favorite = all
        .iter()
        .find(|(_, ns, name, _)| ns == OC && name == "favorite");
    let href = href(session, m, rest, is_dir);
    if let Some((set, _, _, value)) = favorite {
        let on = *set && !matches!(value.as_str(), "" | "0" | "false");
        set_favorite(state, session.user.id, m.id, rest, on).await?;
    }
    if all
        .iter()
        .all(|(_, ns, name, _)| ns == OC && name == "favorite")
    {
        let props: String = all
            .iter()
            .map(|(_, _, name, _)| format!("<oc:{name}/>"))
            .collect();
        return Ok(multistatus(&href, &props));
    }
    let Some(url) = m.url(rest) else {
        return Err(AppError::not_found("not located"));
    };
    let r = REMOTE_SERVERS
        .request(
            axum::http::Method::from_bytes(b"PROPPATCH").unwrap_or(axum::http::Method::POST),
            url,
        )
        .basic_auth(&m.secret, Some(""))
        .header(header::CONTENT_TYPE, "application/xml; charset=utf-8")
        .body(body.to_vec())
        .send()
        .await
        .map_err(|e| AppError::internal_error(format!("PROPPATCH at the sender: {e}")))?;
    let status = StatusCode::from_u16(r.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
    let text = r.text().await.unwrap_or_default();
    // The sender names its own path; the answer is about this one.
    let text = with_href(&text, |_| href.clone());
    let mut resp = Response::new(Body::from(text));
    *resp.status_mut() = status;
    resp.headers_mut().insert(
        header::CONTENT_TYPE,
        header::HeaderValue::from_static("application/xml; charset=utf-8"),
    );
    Ok(resp)
}

/// `text` with the content of its first `href` element (whatever its
/// namespace prefix) replaced by `to(old content)`.
pub(crate) fn with_href(text: &str, to: impl FnOnce(&str) -> String) -> String {
    let Some(name_end) = text.find(":href>").map(|i| i + ":href>".len()) else {
        return text.to_owned();
    };
    let Some(lt) = text[..name_end].rfind('<') else {
        return text.to_owned();
    };
    let close = format!("</{}", &text[lt + 1..name_end]);
    let Some(len) = text[name_end..].find(&close) else {
        return text.to_owned();
    };
    let old = &text[name_end..name_end + len];
    format!(
        "{}{}{}",
        &text[..name_end],
        to(old),
        &text[name_end + len..]
    )
}

fn multistatus(href: &str, props: &str) -> Response<Body> {
    let body = format!(
        "<?xml version=\"1.0\"?>\n<d:multistatus xmlns:d=\"DAV:\" xmlns:s=\"http://sabredav.org/ns\" \
         xmlns:oc=\"http://owncloud.org/ns\" xmlns:nc=\"http://nextcloud.org/ns\"><d:response>\
         <d:href>{href}</d:href><d:propstat><d:prop>{props}</d:prop>\
         <d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response></d:multistatus>\n"
    );
    let mut r = Response::new(Body::from(body));
    *r.status_mut() = StatusCode::MULTI_STATUS;
    r.headers_mut().insert(
        header::CONTENT_TYPE,
        header::HeaderValue::from_static("application/xml; charset=utf-8"),
    );
    r
}

async fn set_favorite(
    state: &AppState,
    user: Uuid,
    mount: i64,
    rest: &str,
    on: bool,
) -> Result<(), AppError> {
    let Some(pool) = state.db_pool.as_deref() else {
        return Ok(());
    };
    let q = if on {
        "INSERT INTO inplace.nc_remote_favorites (user_id, remote_share_id, path)
         VALUES ($1, $2, $3) ON CONFLICT DO NOTHING"
    } else {
        "DELETE FROM inplace.nc_remote_favorites
          WHERE user_id = $1 AND remote_share_id = $2 AND path = $3"
    };
    sqlx::query(q)
        .bind(user)
        .bind(mount)
        .bind(rest.trim_matches('/'))
        .execute(pool)
        .await
        .map_err(|e| AppError::internal_error(format!("favorite: {e}")))?;
    Ok(())
}

/// Which paths inside the mount `mount` are `user`'s favorites.
pub(super) async fn favorites(state: &AppState, user: Uuid, mount: i64) -> HashSet<String> {
    let Some(pool) = state.db_pool.as_deref() else {
        return HashSet::new();
    };
    sqlx::query_scalar(
        "SELECT path FROM inplace.nc_remote_favorites WHERE user_id = $1 AND remote_share_id = $2",
    )
    .bind(user)
    .bind(mount)
    .fetch_all(pool)
    .await
    .map(|v: Vec<String>| v.into_iter().collect())
    .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_end_their_parent_walk_at_the_mount() {
        assert_eq!(key(5, ""), "nc-remote:5");
        assert_eq!(key(5, "/a/b.txt"), "nc-remote:5/a/b.txt");
        // A native path never starts so.
        assert!(!key(5, "x").starts_with('/'));
    }

    #[test]
    fn hrefs_are_replaced_under_any_prefix() {
        let a = "<D:multistatus><D:response><D:href>/x/y</D:href></D:response>";
        assert_eq!(
            with_href(a, |old| format!("/new{old}")),
            "<D:multistatus><D:response><D:href>/new/x/y</D:href></D:response>"
        );
        let b = "<d:response><d:href>/a</d:href>";
        assert_eq!(
            with_href(b, |_| "/b".into()),
            "<d:response><d:href>/b</d:href>"
        );
        assert_eq!(with_href("<x/>", |_| "/b".into()), "<x/>");
    }

    #[test]
    fn proppatch_bodies_are_read_by_namespace() {
        let body = br#"<?xml version="1.0"?><d:propertyupdate xmlns:d="DAV:" xmlns:o="http://owncloud.org/ns"><d:set><d:prop><o:favorite>1</o:favorite><d:lastmodified>1700000000</d:lastmodified></d:prop></d:set><d:remove><d:prop><o:tags/></d:prop></d:remove></d:propertyupdate>"#;
        let c = changes(body);
        assert_eq!(
            c,
            vec![
                (true, OC.into(), "favorite".into(), "1".into()),
                (
                    true,
                    "DAV:".into(),
                    "lastmodified".into(),
                    "1700000000".into()
                ),
                (false, OC.into(), "tags".into(), String::new()),
            ]
        );
    }
}
