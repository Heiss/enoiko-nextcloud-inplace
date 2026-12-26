//! `/public.php/dav/files/{token}` (parts of large files: [`public_uploads`]) and `/public.php/webdav`: WebDAV for
//! whoever has a public link, as on Nextcloud
//! ([decision](../../inplace/docs/decisions/nc-resharing-and-link-uploads.md)).
//!
//! A request passes two gates. The link's own rights ([`link_rights`]) say
//! which methods it takes, here. Then upstream's Nextcloud WebDAV handler
//! runs it as the link's maker, jailed in the shared folder, and authorizes
//! the maker: a link never does more than its maker can at that moment, and
//! what is uploaded counts as theirs.
//!
//! The answer is written for a stranger. Of the properties only those in
//! [`SHOWN`] leave the server, of the headers those in [`HEADERS`], and of a
//! refusal only its status, since upstream's texts name the owner's folders.

use std::collections::HashSet;
use std::net::SocketAddr;
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::extract::{ConnectInfo, Path, Request, State};
use axum::http::request::Parts;
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::any;
use base64::Engine;
use uuid::Uuid;

use super::dav::archive;
use super::dav::xml::escape;
use super::link_rights::{self, CREATE, DELETE, READ, UPDATE};
use super::multistatus::map_responses;
use super::public_uploads;
use super::share_attributes;
use crate::application::dtos::folder_dto::FolderDto;
use crate::application::dtos::share_dto::ShareDto;
use crate::application::dtos::user_dto::CurrentCaller;
use crate::application::ports::file_ports::FileRetrievalUseCase;
use crate::application::ports::folder_ports::FolderUseCase;
use crate::application::ports::scope_ports::{Access, Scope, ScopeSet};
use crate::application::ports::share_ports::ShareUseCase;
use crate::application::services::share_service::ShareService;
use crate::common::di::AppState;
use crate::domain::entities::user::CallerKind;
use crate::domain::services::authorization::{Resource, Subject};
use crate::infrastructure::services::path_resolver_service::ResolvedResource;
use crate::infrastructure::services::share_unlock_cookie;
use crate::interfaces::api::handlers::dav_paths::decode_and_validate_path;
use crate::interfaces::middleware::rate_limit::RateLimiter;
use crate::interfaces::middleware::trusted_proxy::client_ip_from_parts;
use crate::interfaces::nextcloud::session::{NcSession, SharedNcSession};
use crate::interfaces::nextcloud::webdav_handler::{
    handle_nc_webdav_own, nc_href, nc_resolve_or_fallback, nc_to_internal_path,
};

const FILES: &str = "/public.php/dav/files";
const WEBDAV: &str = "/public.php/webdav";

pub fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/public.php/dav/files/{token}", any(files))
        .route("/public.php/dav/files/{token}/", any(files))
        .route("/public.php/dav/files/{token}/{*path}", any(files_below))
        .route("/public.php/dav/uploads/{token}/{*path}", any(uploads))
        .route("/public.php/webdav", any(webdav))
        .route("/public.php/webdav/", any(webdav))
        .route("/public.php/webdav/{*path}", any(webdav))
}

async fn files(
    State(state): State<Arc<AppState>>,
    Path(token): Path<String>,
    req: Request,
) -> Response {
    let base = format!("{FILES}/{}", urlencoding::encode(&token));
    answer(state, token, base, Door::Files, req).await
}

async fn uploads(
    State(state): State<Arc<AppState>>,
    Path((token, _)): Path<(String, String)>,
    req: Request,
) -> Response {
    let base = format!("{FILES}/{}", urlencoding::encode(&token));
    answer(state, token, base, Door::Uploads, req).await
}

async fn files_below(
    state: State<Arc<AppState>>,
    Path((token, _)): Path<(String, String)>,
    req: Request,
) -> Response {
    files(state, Path(token), req).await
}

/// The older address, where the token is the user name.
pub(crate) async fn webdav(State(state): State<Arc<AppState>>, req: Request) -> Response {
    let token = basic(req.headers()).map(|(user, _)| user);
    let token = token.unwrap_or_default();
    answer(state, token, WEBDAV.into(), Door::Webdav, req).await
}

/// The address a visitor came to.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Door {
    Files,
    /// The same for a token that is the user name.
    Webdav,
    /// Parts of a file, see [`public_uploads`].
    Uploads,
}

// ───────────────────────────── the visitor ─────────────────────────

/// Why a visitor gets nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum No {
    Unknown,
    Password,
    Slow(u64),
    Status(StatusCode),
}

impl From<StatusCode> for No {
    fn from(s: StatusCode) -> Self {
        Self::Status(s)
    }
}

pub(super) struct Link {
    pub share: ShareDto,
    pub id: Uuid,
    bits: i64,
    pub maker: Arc<CurrentCaller>,
}

impl Link {
    pub fn is_folder(&self) -> bool {
        self.share.item_type == "folder"
    }

