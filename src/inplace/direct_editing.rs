//! Direct editing: the Android and iOS apps open a text file in a web
//! editor served by the server, as Nextcloud does with its Text app.
//!
//! * `GET  ocs/v{1,2}.php/apps/files/api/v1/directEditing` lists the
//!   editors and creators (the `files.directEditing` capability carries
//!   its URL and an etag of the answer).
//! * `POST …/directEditing/open` (`path` or `fileId`, `editorId`) and
//!   `POST …/directEditing/create` (`path`, `editorId`, `creatorId`)
//!   answer `{url}`: `/apps/files/directEditing/{token}`.
//! * `GET …/directEditing/templates/{editor}/{creator}`: the one empty
//!   template.
//!
//! The token opens the editor page once (a second load is 404, as on
//! Nextcloud) and is good for ten minutes. Loading the page starts an
//! editing session bound to that one file and account: the page reads
//! and writes the file through `/apps/files/directEditing/session/content`
//! with the session key in a header, and nothing else. Writes go through
//! the upload service with the file's content hash as precondition, so a
//! change made elsewhere meanwhile is refused (412) rather than
//! overwritten. Sessions are kept per process and end after an hour
//! without use.
//!
//! The page is a plain text editor (no rich text, no live collaboration);
//! it speaks the apps' `DirectEditingMobileInterface` (`loading`,
//! `loaded`, `close`), so their close button and loading screen work.
//! Decision: `inplace/docs/decisions/nc-direct-editing.md`.

use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

use aes_gcm::aead::{OsRng, rand_core::RngCore};
use axum::{
    Router,
    body::{Body, Bytes},
    extract::{Path, State},
    http::{HeaderMap, HeaderValue, StatusCode, Uri, header},
    middleware,
    response::{IntoResponse, Response},
    routing::{get, post},
};
use futures::TryStreamExt;
use md5::{Digest, Md5};
use serde_json::{Value, json};
use uuid::Uuid;

use super::shares::{ocs, params};
use crate::application::ports::file_ports::FileRetrievalUseCase;
use crate::application::ports::scope_ports::{Access, Condition, Op, Scope};
use crate::application::services::scope_table::{PolicyRegistry, Site};
use crate::common::di::AppState;
use crate::domain::errors::ErrorKind;
use crate::domain::services::authorization::Subject;
use crate::interfaces::nextcloud::basic_auth_middleware::basic_auth_middleware;
use crate::interfaces::nextcloud::session::SharedNcSession;

const INFO_V1: &str = "/ocs/v1.php/apps/files/api/v1/directEditing";
const INFO_V2: &str = "/ocs/v2.php/apps/files/api/v1/directEditing";
const OPEN_V1: &str = "/ocs/v1.php/apps/files/api/v1/directEditing/open";
const OPEN_V2: &str = "/ocs/v2.php/apps/files/api/v1/directEditing/open";
const CREATE_V1: &str = "/ocs/v1.php/apps/files/api/v1/directEditing/create";
const CREATE_V2: &str = "/ocs/v2.php/apps/files/api/v1/directEditing/create";
const TEMPLATES_V1: &str =
    "/ocs/v1.php/apps/files/api/v1/directEditing/templates/{editor}/{creator}";
const TEMPLATES_V2: &str =
    "/ocs/v2.php/apps/files/api/v1/directEditing/templates/{editor}/{creator}";

/// The editor page and its one content endpoint; not OCS, not in the spec.
const PAGE: &str = "/apps/files/directEditing/{token}";
const CONTENT: &str = "/apps/files/directEditing/session/content";
const SESSION_HEADER: &str = "x-direct-editing-session";

const EDITOR: &str = "text";
const CREATOR: &str = "textdocument";

/// How long an unused link to the editor is good for.
const TOKEN_TTL: Duration = Duration::from_secs(10 * 60);
/// An editing session ends after this long without a read or write …
const SESSION_IDLE: Duration = Duration::from_secs(60 * 60);
/// … and after this long in any case.
const SESSION_MAX: Duration = Duration::from_secs(12 * 60 * 60);
/// Larger files are not opened in a browser text area.
const MAX_EDIT_BYTES: usize = 16 * 1024 * 1024;

/// Mime types Nextcloud's Text opens, as the reference lists them.
const MIMETYPES: [&str; 24] = [
    "text/markdown",
    "text/plain",
    "application/cmd",
    "application/x-empty",
    "application/x-msdos-program",
    "application/javascript",
    "application/json",
    "application/x-perl",
    "application/x-php",
    "application/x-tex",
    "application/xml",
    "application/yaml",
    "text/css",
    "text/csv",
    "text/html",
    "text/org",
    "text/x-c",
    "text/x-c++src",
    "text/x-h",
    "text/x-java-source",
    "text/x-ldif",
    "text/x-nfo",
    "text/x-python",
    "text/x-shellscript",
];

