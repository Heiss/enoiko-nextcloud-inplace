//! The addresses Nextcloud's clients ask for a preview at: by id, by path,
//! of a version, of something in the trash, and of what a link shares.

use std::collections::HashMap;
use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::middleware;
use axum::response::Response;
use axum::routing::get;
use uuid::Uuid;

use super::{Source, Wanted, icons, nothing, respond, type_of};
use crate::application::dtos::file_dto::FileDto;
use crate::application::ports::file_ports::FileRetrievalUseCase;
use crate::application::ports::folder_ports::FolderUseCase;
use crate::application::ports::scope_ports::{Access, Condition, Op, Scope};
use crate::application::services::scope_table::{PolicyRegistry, Site};
use crate::common::di::AppState;
use crate::domain::services::authorization::Subject;
use crate::infrastructure::services::share_unlock_cookie;
use crate::interfaces::middleware::auth::AuthUser;
use crate::interfaces::nextcloud::basic_auth_middleware::basic_auth_middleware;
use crate::interfaces::nextcloud::session::SharedNcSession;

type Asked = Query<HashMap<String, String>>;

/// Without pretty URLs `/index.php` comes first; clients ask for both.
const BY_ID: &str = "/core/preview";
const BY_PATH: [&str; 2] = ["/index.php/core/preview.png", "/core/preview.png"];
const THUMBNAIL: [&str; 2] = [
    "/index.php/apps/files/api/v1/thumbnail/{x}/{y}/{*file}",
    "/apps/files/api/v1/thumbnail/{x}/{y}/{*file}",
];
const VERSION: [&str; 2] = [
    "/index.php/apps/files_versions/preview",
    "/apps/files_versions/preview",
];
const TRASH: [&str; 2] = [
    "/index.php/apps/files_trashbin/preview",
    "/apps/files_trashbin/preview",
];

fn paths() -> impl Iterator<Item = &'static str> {
    std::iter::once(BY_ID)
        .chain(BY_PATH)
        .chain(THUMBNAIL)
        .chain(VERSION)
        .chain(TRASH)
}

pub fn routes(state: Arc<AppState>) -> Router<Arc<AppState>> {
    let mut router = Router::new().route(BY_ID, get(preview));
    for path in BY_PATH {
        router = router.route(path, get(by_path));
    }
    for path in THUMBNAIL {
        router = router.route(path, get(thumbnail));
    }
    for path in VERSION {
        router = router.route(path, get(of_version));
    }
    for path in TRASH {
        router = router.route(path, get(of_trashed));
    }
    router
        .route_layer(middleware::from_fn_with_state(
            state.clone(),
            crate::interfaces::middleware::policy::policy_gate_layer,
        ))
        .layer(middleware::from_fn_with_state(state, basic_auth_middleware))
}

/// The token of a link is the credential; the pictures of file types are
/// for everyone.
pub fn public_routes() -> Router<Arc<AppState>> {
    Router::new()
        .route(
            "/index.php/apps/files_sharing/publicpreview/{token}",
            get(of_link),
        )
        .route("/apps/files_sharing/publicpreview/{token}", get(of_link))
        .route("/index.php/s/{token}/preview", get(of_linked_file))
        .route("/s/{token}/preview", get(of_linked_file))
        .route("/core/img/{group}/{name}", get(icons::icon))
        .route("/index.php/core/img/{group}/{name}", get(icons::icon))
        .route("/apps/{app}/img/{name}", get(icons::of_app))
        .route("/index.php/apps/{app}/img/{name}", get(icons::of_app))
        .route("/custom_apps/{app}/img/{name}", get(icons::of_app))
}

pub fn declare_policies(reg: &mut PolicyRegistry) {
    for path in paths() {
        reg.declare(
            Site::Exact(Op::Rest("GET", path)),
            vec![Condition::scope(Scope::Files, Access::ReadOnly)],
        );
    }
}

pub fn non_spec_ops() -> Vec<Op> {
    paths().map(|p| Op::Rest("GET", p)).collect()
}

/// PHP's idea of a flag in a query.
fn flag(q: &HashMap<String, String>, name: &str) -> bool {
    q.get(name)
        .is_some_and(|v| !matches!(v.to_ascii_lowercase().as_str(), "" | "0" | "false"))
}

/// The size asked for; `None`: these are no numbers.
fn wanted(q: &HashMap<String, String>, otherwise: i64) -> Option<Wanted> {
    let side = |name| {
        q.get(name)
            .map_or(Some(otherwise), |v| v.trim().parse().ok())
    };
    Some(Wanted {
        x: side("x")?,
        y: side("y")?,
        whole: flag(q, "a"),
        cover: q.get("mode").is_some_and(|m| m == "cover"),
    })
}

