//! Folder descriptions, Nextcloud's "rich workspace": the text of a
//! `Readme.md` above the listing of its folder, in the web page and in the
//! apps.
//!
//! * PROPFIND answers `nc:rich-workspace` (the text) and
//!   `nc:rich-workspace-file` (the file's number) on folders, and the same
//!   again as `…-flat`, when asked for ([`decorate`]).
//! * `GET ocs/v{1,2}.php/apps/text/workspace?path=` names the file, `POST
//!   …/workspace/direct` opens it in the server's editor
//!   (`super::direct_editing`), and makes it first where there is none.
//!
//! Decision: `inplace/docs/decisions/nc-rich-workspace.md`.

use std::collections::HashMap;
use std::sync::Arc;

use axum::Router;
use axum::body::{Body, Bytes};
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode, Uri};
use axum::middleware;
use axum::response::Response;
use axum::routing::{get, post};
use futures::{StreamExt, TryStreamExt};
use serde_json::json;
use sqlx::PgPool;
use uuid::Uuid;

use super::dav::tag_props::{file_id, insert_props};
use super::dav::xml::escape;
use super::shares::{ocs, params};
use super::{direct_editing, files};
use crate::application::ports::file_ports::FileRetrievalUseCase;
use crate::application::ports::scope_ports::{Access, Condition, Op, Scope};
use crate::application::services::scope_table::{PolicyRegistry, Site};
use crate::common::di::AppState;
use crate::domain::services::authorization::Subject;
use crate::inplace::multistatus::find_bytes;
use crate::interfaces::nextcloud::basic_auth_middleware::basic_auth_middleware;
use crate::interfaces::nextcloud::session::SharedNcSession;

/// The first of these in a folder is its description.
const NAMES: [&str; 4] = ["Readme.md", "README.md", "readme.md", ".Readme.md"];
/// Of a longer text the listing has the beginning. Nextcloud sends all of
/// it, with every listing of the folder and of the one above.
const MOST_BYTES: u64 = 256 * 1024;
/// Texts read at a time for one page of a listing.
const AT_ONCE: usize = 4;

const FIND_V1: &str = "/ocs/v1.php/apps/text/workspace";
const FIND_V2: &str = "/ocs/v2.php/apps/text/workspace";
const EDIT_V1: &str = "/ocs/v1.php/apps/text/workspace/direct";
const EDIT_V2: &str = "/ocs/v2.php/apps/text/workspace/direct";

pub fn routes(state: Arc<AppState>) -> Router<Arc<AppState>> {
    Router::new()
        .route(FIND_V1, get(find))
        .route(FIND_V2, get(find))
        .route(EDIT_V1, post(edit))
        .route(EDIT_V2, post(edit))
        .route_layer(middleware::from_fn_with_state(
            state.clone(),
            crate::interfaces::middleware::policy::policy_gate_layer,
        ))
        .layer(middleware::from_fn_with_state(state, basic_auth_middleware))
}

/// Opening hands out a session that writes the file.
const OPS: [(&str, &str, Access); 4] = [
    ("GET", FIND_V1, Access::ReadOnly),
    ("GET", FIND_V2, Access::ReadOnly),
    ("POST", EDIT_V1, Access::ReadWrite),
    ("POST", EDIT_V2, Access::ReadWrite),
];

pub fn declare_policies(reg: &mut PolicyRegistry) {
    for (method, path, access) in OPS {
        reg.declare(
            Site::Exact(Op::Rest(method, path)),
            vec![Condition::scope(Scope::Files, access)],
        );
    }
}

pub fn non_spec_ops() -> Vec<Op> {
    OPS.iter().map(|(m, p, _)| Op::Rest(m, p)).collect()
}

// ───────────────────────────── the properties ──────────────────────────

#[derive(sqlx::FromRow)]
struct Description {
    folder: i64,
    file: Uuid,
    size: i64,
}

/// The descriptions of the folders with these Nextcloud numbers.
async fn descriptions(pool: &PgPool, folders: &[i64]) -> sqlx::Result<Vec<Description>> {
    sqlx::query_as(
        "SELECT DISTINCT ON (n.id) n.id AS folder, f.id AS file, f.size
           FROM storage.nextcloud_object_ids n
           JOIN storage.files f ON f.folder_id = n.object_id
          WHERE n.id = ANY($1) AND n.object_type = 'folder'
            AND NOT f.is_trashed AND f.name = ANY($2)
          ORDER BY n.id, array_position($2, f.name::text)",
    )
    .bind(folders)
    .bind(NAMES.map(str::to_owned).to_vec())
    .fetch_all(pool)
    .await
}

/// The beginning of the text, as far as `user` may read it.
async fn text(state: &AppState, user: Uuid, d: &Description) -> Option<String> {
    if d.size <= 0 {
        return Some(String::new());
    }
    let end = (d.size as u64).min(MOST_BYTES);
    let stream = state
        .applications
        .file_retrieval_service
        .get_file_range_stream_with_perms(&d.file.to_string(), Subject::User(user), 0, Some(end))
        .await
        .ok()?;
    let chunks: Vec<Bytes> = Box::into_pin(stream).try_collect().await.ok()?;
    Some(xml_text(&chunks.concat()))
}