const READS: [(&str, &str); 4] = [
    ("GET", INFO_V1),
    ("GET", INFO_V2),
    ("GET", TEMPLATES_V1),
    ("GET", TEMPLATES_V2),
];
/// Opening hands out a session that writes the file, so it needs what a
/// write over WebDAV needs.
const WRITES: [(&str, &str); 4] = [
    ("POST", OPEN_V1),
    ("POST", OPEN_V2),
    ("POST", CREATE_V1),
    ("POST", CREATE_V2),
];

pub fn routes(state: Arc<AppState>) -> Router<Arc<AppState>> {
    let ocs_routes = Router::new()
        .route(INFO_V1, get(info))
        .route(INFO_V2, get(info))
        .route(TEMPLATES_V1, get(templates))
        .route(TEMPLATES_V2, get(templates))
        .route(OPEN_V1, post(open))
        .route(OPEN_V2, post(open))
        .route(CREATE_V1, post(create))
        .route(CREATE_V2, post(create))
        .route_layer(middleware::from_fn_with_state(
            state.clone(),
            crate::interfaces::middleware::policy::policy_gate_layer,
        ))
        .layer(middleware::from_fn_with_state(state, basic_auth_middleware));
    // The page and its content endpoint authenticate by token and session
    // key, not by account.
    let page = Router::new()
        .route(CONTENT, get(read_content).put(write_content))
        .route(PAGE, get(page));
    ocs_routes.merge(page)
}

pub fn declare_policies(reg: &mut PolicyRegistry) {
    for (method, path) in READS {
        reg.declare(
            Site::Exact(Op::Rest(method, path)),
            vec![Condition::scope(Scope::Files, Access::ReadOnly)],
        );
    }
    for (method, path) in WRITES {
        reg.declare(
            Site::Exact(Op::Rest(method, path)),
            vec![Condition::scope(Scope::Files, Access::ReadWrite)],
        );
    }
}

pub fn non_spec_ops() -> Vec<Op> {
    READS
        .iter()
        .chain(WRITES.iter())
        .map(|(m, p)| Op::Rest(m, p))
        .collect()
}

fn editors() -> Value {
    json!({
        "editors": {
            EDITOR: {
                "id": EDITOR,
                "name": "Nextcloud Text",
                "mimetypes": MIMETYPES,
                "optionalMimetypes": [],
                "secure": false,
            }
        },
        "creators": {
            CREATOR: {
                "id": CREATOR,
                "editor": EDITOR,
                "name": "Text document",
                "extension": "md",
                "templates": false,
                "mimetype": "text/markdown",
            }
        }
    })
}

/// The `files.directEditing` capability entry.
pub fn capability(base_url: &str) -> Value {
    let etag = hex::encode(Md5::digest(editors().to_string().as_bytes()));
    json!({
        "url": format!("{}{INFO_V2}", base_url.trim_end_matches('/')),
        "etag": etag,
        "supportsFileId": true,
    })
}

async fn info(uri: Uri) -> Response {
    ocs(&uri, StatusCode::OK, "OK", editors())
}

async fn templates(uri: Uri, Path((editor, creator)): Path<(String, String)>) -> Response {
    if editor != EDITOR || creator != CREATOR {
        return refused(&uri, "Invalid editor");
    }
    ocs(
        &uri,
        StatusCode::OK,
        "OK",
        json!({ "templates": { "empty": {
            "id": "empty", "title": "Empty file", "preview": null,
            "extension": "md", "mimetype": "text/markdown",
        } } }),
    )
}

/// Nextcloud's refusals: 403 with `data.message`.
fn refused(uri: &Uri, message: &str) -> Response {
    ocs(
        uri,
        StatusCode::FORBIDDEN,
        "",
        json!({ "message": message }),
    )
}

// ───────────────────────────── tokens and sessions ─────────────────────

struct Pending {
    user: Uuid,
    file: Uuid,
    name: String,
    created: Instant,
}

struct Editing {
    user: Uuid,
    file: Uuid,
    started: Instant,
    used: Instant,
}

static PENDING: LazyLock<Mutex<HashMap<String, Pending>>> = LazyLock::new(Default::default);
static EDITING: LazyLock<Mutex<HashMap<String, Editing>>> = LazyLock::new(Default::default);