/// Nextcloud's id of a file, which a client may send as it got it, with the
/// instance's name behind (`00000326ocnca`).
fn file_id(raw: &str) -> Option<i64> {
    let digits = raw.find(|c: char| !c.is_ascii_digit()).unwrap_or(raw.len());
    raw[..digits].parse().ok()
}

fn of_file(file: FileDto) -> Source {
    Source {
        file: Some(file.id),
        hash: file.content_hash,
        mime: type_of(&file.mime_type, &file.name).to_owned(),
        size: file.size,
    }
}

/// The preview of the file with this Nextcloud id, for someone who may read
/// it.
pub async fn by_id(
    state: &Arc<AppState>,
    user: Uuid,
    id: i64,
    wanted: Wanted,
    fallback: bool,
    headers: &HeaderMap,
) -> Response {
    let file = async {
        let nc = state.nextcloud.as_ref()?;
        let id = nc.file_ids.get_oxicloud_id(id).await.ok()?;
        state
            .applications
            .file_retrieval_service
            .get_file_with_perms(&id, Subject::User(user))
            .await
            .ok()
    };
    match file.await {
        Some(file) => respond(state, &of_file(file), wanted, fallback, headers).await,
        None => nothing(StatusCode::NOT_FOUND),
    }
}

/// `/index.php/core/preview?fileId=…&x=…&y=…&a=…&mode=…&mimeFallback=…`
pub async fn preview(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    Query(q): Asked,
    headers: HeaderMap,
) -> Response {
    let id = q.get("fileId").and_then(|id| file_id(id));
    let (Some(id), Some(wanted)) = (id, wanted(&q, 32)) else {
        return nothing(StatusCode::BAD_REQUEST);
    };
    let fallback = flag(&q, "mimeFallback");
    by_id(&state, user.id, id, wanted, fallback, &headers).await
}

/// `/index.php/core/preview.png?file=/path&…`
async fn by_path(
    State(state): State<Arc<AppState>>,
    session: SharedNcSession,
    Query(q): Asked,
    headers: HeaderMap,
) -> Response {
    let (Some(file), Some(wanted)) = (q.get("file"), wanted(&q, 32)) else {
        return nothing(StatusCode::BAD_REQUEST);
    };
    let Some(id) = id_at(&state, &session, file).await else {
        return nothing(StatusCode::NOT_FOUND);
    };
    let fallback = flag(&q, "mimeFallback");
    by_id(&state, session.user.id, id, wanted, fallback, &headers).await
}

/// What the desktop client shows in the file manager.
async fn thumbnail(
    State(state): State<Arc<AppState>>,
    session: SharedNcSession,
    Path((x, y, file)): Path<(i64, i64, String)>,
    headers: HeaderMap,
) -> Response {
    if x < 1 || y < 1 {
        return nothing(StatusCode::BAD_REQUEST);
    }
    let Some(id) = id_at(&state, &session, &file).await else {
        return nothing(StatusCode::NOT_FOUND);
    };
    let wanted = Wanted::cut(x, y);
    by_id(&state, session.user.id, id, wanted, false, &headers).await
}

/// The Nextcloud id of what is at a path of the account, shares included.
async fn id_at(state: &Arc<AppState>, session: &SharedNcSession, path: &str) -> Option<i64> {
    const ID: &str = r#"<d:propfind xmlns:d="DAV:" xmlns:oc="http://owncloud.org/ns"><d:prop><oc:fileid/></d:prop></d:propfind>"#;
    let depth = [("depth", "0".to_owned())];
    let path = path.trim_matches('/');
    let answer =
        crate::inplace::files::own_dav(state, session, "PROPFIND", path, &depth, Body::from(ID))
            .await
            .ok()?;
    let answer = axum::body::to_bytes(answer.into_body(), 64 << 10)
        .await
        .ok()?;
    let answer = String::from_utf8_lossy(&answer);
    let (_, id) = answer.split_once("fileid>")?;
    file_id(id)
}

/// `/apps/files_versions/preview?file=/path&version=<time>`
async fn of_version(
    State(state): State<Arc<AppState>>,
    session: SharedNcSession,
    Query(q): Asked,
    headers: HeaderMap,
) -> Response {
    let (Some(file), Some(version), Some(wanted)) =
        (q.get("file"), q.get("version"), wanted(&q, 44))
    else {
        return nothing(StatusCode::BAD_REQUEST);
    };
    let source = async {
        let id = id_at(&state, &session, file).await?;
        let version = version.parse().ok()?;
        crate::inplace::dav::versions::for_preview(&state, session.user.id, id, version).await
    };
    match source.await {
        Some(source) => {
            let fallback = flag(&q, "mimeFallback");
            respond(&state, &source, wanted, fallback, &headers).await
        }
        None => nothing(StatusCode::NOT_FOUND),
    }
}