/// Without what XML cannot carry: one such character and no client could
/// read the listing. A character cut in two at the end is left out.
pub(super) fn xml_text(bytes: &[u8]) -> String {
    let whole = match std::str::from_utf8(bytes) {
        Err(e) if e.error_len().is_none() => &bytes[..e.valid_up_to()],
        _ => bytes,
    };
    String::from_utf8_lossy(whole)
        .chars()
        .filter(|c| {
            matches!(c, '\t' | '\n' | '\r') || (*c >= ' ' && !matches!(c, '\u{fffe}' | '\u{ffff}'))
        })
        .collect()
}

/// Fill in the descriptions of the folders among `blocks`, the responses of
/// one page of a listing; `flat` adds the properties of that name.
pub async fn decorate(
    state: &Arc<AppState>,
    pool: &PgPool,
    user: Uuid,
    flat: bool,
    blocks: Vec<Vec<u8>>,
) -> Vec<Vec<u8>> {
    let ids: Vec<Option<i64>> = blocks
        .iter()
        .map(|b| find_bytes(b, TEXT).and_then(|_| file_id(b)))
        .collect();
    let folders: Vec<i64> = ids.iter().flatten().copied().collect();
    if folders.is_empty() {
        return blocks;
    }
    let found = match descriptions(pool, &folders).await {
        Ok(found) => found,
        Err(e) => {
            // Presentational: a listing without texts beats a failed sync.
            tracing::warn!(target: "oxicloud::nc", "folder descriptions: {e}");
            return blocks;
        }
    };
    let files: Vec<String> = found.iter().map(|d| d.file.to_string()).collect();
    let files: Vec<&str> = files.iter().map(String::as_str).collect();
    let numbers = match state.nextcloud.as_ref() {
        Some(nc) if !files.is_empty() => nc
            .file_ids
            .get_or_create_file_ids(&files)
            .await
            .unwrap_or_default(),
        _ => HashMap::new(),
    };
    let mut texts: HashMap<i64, (i64, String)> = HashMap::new();
    let mut reading = futures::stream::iter(found.into_iter().map(|d| {
        let (state, number) = (state.clone(), numbers.get(&d.file).copied());
        async move { Some((d.folder, (number?, text(&state, user, &d).await?))) }
    }))
    .buffer_unordered(AT_ONCE);
    while let Some(read) = reading.next().await {
        texts.extend(read);
    }
    blocks
        .into_iter()
        .zip(ids)
        .map(|(b, id)| match id {
            Some(id) => describe(b, texts.get(&id), flat),
            None => b,
        })
        .collect()
}

/// What `super::props` writes on every folder.
const TEXT: &[u8] = b"<nc:rich-workspace></nc:rich-workspace>";
const FILE: &[u8] = b"<nc:rich-workspace-file></nc:rich-workspace-file>";

fn describe(mut block: Vec<u8>, found: Option<&(i64, String)>, flat: bool) -> Vec<u8> {
    let (number, text) = match found {
        Some((number, text)) => (number.to_string(), escape(text).to_string()),
        None => Default::default(),
    };
    for (empty, name, value) in [
        (TEXT, "nc:rich-workspace", &text),
        (FILE, "nc:rich-workspace-file", &number),
    ] {
        if let Some(at) = find_bytes(&block, empty) {
            let full = format!("<{name}>{value}</{name}>");
            block.splice(at..at + empty.len(), full.into_bytes());
        }
    }
    if flat {
        block = insert_props(
            block,
            &format!(
                "<nc:rich-workspace-flat>{text}</nc:rich-workspace-flat>\
                 <nc:rich-workspace-file-flat>{number}</nc:rich-workspace-file-flat>"
            ),
        );
    }
    block
}

// ───────────────────────────── the API ─────────────────────────────────

/// A folder of the caller's tree.
struct Folder {
    /// With a leading and no trailing slash, the root empty.
    path: String,
    permissions: u8,
    /// Its description's Nextcloud number.
    described_by: Option<i64>,
}

fn between<'a>(xml: &'a str, tag: &str) -> Option<&'a str> {
    let open = format!("<{tag}>");
    let start = xml.find(&open)? + open.len();
    Some(&xml[start..start + xml[start..].find('<')?])
}

/// Nextcloud's permission bits from the letters of `oc:permissions`.
fn bits(letters: &str) -> u8 {
    let has = |any: &str, bit: u8| {
        if letters.contains(|c| any.contains(c)) {
            bit
        } else {
            0
        }
    };
    1 | has("NV", 2) | has("CK", 4) | has("D", 8) | has("R", 16)
}