/// `len` random letters and digits (Nextcloud's tokens are 64 of them).
fn random_token(len: usize) -> String {
    const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";
    let limit = 256 - 256 % ALPHABET.len();
    let mut out = String::with_capacity(len);
    let mut buf = [0u8; 64];
    while out.len() < len {
        OsRng.fill_bytes(&mut buf);
        for b in buf {
            if usize::from(b) < limit && out.len() < len {
                out.push(char::from(ALPHABET[usize::from(b) % ALPHABET.len()]));
            }
        }
    }
    out
}

fn issue_token(user: Uuid, file: Uuid, name: String, now: Instant) -> String {
    let token = random_token(64);
    if let Ok(mut pending) = PENDING.lock() {
        pending.retain(|_, p| now.duration_since(p.created) < TOKEN_TTL);
        pending.insert(
            token.clone(),
            Pending {
                user,
                file,
                name,
                created: now,
            },
        );
    }
    token
}

/// The token's file, once: the token is gone afterwards.
fn redeem_token(token: &str, now: Instant) -> Option<Pending> {
    let mut pending = PENDING.lock().ok()?;
    let p = pending.remove(token)?;
    (now.duration_since(p.created) < TOKEN_TTL).then_some(p)
}

fn start_session(user: Uuid, file: Uuid, now: Instant) -> String {
    let key = random_token(64);
    if let Ok(mut editing) = EDITING.lock() {
        editing.retain(|_, e| live(e, now));
        editing.insert(
            key.clone(),
            Editing {
                user,
                file,
                started: now,
                used: now,
            },
        );
    }
    key
}

fn live(e: &Editing, now: Instant) -> bool {
    now.duration_since(e.used) < SESSION_IDLE && now.duration_since(e.started) < SESSION_MAX
}

/// The session's account and file, marking it used.
fn session(key: &str, now: Instant) -> Option<(Uuid, Uuid)> {
    let mut editing = EDITING.lock().ok()?;
    let e = editing.get_mut(key)?;
    if !live(e, now) {
        editing.remove(key);
        return None;
    }
    e.used = now;
    Some((e.user, e.file))
}

fn rejected(reason: &'static str) -> Response {
    tracing::info!(
        target: "audit",
        event = "nc_direct_editing.rejected",
        reason,
        "👮🏻‍♂️ direct editing refused: unknown or expired {reason}",
    );
    StatusCode::NOT_FOUND.into_response()
}

// ───────────────────────────── open and create ─────────────────────────

/// The Enoiko id of the file with Nextcloud number `nc_id`.
async fn by_number(state: &AppState, nc_id: i64) -> Option<Uuid> {
    let pool = state.db_pool.as_deref()?;
    sqlx::query_scalar(
        "SELECT object_id FROM storage.nextcloud_object_ids WHERE id = $1 AND object_type = 'file'",
    )
    .bind(nc_id)
    .fetch_optional(pool)
    .await
    .ok()
    .flatten()
}