/// `/apps/files_trashbin/preview?fileId=…`
async fn of_trashed(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    Query(q): Asked,
    headers: HeaderMap,
) -> Response {
    let id = q.get("fileId").and_then(|id| file_id(id));
    let (Some(id), Some(wanted)) = (id, wanted(&q, 32)) else {
        return nothing(StatusCode::BAD_REQUEST);
    };
    let file = async {
        let nc = state.nextcloud.as_ref()?;
        let id = nc.file_ids.get_oxicloud_id(id).await.ok()?;
        let files = &state.applications.file_retrieval_service;
        let caller = Subject::User(user.id);
        let file = files
            .get_file_or_trashed_with_perms(&id, caller)
            .await
            .ok()?;
        // What is not in the trash is none of this address's business.
        files
            .get_file_with_perms(&id, caller)
            .await
            .is_err()
            .then_some(file)
    };
    match file.await {
        Some(file) => {
            let fallback = flag(&q, "mimeFallback");
            respond(&state, &of_file(file), wanted, fallback, &headers).await
        }
        None => nothing(StatusCode::NOT_FOUND),
    }
}

/// `/apps/files_sharing/publicpreview/<token>?file=/path&…`
async fn of_link(
    State(state): State<Arc<AppState>>,
    Path(token): Path<String>,
    Query(q): Asked,
    headers: HeaderMap,
) -> Response {
    let Some(wanted) = wanted(&q, 32) else {
        return nothing(StatusCode::BAD_REQUEST);
    };
    let path = q.get("file").map_or("", String::as_str);
    match linked(&state, &token, path, &headers).await {
        Ok(source) => {
            let fallback = flag(&q, "mimeFallback");
            respond(&state, &source, wanted, fallback, &headers).await
        }
        Err(status) => nothing(status),
    }
}

/// `/s/<token>/preview`: what a messenger shows of a link to a picture.
async fn of_linked_file(
    State(state): State<Arc<AppState>>,
    Path(token): Path<String>,
    headers: HeaderMap,
) -> Response {
    match linked(&state, &token, "", &headers).await {
        Ok(source) => respond(&state, &source, Wanted::LARGEST, false, &headers).await,
        Err(status) => nothing(status),
    }
}

/// The file a link shares, or the one at `path` below the folder it shares:
/// read on the link's own right to it.
async fn linked(
    state: &Arc<AppState>,
    token: &str,
    path: &str,
    headers: &HeaderMap,
) -> Result<Source, StatusCode> {
    const GONE: StatusCode = StatusCode::NOT_FOUND;
    let shares = state.applications.share_service.as_ref().ok_or(GONE)?;
    let unlocked = headers
        .get("cookie")
        .and_then(|c| c.to_str().ok())
        .and_then(|c| share_unlock_cookie::extract_from_cookie_header(c, token));
    let share = shares
        .get_shared_link_with_unlock(token, unlocked.as_deref())
        .await
        .map_err(|_| GONE)?;
    if share
        .max_downloads
        .is_some_and(|max| share.download_count >= u64::from(max))
    {
        return Err(GONE);
    }
    let files = &state.applications.file_retrieval_service;
    let id = if share.item_type == "file" {
        share.item_id
    } else {
        let path = path.trim_matches('/');
        if path.is_empty() {
            return Err(StatusCode::BAD_REQUEST);
        }
        if path.split('/').any(|s| matches!(s, "" | "." | "..")) {
            return Err(StatusCode::FORBIDDEN);
        }
        let folder = state
            .applications
            .folder_service
            .get_folder(&share.item_id)
            .await
            .map_err(|_| GONE)?;
        files
            .get_file_by_path(&format!("{}/{path}", folder.path), folder.drive_id)
            .await
            .map_err(|_| GONE)?
            .id
    };
    let link = Uuid::parse_str(&share.id).map_err(|_| GONE)?;
    files
        .get_file_with_perms(&id, Subject::Token(link))
        .await
        .map(of_file)
        .map_err(|_| GONE)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn asked(q: &[(&str, &str)]) -> HashMap<String, String> {
        q.iter().map(|(k, v)| ((*k).into(), (*v).into())).collect()
    }

    #[test]
    fn a_query_is_read_as_php_reads_it() {
        assert_eq!(wanted(&asked(&[]), 32), Some(Wanted::cut(32, 32)));
        let q = asked(&[("x", "64"), ("a", "true"), ("mode", "cover")]);
        let w = wanted(&q, 32).unwrap();
        assert_eq!((w.x, w.y, w.whole, w.cover), (64, 32, true, true));
        assert!(!wanted(&asked(&[("a", "0")]), 32).unwrap().whole);
        assert!(wanted(&asked(&[("x", "wide")]), 32).is_none());
    }

    #[test]
    fn an_id_may_carry_the_instances_name() {
        assert_eq!(file_id("00000326ocnca"), Some(326));
        assert_eq!(file_id("326</oc:fileid>"), Some(326));
        assert_eq!(file_id("ocnca"), None);
    }
}