    pub fn may(&self, bits: i64) -> bool {
        self.bits & bits == bits
    }

    /// Takes uploads and shows nothing.
    fn is_drop(&self) -> bool {
        !self.may(READ)
    }

    fn spent(&self) -> bool {
        self.share
            .max_downloads
            .is_some_and(|max| self.share.download_count >= u64::from(max))
    }
}

fn basic(headers: &HeaderMap) -> Option<(String, String)> {
    let value = headers.get(header::AUTHORIZATION)?.to_str().ok()?;
    let (scheme, coded) = value.split_once(' ')?;
    if !scheme.eq_ignore_ascii_case("basic") {
        return None;
    }
    let plain = base64::engine::general_purpose::STANDARD
        .decode(coded.trim())
        .ok()?;
    let (user, password) = std::str::from_utf8(&plain).ok()?.split_once(':')?;
    Some((user.to_owned(), password.to_owned()))
}

/// Passwords found right, by a digest that includes the stored hash, so that
/// a changed password is asked for at once.
static KNOWN: LazyLock<moka::sync::Cache<[u8; 32], ()>> = LazyLock::new(|| {
    moka::sync::Cache::builder()
        .max_capacity(10_000)
        .time_to_live(Duration::from_secs(300))
        .build()
});

/// Failed passwords per address, with the login's budget.
static TRIES: std::sync::OnceLock<RateLimiter> = std::sync::OnceLock::new();

async fn password_is_right(
    state: &AppState,
    shares: &ShareService,
    token: &str,
    stored: &str,
    given: &str,
    ip: &str,
) -> Result<bool, No> {
    let mut hasher = blake3::Hasher::new();
    for part in [token, stored, given] {
        hasher.update(&(part.len() as u64).to_le_bytes());
        hasher.update(part.as_bytes());
    }
    let digest = *hasher.finalize().as_bytes();
    if KNOWN.contains_key(&digest) {
        return Ok(true);
    }
    let limits = &state.core.config.auth.rate_limit;
    let tries = TRIES.get_or_init(|| {
        RateLimiter::new(limits.login_max_requests, limits.login_window_secs, 100_000)
    });
    if tries.check_and_increment(ip).is_err() {
        return Err(No::Slow(tries.retry_after()));
    }
    let right = shares
        .verify_shared_link_password(token, given)
        .await
        .is_ok();
    if right {
        KNOWN.insert(digest, ());
    }
    Ok(right)
}

/// The link `token` names, for a visitor who may open it.
async fn open(state: &Arc<AppState>, token: &str, parts: &Parts) -> Result<Link, No> {
    let shares = state
        .applications
        .share_service
        .as_ref()
        .ok_or(No::Unknown)?;
    let pool = state.db_pool.as_deref().ok_or(No::Unknown)?;
    let found: Option<(Uuid, Option<String>, Uuid, String, i32)> = sqlx::query_as(
        "SELECT s.id, s.password_hash, u.id, u.username, COALESCE(r.bits, $2)
           FROM storage.shares s
           JOIN auth.users u ON u.id = s.created_by
           LEFT JOIN inplace.nc_link_rights r ON r.share_id = s.id
          WHERE s.token = $1",
    )
    .bind(token)
    .bind(link_rights::READ_ONLY as i32)
    .fetch_optional(pool)
    .await
    .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    let Some((id, stored, maker, username, bits)) = found else {
        return Err(No::Unknown);
    };
    let unlocked = match stored {
        None => None,
        // The page at /s/{token} asked for the password already. Its cookie
        // counts only for scripts, which other sites cannot be here.
        Some(_) if from_script(&parts.headers) => parts
            .headers
            .get(header::COOKIE)
            .and_then(|c| c.to_str().ok())
            .and_then(|c| share_unlock_cookie::extract_from_cookie_header(c, token)),
        Some(_) => None,
    };
    let mut share = shares
        .get_shared_link_with_unlock(token, unlocked.as_deref())
        .await;
    if let (Err(_), Some(stored)) = (&share, &stored) {
        let Some((_, given)) = basic(&parts.headers) else {
            return Err(No::Password);
        };
        let ip = client_ip_from_parts(
            &parts.headers,
            parts
                .extensions
                .get::<ConnectInfo<SocketAddr>>()
                .map(|c| c.0),
            false,
        );
        if !password_is_right(state, shares, token, stored, &given, &ip).await? {
            return Err(No::Password);
        }
        let pass = shares
            .issue_unlock_jwt(token)
            .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
        share = shares.get_shared_link_with_unlock(token, Some(&pass)).await;
    }
    // Expired, or gone meanwhile.
    let share = share.map_err(|_| No::Unknown)?;
    // Whoever may no longer sign in no longer hands anything out.
    let flags = match state.auth_service.as_ref() {
        Some(a) => a
            .auth_application_service
            .get_user_flags(maker)
            .await
            .map_err(|_| No::Unknown)?,
        None => return Err(No::Unknown),
    };
    if !flags.active {
        return Err(No::Unknown);
    }
    Ok(Link {
        share,
        id,
        bits: bits.into(),
        maker: Arc::new(CurrentCaller {
            id: maker,
            username: username.into(),
            email: "".into(),
            kind: CallerKind::from_flags(&flags),
            dpop_jkt: None,
            token: Default::default(),
            scopes: ScopeSet::empty().with(Scope::Files, Access::ReadWrite),
        }),
    })
}