/// The Nextcloud number of the file at `path` in the account's tree, as
/// its clients see it (share mounts included).
async fn number_at(state: &Arc<AppState>, session: &SharedNcSession, path: &str) -> Option<i64> {
    let body = r#"<?xml version="1.0"?><d:propfind xmlns:d="DAV:" xmlns:oc="http://owncloud.org/ns"><d:prop><oc:fileid/><d:resourcetype/></d:prop></d:propfind>"#;
    let r = super::files::own_dav(
        state,
        session,
        "PROPFIND",
        path.trim_start_matches('/'),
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
    if xml.contains("collection") {
        return None;
    }
    let start = xml.find("fileid>")? + "fileid>".len();
    let end = xml[start..].find('<')?;
    xml[start..start + end].trim().parse().ok()
}

/// The link to the editor for file `file`, once the account may read it.
async fn link_for(state: &AppState, user: Uuid, file: Uuid) -> Option<String> {
    let dto = state
        .applications
        .file_retrieval_service
        .get_file_with_perms(&file.to_string(), Subject::User(user))
        .await
        .ok()?;
    let token = issue_token(user, file, dto.name, Instant::now());
    Some(format!(
        "{}/apps/files/directEditing/{token}",
        state.core.config.base_url().trim_end_matches('/')
    ))
}

fn path_of(p: &HashMap<String, String>) -> String {
    let path = p.get("path").map(String::as_str).unwrap_or("");
    format!("/{}", path.trim_start_matches('/'))
}

async fn open(
    State(state): State<Arc<AppState>>,
    session: SharedNcSession,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let p = params(&uri, &headers, &body);
    if p.get("editorId")
        .is_some_and(|e| !e.is_empty() && e != EDITOR)
    {
        return refused(&uri, "Invalid editor");
    }
    let path = path_of(&p);
    let file = match p.get("fileId").and_then(|f| f.parse::<i64>().ok()) {
        Some(nc_id) => by_number(&state, nc_id).await,
        None => match number_at(&state, &session, &path).await {
            Some(nc_id) => by_number(&state, nc_id).await,
            None => None,
        },
    };
    let link = match file {
        Some(file) => link_for(&state, session.user.id, file).await,
        None => None,
    };
    match link {
        Some(url) => ocs(&uri, StatusCode::OK, "OK", json!({ "url": url })),
        None => refused(
            &uri,
            &format!("Failed to open file: /{}/files{path}", session.raw_username),
        ),
    }
}

async fn create(
    State(state): State<Arc<AppState>>,
    session: SharedNcSession,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let p = params(&uri, &headers, &body);
    if p.get("editorId").map(String::as_str) != Some(EDITOR)
        || p.get("creatorId").map(String::as_str) != Some(CREATOR)
    {
        return refused(&uri, "Failed to create file: Invalid creator");
    }
    let path = path_of(&p);
    if path == "/" {
        return refused(&uri, "Failed to create file: Invalid path");
    }
    let put = super::files::own_dav(
        &state,
        &session,
        "PUT",
        path.trim_start_matches('/'),
        &[
            ("if-none-match", "*".to_owned()),
            ("content-type", "text/markdown".to_owned()),
        ],
        Body::empty(),
    )
    .await;
    match put {
        Ok(r) if r.status().is_success() => {}
        Ok(r) if r.status() == StatusCode::PRECONDITION_FAILED => {
            return refused(&uri, "Failed to create file: File already exists");
        }
        Ok(r) => {
            return refused(
                &uri,
                &format!("Failed to create file: {}", r.status().as_u16()),
            );
        }
        Err(e) => return refused(&uri, &format!("Failed to create file: {}", e.message)),
    }
    let file = match number_at(&state, &session, &path).await {
        Some(nc_id) => by_number(&state, nc_id).await,
        None => None,
    };
    let link = match file {
        Some(file) => link_for(&state, session.user.id, file).await,
        None => None,
    };
    match link {
        Some(url) => ocs(&uri, StatusCode::OK, "OK", json!({ "url": url })),
        None => refused(&uri, "Failed to create file"),
    }
}

// ───────────────────────────── the editor ──────────────────────────────

async fn page(Path(token): Path<String>) -> Response {
    let Some(p) = redeem_token(&token, Instant::now()) else {
        return rejected("token");
    };
    let key = start_session(p.user, p.file, Instant::now());
    let nonce = random_token(24);
    let html = EDITOR_HTML
        .replace("{{nonce}}", &nonce)
        .replace("{{title}}", &escape_html(&p.name))
        .replace("{{session}}", &escape_html(&key))
        .replace("{{content_url}}", CONTENT)
        .replace("{{session_header}}", SESSION_HEADER);
    let mut r = html.into_response();
    let h = r.headers_mut();
    h.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/html; charset=utf-8"),
    );
    if let Ok(csp) = HeaderValue::from_str(&format!(
        "default-src 'none'; script-src 'nonce-{nonce}'; style-src 'nonce-{nonce}'; \
         connect-src 'self'; base-uri 'none'; form-action 'none'; frame-ancestors 'self'"
    )) {
        h.insert(header::CONTENT_SECURITY_POLICY, csp);
    }
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    h.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    h.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    r
}

fn escape_html(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

fn session_of(headers: &HeaderMap) -> Option<(Uuid, Uuid)> {
    let key = headers.get(SESSION_HEADER)?.to_str().ok()?;
    session(key, Instant::now())
}

fn quoted(hash: &str) -> String {
    format!("\"{hash}\"")
}

async fn read_content(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    let Some((user, file)) = session_of(&headers) else {
        return rejected("session");
    };
    let id = file.to_string();
    let retrieval = &state.applications.file_retrieval_service;
    let dto = match retrieval
        .get_file_with_perms(&id, Subject::User(user))
        .await
    {
        Ok(d) => d,
        Err(e) => return status_of(e.kind).into_response(),
    };
    if dto.size as usize > MAX_EDIT_BYTES {
        return StatusCode::PAYLOAD_TOO_LARGE.into_response();
    }
    let stream = match retrieval
        .get_file_range_stream_with_perms(&id, Subject::User(user), 0, None)
        .await
    {
        Ok(s) => s,
        Err(e) => return status_of(e.kind).into_response(),
    };
    let chunks: Result<Vec<Bytes>, _> = Box::into_pin(stream).try_collect().await;
    let Ok(chunks) = chunks else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    let mut r = chunks.concat().into_response();
    let h = r.headers_mut();
    h.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/plain; charset=utf-8"),
    );
    if let Ok(v) = HeaderValue::from_str(&quoted(&dto.content_hash)) {
        h.insert(header::ETAG, v);
    }
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    r
}