/// `None` when there is no such folder.
async fn folder(state: &Arc<AppState>, session: &SharedNcSession, path: &str) -> Option<Folder> {
    let path = path.trim_matches('/');
    let body = r#"<?xml version="1.0"?><d:propfind xmlns:d="DAV:" xmlns:oc="http://owncloud.org/ns" xmlns:nc="http://nextcloud.org/ns"><d:prop><oc:fileid/><oc:permissions/><d:resourcetype/><nc:rich-workspace-file/></d:prop></d:propfind>"#;
    let r = files::own_dav(
        state,
        session,
        "PROPFIND",
        path,
        &[("depth", "0".to_owned())],
        Body::from(body),
    )
    .await
    .ok()?;
    if r.status() != StatusCode::MULTI_STATUS {
        return None;
    }
    let bytes = axum::body::to_bytes(r.into_body(), 4 * MOST_BYTES as usize)
        .await
        .ok()?;
    let xml = String::from_utf8_lossy(&bytes);
    // Files have no description.
    let described_by = between(&xml, "nc:rich-workspace-file")?.parse().ok();
    Some(Folder {
        path: if path.is_empty() {
            String::new()
        } else {
            format!("/{path}")
        },
        permissions: bits(between(&xml, "oc:permissions").unwrap_or("")),
        described_by,
    })
}

async fn find(State(state): State<Arc<AppState>>, session: SharedNcSession, uri: Uri) -> Response {
    let asked = params(&uri, &HeaderMap::new(), &[]);
    let nothing = |more: serde_json::Value| {
        let mut data = json!({ "message": "No workspace file found" });
        if let (Some(data), Some(more)) = (data.as_object_mut(), more.as_object()) {
            data.extend(more.clone());
        }
        ocs(&uri, StatusCode::NOT_FOUND, "", data)
    };
    let path = asked.get("path").map(String::as_str).unwrap_or("");
    let Some(folder) = folder(&state, &session, path).await else {
        return nothing(json!({}));
    };
    let about = json!({ "permissions": folder.permissions });
    let Some(number) = folder.described_by else {
        return nothing(json!({ "folder": about }));
    };
    let file = match direct_editing::by_number(&state, number).await {
        Some(file) => state
            .applications
            .file_retrieval_service
            .get_file_with_perms(&file.to_string(), Subject::User(session.user.id))
            .await
            .ok(),
        None => None,
    };
    let Some(file) = file else {
        return nothing(json!({ "folder": about }));
    };
    ocs(
        &uri,
        StatusCode::OK,
        "OK",
        json!({
            "file": {
                "id": number,
                "mimetype": "text/markdown",
                "name": file.name,
                "path": format!("{}/{}", folder.path, file.name),
            },
            "folder": about,
        }),
    )
}

async fn edit(
    State(state): State<Arc<AppState>>,
    session: SharedNcSession,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let refused = || {
        ocs(
            &uri,
            StatusCode::FORBIDDEN,
            "",
            json!("Failed to create file"),
        )
    };
    let asked = params(&uri, &headers, &body);
    let path = asked.get("path").map(String::as_str).unwrap_or("");
    let Some(folder) = folder(&state, &session, path).await else {
        return refused();
    };
    let number = match folder.described_by {
        Some(number) => Some(number),
        None => {
            let path = format!("{}/{}", folder.path, NAMES[0]);
            if direct_editing::new_file(&state, &session, &path)
                .await
                .is_err()
            {
                return refused();
            }
            direct_editing::number_at(&state, &session, &path).await
        }
    };
    let file = match number {
        Some(number) => direct_editing::by_number(&state, number).await,
        None => None,
    };
    let link = match file {
        Some(file) => direct_editing::link_for(&state, session.user.id, file).await,
        None => None,
    };
    match link {
        Some(url) => ocs(&uri, StatusCode::OK, "OK", json!({ "url": url })),
        None => refused(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_text_never_breaks_the_listing() {
        assert_eq!(xml_text(b"a\0\x1bb\n<c>"), "ab\n<c>");
        // Cut in the middle of the "ü"; and not a text at all.
        assert_eq!(xml_text(&"grün".as_bytes()[..3]), "gr");
        assert_eq!(xml_text(b"\xffx"), "\u{fffd}x");
        let block = [b"<d:prop>", TEXT, FILE, b"</d:prop>"].concat();
        let out = describe(block, Some(&(7, "<b> & c".to_owned())), true);
        assert_eq!(
            String::from_utf8(out).unwrap(),
            "<d:prop><nc:rich-workspace>&lt;b&gt; &amp; c</nc:rich-workspace>\
             <nc:rich-workspace-file>7</nc:rich-workspace-file>\
             <nc:rich-workspace-flat>&lt;b&gt; &amp; c</nc:rich-workspace-flat>\
             <nc:rich-workspace-file-flat>7</nc:rich-workspace-file-flat></d:prop>"
        );
    }

    #[test]
    fn permissions_are_read_from_the_letters() {
        assert_eq!(bits("RGDNVCK"), 31);
        assert_eq!(bits("SG"), 1);
        assert_eq!(bits("SRGNVCK"), 23);
    }
}