fn from_script(headers: &HeaderMap) -> bool {
    headers
        .get("x-requested-with")
        .is_some_and(|v| v.as_bytes().eq_ignore_ascii_case(b"XMLHttpRequest"))
}

// ───────────────────────────── a request ───────────────────────────

/// Headers of an answer that go to the visitor.
const HEADERS: [&str; 14] = [
    "accept-ranges",
    "allow",
    "content-disposition",
    "content-length",
    "content-range",
    "content-type",
    "dav",
    "etag",
    "last-modified",
    "oc-etag",
    "oc-fileid",
    "retry-after",
    "www-authenticate",
    "x-oc-mtime",
];

pub(super) fn plain(status: StatusCode) -> Response {
    status.into_response()
}

async fn answer(
    state: Arc<AppState>,
    token: String,
    base: String,
    door: Door,
    req: Request,
) -> Response {
    let by_name = door == Door::Webdav;
    let (parts, body) = req.into_parts();
    let method = parts.method.clone();
    let link = match open(&state, &token, &parts).await {
        Ok(link) => link,
        Err(no) => return refuse(no, &parts.headers, by_name),
    };
    let r = match serve(&state, &link, &base, door, &parts, body).await {
        Ok(r) => r,
        Err(no) => {
            if no == No::Status(StatusCode::FORBIDDEN) {
                tracing::info!(
                    target: "audit",
                    event = "nc_link.rejected",
                    reason = "not_allowed",
                    share_id = %link.id,
                    maker_id = %link.maker.id,
                    method = %method,
                    bits = link.bits,
                    "👮🏻‍♂️ public link refused what it does not allow",
                );
            }
            refuse(no, &parts.headers, by_name)
        }
    };
    for_visitors(r, link.is_drop())
}

fn refuse(no: No, headers: &HeaderMap, by_name: bool) -> Response {
    match no {
        No::Unknown if by_name => sign_in(headers),
        No::Unknown => plain(StatusCode::NOT_FOUND),
        No::Password => sign_in(headers),
        No::Slow(after) => crate::interfaces::middleware::rate_limit::too_many_requests(after),
        No::Status(s) => plain(s),
    }
}

/// A script gets a scheme no browser knows, so that none opens its own
/// password window; Nextcloud does the same.
fn sign_in(headers: &HeaderMap) -> Response {
    let mut r = plain(StatusCode::UNAUTHORIZED);
    r.headers_mut().insert(
        header::WWW_AUTHENTICATE,
        HeaderValue::from_static(if from_script(headers) {
            "DummyBasic realm=\"Nextcloud\""
        } else {
            "Basic realm=\"Nextcloud\", charset=\"UTF-8\""
        }),
    );
    r
}

/// Leave out what is not a visitor's business.
fn for_visitors(r: Response, is_drop: bool) -> Response {
    let (mut parts, body) = r.into_parts();
    let failed = parts.status.is_client_error() || parts.status.is_server_error();
    let mut kept = HeaderMap::new();
    for name in HEADERS {
        let about_body = name.starts_with("content-") && failed;
        // What became of an upload is the owner's to see.
        let about_file = is_drop && matches!(name, "oc-fileid" | "x-oc-mtime");
        if !about_body
            && !about_file
            && let Some(v) = parts.headers.get(name)
        {
            kept.insert(name, v.clone());
        }
    }
    parts.headers = kept;
    Response::from_parts(parts, if failed { Body::empty() } else { body })
}

/// The shared folder and, for a link to a file, the file's name in it. Asks
/// for no permission; the handler does.
async fn jail(state: &AppState, link: &Link) -> Result<(FolderDto, Option<String>), No> {
    let folders = &state.applications.folder_service;
    if link.is_folder() {
        let folder = folders.get_folder(&link.share.item_id).await;
        return Ok((folder.map_err(|_| No::Unknown)?, None));
    }
    let file = state
        .applications
        .file_retrieval_service
        .get_file_with_perms(&link.share.item_id, Subject::User(link.maker.id))
        .await
        .map_err(|_| No::Unknown)?;
    let parent = file.folder_id.as_deref().ok_or(No::Unknown)?;
    let folder = folders.get_folder(parent).await.map_err(|_| No::Unknown)?;
    Ok((folder, Some(file.name)))
}