async fn write_content(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    body: Body,
) -> Response {
    let Some((user, file)) = session_of(&headers) else {
        return rejected("session");
    };
    // Without the version the page started from, a write could undo a
    // change made elsewhere meanwhile.
    let Some(expected) = headers
        .get(header::IF_MATCH)
        .and_then(|v| v.to_str().ok())
        .map(|v| v.trim().trim_matches('"').to_owned())
        .filter(|v| !v.is_empty())
    else {
        return StatusCode::PRECONDITION_REQUIRED.into_response();
    };
    let id = file.to_string();
    let name = match state
        .applications
        .file_retrieval_service
        .get_file_with_perms(&id, Subject::User(user))
        .await
    {
        Ok(d) => d.name,
        Err(e) => return status_of(e.kind).into_response(),
    };
    let dedup = &state.core.blob_handler;
    let ingested = match crate::interfaces::upload_ingest::ingest_body_to_cas(
        body,
        dedup,
        &name,
        "text/plain",
        MAX_EDIT_BYTES,
    )
    .await
    {
        Ok(i) => i,
        Err(e) => return e.status_code.into_response(),
    };
    match state
        .applications
        .file_upload_service
        .update_file_content_by_id_with_perms(user, &id, ingested.stored(), None, Some(&expected))
        .await
    {
        Ok(dto) => {
            let mut r = StatusCode::NO_CONTENT.into_response();
            if let Ok(v) = HeaderValue::from_str(&quoted(&dto.content_hash)) {
                r.headers_mut().insert(header::ETAG, v);
            }
            r
        }
        Err(e) => status_of(e.kind).into_response(),
    }
}

fn status_of(kind: ErrorKind) -> StatusCode {
    match kind {
        ErrorKind::NotFound => StatusCode::NOT_FOUND,
        ErrorKind::AccessDenied => StatusCode::FORBIDDEN,
        ErrorKind::PreconditionFailed => StatusCode::PRECONDITION_FAILED,
        ErrorKind::QuotaExceeded => StatusCode::INSUFFICIENT_STORAGE,
        _ => StatusCode::INTERNAL_SERVER_ERROR,
    }
}

const EDITOR_HTML: &str = include_str!("direct_editing.html");

#[cfg(test)]
mod tests {
    use super::*;

    // Nextcloud's link opens the editor once; a second load (a shared or
    // logged link) must not open the file again.
    #[test]
    fn a_token_opens_once_and_expires() {
        let (user, file) = (Uuid::new_v4(), Uuid::new_v4());
        let now = Instant::now();
        let t = issue_token(user, file, "a.md".into(), now);
        assert_eq!(t.len(), 64);
        let p = redeem_token(&t, now).expect("first load");
        assert_eq!((p.user, p.file), (user, file));
        assert!(redeem_token(&t, now).is_none());
        let late = issue_token(user, file, "a.md".into(), now);
        assert!(redeem_token(&late, now + TOKEN_TTL).is_none());
    }

    // A session reaches only its own file and ends when idle.
    #[test]
    fn sessions_end_when_idle() {
        let (user, file) = (Uuid::new_v4(), Uuid::new_v4());
        let now = Instant::now();
        let key = start_session(user, file, now);
        assert_eq!(session(&key, now), Some((user, file)));
        assert_eq!(session("nope", now), None);
        assert_eq!(session(&key, now + SESSION_IDLE), None);
    }

    #[test]
    fn the_page_escapes_the_file_name() {
        assert_eq!(
            escape_html(r#"<b>"x"&'y'.md"#),
            "&lt;b&gt;&quot;x&quot;&amp;&#39;y&#39;.md"
        );
        assert!(EDITOR_HTML.contains("{{nonce}}"));
        assert!(EDITOR_HTML.contains("DirectEditingMobileInterface"));
    }

    #[test]
    fn capability_points_at_the_editor_list() {
        let c = capability("https://cloud.example/");
        assert_eq!(
            c["url"],
            "https://cloud.example/ocs/v2.php/apps/files/api/v1/directEditing"
        );
        assert_eq!(c["supportsFileId"], true);
        assert_eq!(c["etag"].as_str().unwrap().len(), 32);
    }
}