/// The path below the link's address, decoded.
pub(super) fn below(path: &str, base: &str) -> Result<String, No> {
    let rest = path.strip_prefix(base).ok_or(StatusCode::NOT_FOUND)?;
    if !rest.is_empty() && !rest.starts_with('/') {
        return Err(StatusCode::NOT_FOUND.into());
    }
    let rest = decode_and_validate_path(rest).map_err(|_| StatusCode::NOT_FOUND)?;
    let segments: Vec<&str> = rest.split('/').filter(|s| !s.is_empty()).collect();
    if segments.iter().any(|s| matches!(*s, "." | "..")) {
        return Err(StatusCode::FORBIDDEN.into());
    }
    Ok(segments.join("/"))
}

/// Where a `Destination` is below the link; nowhere else is allowed.
pub(super) fn destination(headers: &HeaderMap, base: &str) -> Result<String, No> {
    let to = headers
        .get("destination")
        .and_then(|v| v.to_str().ok())
        .ok_or(StatusCode::BAD_REQUEST)?;
    let path = match to.split_once("://") {
        Some((_, rest)) => rest.find('/').map_or("/", |at| &rest[at..]),
        None => to,
    };
    let base = format!("{}{base}", crate::common::config::server_base_path());
    let to = below(path, &base).map_err(|_| StatusCode::FORBIDDEN)?;
    if to.is_empty() {
        return Err(StatusCode::FORBIDDEN.into());
    }
    Ok(to)
}

/// One link's folder, as its maker.
pub(super) struct Jail<'a> {
    pub state: &'a Arc<AppState>,
    pub session: SharedNcSession,
    root: Arc<FolderDto>,
    /// How upstream's answers address it.
    pub name: &'a str,
}

impl Jail<'_> {
    async fn at(&self, path: &str) -> Result<Option<ResolvedResource>, No> {
        let inner = nc_to_internal_path(&self.root, path).map_err(|_| StatusCode::BAD_REQUEST)?;
        Ok(nc_resolve_or_fallback(self.state, &inner, self.root.drive_id).await)
    }

    async fn run(
        &self,
        method: Method,
        headers: HeaderMap,
        body: Body,
        path: &str,
    ) -> Result<Response, No> {
        let mut req = Request::builder()
            .method(method)
            .uri(nc_href(self.name, path))
            .body(body)
            .map_err(|_| StatusCode::BAD_REQUEST)?;
        *req.headers_mut() = headers;
        Box::pin(handle_nc_webdav_own(
            self.state.clone(),
            req,
            self.session.clone(),
            path.to_owned(),
        ))
        .await
        .map_err(|e| No::Status(e.status_code))
    }

    /// The folder `path` as a ZIP file, or some of what is in it.
    async fn pack(&self, path: &str, names: Vec<String>) -> Result<Option<Response>, No> {
        let (state, session, token) = (
            self.state.clone(),
            self.session.clone(),
            self.name.to_owned(),
        );
        let ask: archive::Ask = Arc::new(move |method, path| {
            let (state, session) = (state.clone(), session.clone());
            let req = Request::builder()
                .method(method)
                .uri(nc_href(&token, &path))
                .header("depth", "1")
                .body(Body::empty());
            Box::pin(async move {
                let req = req.map_err(|_| StatusCode::BAD_REQUEST)?;
                handle_nc_webdav_own(state, req, session, path)
                    .await
                    .map_err(|e| e.status_code)
            })
        });
        let title = path.is_empty().then_some(self.root.name.as_str());
        archive::pack(ask, path, names, title)
            .await
            .map_err(No::Status)
    }

    /// Where the link lets a file be written that a visitor calls `path`.
    pub(super) async fn place(
        &self,
        link: &Link,
        headers: &HeaderMap,
        path: &str,
    ) -> Result<Place, No> {
        if link.is_drop() {
            let path = dropped(headers, path)?;
            if let Some((dir, _)) = path.rsplit_once('/') {
                self.folder(dir).await?;
            }
            let (path, writing) = free_name(self, &path).await?;
            return Ok(Place {
                path,
                replaces: false,
                _writing: Some(writing),
            });
        }
        let forbidden = || No::Status(StatusCode::FORBIDDEN);
        let replaces = self.at(path).await?.is_some();
        if replaces && !link.may(UPDATE) || !replaces && !link.may(CREATE) {
            return Err(forbidden());
        }
        let writing = if replaces {
            None
        } else {
            let key = self.root.path.clone() + "/" + path;
            Some(Writing::begin(self.root.drive_id, key).ok_or_else(forbidden)?)
        };
        Ok(Place {
            path: path.to_owned(),
            replaces,
            _writing: writing,
        })
    }

    /// The folder `path`, made with those above it where it is missing.
    async fn folder(&self, path: &str) -> Result<(), No> {
        let mut at = String::new();
        for name in path.split('/').filter(|s| !s.is_empty()) {
            if !at.is_empty() {
                at.push('/');
            }
            at.push_str(name);
            match self.at(&at).await? {
                Some(ResolvedResource::Folder(_)) => {}
                Some(ResolvedResource::File(_)) => return Err(StatusCode::CONFLICT.into()),
                None => {
                    let method = Method::from_bytes(b"MKCOL").expect("a method");
                    let made = self.run(method, HeaderMap::new(), Body::empty(), &at).await;
                    // Someone else's upload may have made it meanwhile.
                    if !matches!(&made, Ok(r) if r.status().is_success())
                        && !matches!(self.at(&at).await?, Some(ResolvedResource::Folder(_)))
                    {
                        return Err(made.err().unwrap_or(No::Status(StatusCode::CONFLICT)));
                    }
                }
            }
        }
        Ok(())
    }
}

/// A name an upload may use, for as long as this lives.
pub(super) struct Place {
    pub path: String,
    pub replaces: bool,
    _writing: Option<Writing>,
}

/// Names that uploads through links are writing right now. Who may not
/// change files must not replace one that appears while they upload.
static WRITING: LazyLock<Mutex<HashSet<(Uuid, String)>>> = LazyLock::new(Mutex::default);

struct Writing(Option<(Uuid, String)>);

impl Writing {
    fn begin(drive: Uuid, path: String) -> Option<Self> {
        let key = (drive, path);
        let mut all = WRITING.lock().unwrap_or_else(|e| e.into_inner());
        // `then`, not `then_some`: a guard made for a refusal would be dropped
        // here, wait for the lock held above and free the other's name.
        all.insert(key.clone()).then(|| Self(Some(key)))
    }
}

impl Drop for Writing {
    fn drop(&mut self) {
        if let Some(key) = self.0.take() {
            WRITING
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&key);
        }
    }
}

/// `name (2).ext`, Nextcloud's way out of a name that is taken.
fn numbered(path: &str, n: u32) -> String {
    let (dir, name) = path.rsplit_once('/').map_or(("", path), |(d, n)| (d, n));
    let name = match name.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() => format!("{stem} ({n}).{ext}"),
        _ => format!("{name} ({n})"),
    };
    if dir.is_empty() {
        name
    } else {
        format!("{dir}/{name}")
    }
}

/// The folder for the uploads of whoever says who they are.
fn nickname(headers: &HeaderMap) -> Result<Option<String>, No> {
    let Some(raw) = headers.get("x-nc-nickname") else {
        return Ok(None);
    };
    let name = raw
        .to_str()
        .ok()
        .and_then(|s| urlencoding::decode(s).ok())
        .ok_or(StatusCode::BAD_REQUEST)?;
    let name = name.trim();
    if name.is_empty() {
        return Ok(None);
    }
    let unusable = name.starts_with('.')
        || name.len() > 200
        || name
            .chars()
            .any(|c| c.is_control() || matches!(c, '/' | '\\'));
    if unusable {
        return Err(StatusCode::BAD_REQUEST.into());
    }
    Ok(Some(name.to_owned()))
}

async fn serve(
    state: &Arc<AppState>,
    link: &Link,
    base: &str,
    door: Door,
    parts: &Parts,
    body: Body,
) -> Result<Response, No> {
    let (root, file) = jail(state, link).await?;
    let root = Arc::new(root);
    let jail = Jail {
        state,
        session: SharedNcSession::from_arc(Arc::new(NcSession {
            user: link.maker.clone(),
            raw_username: link.share.token.clone(),
            chroot: Some(root.clone()),
        })),
        root,
        name: &link.share.token,
    };
    if door == Door::Uploads {
        return public_uploads::serve(&jail, link, base, parts, body).await;
    }
    let path = below(parts.uri.path(), base)?;
    if parts.method == Method::OPTIONS {
        return Ok(options(link));
    }
    if link.is_drop() {
        return drop_in(&jail, link, parts, body, &path).await;
    }
    let (inner, at_root) = match &file {
        Some(name) if path.is_empty() => (name.clone(), false),
        Some(_) => return Err(StatusCode::NOT_FOUND.into()),
        None => (path.clone(), path.is_empty()),
    };
    let forbidden = || No::Status(StatusCode::FORBIDDEN);
    let mut headers = inner_headers(&parts.headers);
    let method = parts.method.clone();
    match method.as_str() {
        "PROPFIND" => {
            let asked = axum::body::to_bytes(body, 1 << 20)
                .await
                .map_err(|_| StatusCode::BAD_REQUEST)?;
            let extra = link_props(jail.state, link, &asked).await;
            let r = jail.run(method, headers, Body::from(asked), &inner).await?;
            let bits = link.bits;
            let base = format!("{}{base}", crate::common::config::server_base_path());
            let from = nc_href(jail.name, "");
            let is_file = file.is_some();
            return Ok(map_responses(r, move |b| {
                shown(b, from.trim_end_matches('/'), &base, is_file, bits, &extra)
            }));
        }
        "GET"
            if let Some(names) =
                archive::wanted(&parts.uri, &parts.headers).filter(|_| file.is_none()) =>
        {
            if link.spent() {
                return Err(forbidden());
            }
            return match jail.pack(&inner, names).await? {
                Some(zip) => Ok(zip),
                None => read(&jail, link, method, headers, &inner).await,
            };
        }
        "GET" | "HEAD" => return read(&jail, link, method, headers, &inner).await,
        "PUT" => {
            if at_root {
                return Err(forbidden());
            }
            let place = jail.place(link, &parts.headers, &inner).await?;
            if !place.replaces && !link.may(UPDATE) {
                headers.insert(header::IF_NONE_MATCH, HeaderValue::from_static("*"));
            }
            return jail.run(method, headers, body, &inner).await;
        }
        "MKCOL" if file.is_none() && !at_root => {
            if !link.may(CREATE) {
                return Err(forbidden());
            }
        }
        "MKCOL" => return Err(StatusCode::METHOD_NOT_ALLOWED.into()),
        "DELETE" => {
            if at_root || file.is_some() || !link.may(DELETE) {
                return Err(forbidden());
            }
        }
        "MOVE" | "COPY" => {
            if at_root || file.is_some() {
                return Err(forbidden());
            }
            let to = destination(&parts.headers, base)?;
            let dir = |p: &str| p.rsplit_once('/').map_or(String::new(), |(d, _)| d.into());
            let needed = match method.as_str() {
                "COPY" => CREATE,
                // Out of a folder is gone from there.
                _ if dir(&inner) != dir(&to) => CREATE | DELETE,
                _ => CREATE | UPDATE,
            };
            if !link.may(needed) {
                return Err(forbidden());
            }
            if jail.at(&to).await?.is_some()
                && !link.may(DELETE)
                && headers.get("overwrite").is_none_or(|v| v != "F")
            {
                return Err(forbidden());
            }
            let to = nc_href(jail.name, &to);
            headers.insert(
                "destination",
                HeaderValue::from_str(&to).map_err(|_| StatusCode::BAD_REQUEST)?,
            );
        }
        // A visitor may set the modification time, as on Nextcloud, where a
        // server that mounted the link carries its user's `lastmodified`
        // here; nothing else of the owner's (favorites, tags) is theirs.
        "PROPPATCH" => {
            let bytes = axum::body::to_bytes(body, 64 * 1024)
                .await
                .map_err(|_| StatusCode::PAYLOAD_TOO_LARGE)?;
            let changes = crate::inplace::federation::mount_props::changes(&bytes);
            let only_mtime = !changes.is_empty()
                && changes
                    .iter()
                    .all(|(set, ns, name, _)| *set && ns == "DAV:" && name == "lastmodified");
            if !only_mtime || !link.may(UPDATE) {
                return Err(forbidden());
            }
            let r = jail.run(method, headers, Body::from(bytes), &inner).await?;
            // The answer is about the one item asked for, at the link's
            // address: never the owner's path.
            let href = match (&file, path.as_str()) {
                (None, p) if !p.is_empty() => format!(
                    "{}{base}/{}",
                    crate::common::config::server_base_path(),
                    super::dav::delegate::encode_path(p)
                ),
                _ => format!("{}{base}", crate::common::config::server_base_path()),
            };
            return Ok(map_responses(r, move |b| {
                let Ok(text) = String::from_utf8(b) else {
                    return Vec::new();
                };
                crate::inplace::federation::mount_props::with_href(&text, |_| href.clone())
                    .into_bytes()
            }));
        }
        _ => return Err(StatusCode::NOT_IMPLEMENTED.into()),
    }
    jail.run(method, headers, body, &inner).await
}

/// The request's headers that mean something to the handler; not who sent it.
pub(super) fn inner_headers(headers: &HeaderMap) -> HeaderMap {
    let mut out = headers.clone();
    for name in [
        "authorization",
        "cookie",
        "destination",
        // Locks are not for visitors; neither are the owner's.
        "if",
        "x-nc-nickname",
    ] {
        out.remove(name);
    }
    out
}

fn options(link: &Link) -> Response {
    let allow = if link.is_drop() {
        "OPTIONS, PUT, MKCOL"
    } else {
        "OPTIONS, GET, HEAD, PROPFIND, PUT, MKCOL, DELETE, MOVE, COPY"
    };
    [("allow", allow), ("dav", "1, 3"), ("ms-author-via", "DAV")].into_response()
}

/// Content counts against the link's download limit, a whole file at a time,
/// as in the pages of Enoiko.
async fn read(
    jail: &Jail<'_>,
    link: &Link,
    method: Method,
    headers: HeaderMap,
    path: &str,
) -> Result<Response, No> {
    let is_get = method == Method::GET;
    let id = match jail.at(path).await? {
        Some(ResolvedResource::File(f)) => Uuid::parse_str(&f.id).ok(),
        _ => None,
    };
    if is_get && id.is_some() && link.spent() {
        return Err(StatusCode::FORBIDDEN.into());
    }
    let r = jail.run(method, headers, Body::empty(), path).await?;
    if is_get
        && r.status() == StatusCode::OK
        && let Some(id) = id
        && let Some(shares) = jail.state.applications.share_service.as_ref()
    {
        shares
            .register_download(Resource::File(id), &[], Subject::Token(link.id), None)
            .await
            .map_err(|_| StatusCode::FORBIDDEN)?;
    }
    Ok(r)
}

/// A link that only takes uploads. Nothing there is ever replaced, and an
/// answer does not say whether a name was taken.
async fn drop_in(
    jail: &Jail<'_>,
    link: &Link,
    parts: &Parts,
    body: Body,
    path: &str,
) -> Result<Response, No> {
    match parts.method.as_str() {
        "MKCOL" => {
            jail.folder(&dropped(&parts.headers, path)?).await?;
            Ok(plain(StatusCode::CREATED))
        }
        "PUT" if path.is_empty() => Err(StatusCode::FORBIDDEN.into()),
        "PUT" => {
            let place = jail.place(link, &parts.headers, path).await?;
            let mut headers = inner_headers(&parts.headers);
            headers.remove(header::IF_MATCH);
            headers.insert(header::IF_NONE_MATCH, HeaderValue::from_static("*"));
            jail.run(Method::PUT, headers, body, &place.path).await
        }
        _ => Err(StatusCode::METHOD_NOT_ALLOWED.into()),
    }
}

/// Where an upload to `path` goes: into the folder of whoever says a name.
fn dropped(headers: &HeaderMap, path: &str) -> Result<String, No> {
    Ok(match nickname(headers)? {
        Some(who) if path.is_empty() => who,
        Some(who) => format!("{who}/{path}"),
        None => path.to_owned(),
    })
}

/// `path`, or the first number behind it that nobody has or is writing.
async fn free_name(jail: &Jail<'_>, path: &str) -> Result<(String, Writing), No> {
    for n in 1..10_000 {
        let name = if n == 1 {
            path.to_owned()
        } else {
            numbered(path, n)
        };
        let key = jail.root.path.clone() + "/" + &name;
        if let Some(writing) = Writing::begin(jail.root.drive_id, key)
            && jail.at(&name).await?.is_none()
        {
            return Ok((name, writing));
        }
    }
    Err(StatusCode::CONFLICT.into())
}

// ───────────────────────────── the answer ──────────────────────────

/// The properties a visitor sees, with their values as upstream wrote them.
const SHOWN: [&str; 11] = [
    "d:displayname",
    "d:getcontenttype",
    "d:getcontentlength",
    "d:getlastmodified",
    "d:getetag",
    "d:creationdate",
    "oc:fileid",
    "oc:id",
    "oc:size",
    "nc:has-preview",
    "nc:is-encrypted",
];

fn between<'a>(text: &'a str, open: &str, close: &str) -> Option<&'a str> {
    let start = text.find(open)? + open.len();
    let len = text[start..].find(close)?;
    Some(&text[start..start + len])
}

/// What the link says about downloading, for every item below it, where
/// the PROPFIND asks for it: `nc:share-attributes` (`[]` without a list)
/// and `nc:hide-download`, as on Nextcloud. Not part of an `allprop`.
async fn link_props(state: &AppState, link: &Link, asked: &[u8]) -> String {
    let asked = String::from_utf8_lossy(asked);
    let wants = |name: &str| asked.contains(&format!(":{name}"));
    let (attributes, hide) = (wants("share-attributes"), wants("hide-download"));
    if !attributes && !hide {
        return String::new();
    }
    let says = share_attributes::of_link(state.authorization.pool(), link.id).await;
    let mut out = String::new();
    if attributes {
        out.push_str(&format!(
            "<nc:share-attributes>{}</nc:share-attributes>",
            escape(&share_attributes::to_text(&says.attributes))
        ));
    }
    if hide {
        out.push_str(&format!(
            "<nc:hide-download>{}</nc:hide-download>",
            says.hidden
        ));
    }
    out
}

/// One `<d:response>` of upstream's, written anew at the link's address.
fn shown(block: Vec<u8>, from: &str, base: &str, is_file: bool, bits: i64, extra: &str) -> Vec<u8> {
    let Ok(text) = std::str::from_utf8(&block) else {
        return Vec::new();
    };
    let Some(rest) = between(text, "<d:href>", "</d:href>").and_then(|h| h.strip_prefix(from))
    else {
        return Vec::new();
    };
    // A shared file is the link itself; its name is a property.
    let rest = if is_file { "" } else { rest };
    // Properties somebody set come in a propstat of their own.
    let props = between(text, "<d:propstat>", "</d:propstat>").unwrap_or("");
    let is_folder = props.contains("<d:collection");
    let mut out = format!("<d:response><d:href>{base}{rest}</d:href><d:propstat><d:prop>");
    out.push_str(if is_folder {
        "<d:resourcetype><d:collection/></d:resourcetype>"
    } else {
        "<d:resourcetype/>"
    });
    for name in SHOWN {
        let close = format!("</{name}>");
        if let Some(v) = between(props, &format!("<{name}>"), &close) {
            out.push_str(&format!("<{name}>{v}{close}"));
        }
    }
    out.push_str(extra);
    out.push_str(&format!(
        "<oc:permissions>{}</oc:permissions></d:prop><d:status>HTTP/1.1 200 OK</d:status>\
         </d:propstat></d:response>",
        link_rights::letters(bits, is_folder)
    ));
    out.into_bytes()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_path_stays_below_its_link() {
        let base = "/public.php/dav/files/tok";
        assert_eq!(below("/public.php/dav/files/tok", base).unwrap(), "");
        assert_eq!(
            below("/public.php/dav/files/tok//a%20b/c/", base).unwrap(),
            "a b/c"
        );
        for path in [
            "/public.php/dav/files/token/x",
            "/public.php/dav/files/tok/../x",
            "/public.php/dav/files/tok/%2e%2e/x",
            "/public.php/dav/files/tok/..%2fx",
        ] {
            assert!(below(path, base).is_err(), "{path}");
        }
    }

    #[test]
    fn a_destination_is_below_the_same_link() {
        let base = "/public.php/dav/files/tok";
        let to = |d: &str| {
            let mut h = HeaderMap::new();
            h.insert("destination", d.parse().unwrap());
            destination(&h, base)
        };
        assert_eq!(
            to("https://h.example/public.php/dav/files/tok/a%20b").unwrap(),
            "a b"
        );
        assert_eq!(to("/public.php/dav/files/tok/a").unwrap(), "a");
        for d in [
            "/remote.php/dav/files/alice/a",
            "/public.php/dav/files/other/a",
            "/public.php/dav/files/tok/",
            "/public.php/dav/files/tok/../other/a",
            "https://h.example",
        ] {
            assert_eq!(to(d), Err(No::Status(StatusCode::FORBIDDEN)), "{d}");
        }
    }

    #[test]
    fn a_taken_name_gets_a_number() {
        assert_eq!(numbered("a/b.txt", 2), "a/b (2).txt");
        assert_eq!(numbered("b.tar.gz", 3), "b.tar (3).gz");
        assert_eq!(numbered("README", 2), "README (2)");
        assert_eq!(numbered(".env", 2), ".env (2)");
    }

    // Two uploads of one name at once: the second must not take the first's.
    #[test]
    fn a_name_is_written_once_at_a_time() {
        let drive = Uuid::new_v4();
        let first = Writing::begin(drive, "x".into());
        assert!(first.is_some());
        assert!(Writing::begin(drive, "x".into()).is_none());
        assert!(Writing::begin(drive, "y".into()).is_some());
        drop(first);
        assert!(Writing::begin(drive, "x".into()).is_some());
    }

    #[test]
    fn a_nickname_is_one_folder() {
        let of = |n: &str| {
            let mut h = HeaderMap::new();
            h.insert("x-nc-nickname", n.parse().unwrap());
            nickname(&h)
        };
        assert_eq!(of("J%C3%B6rg").unwrap().as_deref(), Some("Jörg"));
        assert_eq!(of("%20").unwrap(), None);
        for n in ["a/b", "a%2Fb", "..", ".htaccess", "a%5Cb", "a%0Ab"] {
            assert!(of(n).is_err(), "{n}");
        }
    }

    // What the owner's client sees must not reach a stranger: whose it is,
    // their tags and notes, properties somebody set, the account's address.
    #[test]
    fn only_harmless_properties_are_shown() {
        let block = "<d:response><d:href>/remote.php/dav/files/tok/a.txt</d:href><d:propstat>\
            <d:prop><d:resourcetype/><d:getetag>&quot;e&quot;</d:getetag>\
            <oc:permissions>RGDNVW</oc:permissions><oc:owner-id>alice</oc:owner-id>\
            <oc:owner-display-name>Alice</oc:owner-display-name></d:prop></d:propstat>\
            <d:propstat><d:prop><X:secret xmlns:X=\"u\">s</X:secret></d:prop></d:propstat>\
            </d:response>";
        let out = shown(
            block.into(),
            "/remote.php/dav/files/tok",
            "/public.php/dav/files/tok",
            false,
            17,
            "",
        );
        assert_eq!(
            String::from_utf8(out).unwrap(),
            "<d:response><d:href>/public.php/dav/files/tok/a.txt</d:href><d:propstat><d:prop>\
             <d:resourcetype/><d:getetag>&quot;e&quot;</d:getetag>\
             <oc:permissions>RG</oc:permissions></d:prop><d:status>HTTP/1.1 200 OK</d:status>\
             </d:propstat></d:response>"
        );
    }
}
