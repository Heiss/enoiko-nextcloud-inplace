//! Nextcloud Photos over DAV: `/remote.php/dav/photos/<uid>/…`.
//!
//! An album is a named list of files. The files stay where they are, and
//! deleting a photo from an album leaves the file alone.
//!
//! | request | meaning |
//! |---|---|
//! | `PROPFIND albums/` | the caller's albums |
//! | `PROPFIND albums/<name>/` | an album's files, named `<fileid>-<name>` |
//! | `MKCOL`, `MOVE`, `DELETE albums/<name>` | create, rename, delete |
//! | `PROPPATCH albums/<name>` `nc:location` | where it was |
//! | `PUT albums/<name>/<file>` | upload into it, see [`super::album_upload`] |
//! | `COPY files/<uid>/…` to `albums/<name>/…` | add a file |
//! | `GET`, `PROPPATCH oc:favorite`, `DELETE albums/<name>/<item>` | one photo |
//!
//! | `PROPPATCH albums/<name>` `nc:collaborators` | share it |
//!
//! `sharedalbums/<name> (<owner>)/` is an album someone else shared with the
//! caller. Its photos work the same; `DELETE` leaves it. `places/` is in
//! [`super::places`].
//!
//! `/remote.php/dav/photospublic/<token>/` is an album for whoever has its
//! public link, without an account, and read-only. [`super::album_page`]
//! shows it in a browser.
//!
//! Who sees what is decided in [`super::albums`].
//! Decision: `inplace/docs/decisions/nc-photo-albums.md`.

use std::sync::Arc;

use axum::{
    body::Body,
    extract::{Path, Query, Request, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use sqlx::PgPool;
use uuid::Uuid;

use super::album_upload;
use super::albums::{Album, Albums, Collaborator, GROUP, Photo, USER, VISITOR, Via, Wanted};
use super::collection;
use super::photo_props;
use super::places;
use super::xml::{self, DAV, NC, OC, Value, qn};
use crate::application::adapters::webdav_adapter::{PropFindType, QualifiedName};
use crate::application::ports::folder_ports::FolderUseCase;
use crate::application::ports::scope_ports::{Access, Scope, ScopeSet};
use crate::application::services::scope_policy::Denial;
use crate::common::di::AppState;
use crate::domain::entities::presented_token::PresentedToken;
use crate::domain::entities::user::{CallerKind, UserRole};
use crate::inplace::photos::facts::is_dated;
use crate::interfaces::errors::AppError;
use crate::interfaces::middleware::auth::{AuthUser, CurrentCaller};
use crate::interfaces::nextcloud::preview_handler;
use crate::interfaces::nextcloud::session::{NcSession, SharedNcSession};
use crate::interfaces::nextcloud::webdav_handler::{
    handle_nc_webdav_own, nc_resolve_or_fallback, nc_to_internal_path,
};

const PREFIX: &str = "/remote.php/dav/photos/";
const PUBLIC: &str = "/remote.php/dav/photospublic/";

fn no_album() -> AppError {
    AppError::not_found("album not found")
}

// ─── DAV ─────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Place {
    /// `albums/`: the caller's.
    Own,
    /// `sharedalbums/`: other people's.
    Shared,
}

impl Place {
    fn segment(self) -> &'static str {
        match self {
            Self::Own => "albums",
            Self::Shared => "sharedalbums",
        }
    }

    fn of(segment: &str) -> Option<Self> {
        [Self::Own, Self::Shared]
            .into_iter()
            .find(|p| p.segment() == segment)
    }

    async fn list(self, albums: &Albums<'_>) -> Result<Vec<Album>, AppError> {
        match self {
            Self::Own => albums.list().await,
            Self::Shared => albums.shared().await,
        }
    }

    async fn find(self, albums: &Albums<'_>, name: &str) -> Result<Album, AppError> {
        match self {
            Self::Own => albums.find(name).await?,
            Self::Shared => albums.find_shared(name).await?,
        }
        .ok_or_else(no_album)
    }
}

/// Whose view of the albums an answer describes, which decides its
/// addresses.
#[derive(Clone, Copy)]
pub(super) enum View<'a> {
    /// The account with this uid.
    Account(&'a str),
    /// Whoever has the public link with this token.
    Link(&'a str),
}

impl View<'_> {
    fn album(self, album: &Album) -> String {
        match self {
            Self::Account(uid) => {
                let place = match album.via {
                    Via::Own => Place::Own,
                    Via::User | Via::Group | Via::Link => Place::Shared,
                };
                href(uid, &[place.segment(), &album.title()])
            }
            Self::Link(token) => format!("{}{PUBLIC}{}", super::base(), super::seg(token)),
        }
    }

    pub(super) fn photo(self, album: &Album, photo: &Photo) -> String {
        format!("{}/{}", self.album(album), super::seg(&photo.segment()))
    }
}

/// What a path names, below `/remote.php/dav/photos/<uid>/`.
#[derive(Debug, PartialEq, Eq)]
enum Target {
    Home,
    Albums(Place),
    /// `places/` and below: a place, a photo.
    Places(Vec<String>),
    Album(Place, String),
    Item(Place, String, String),
    /// Nothing can be there.
    Nowhere,
}

fn target(rest: &[String]) -> Target {
    let [first, below @ ..] = rest else {
        return Target::Home;
    };
    match (Place::of(first), below) {
        (Some(place), []) => Target::Albums(place),
        (Some(place), [album]) => Target::Album(place, album.clone()),
        (Some(place), [album, item]) => Target::Item(place, album.clone(), item.clone()),
        (None, below) if first == "places" && below.len() <= 2 => Target::Places(below.to_vec()),
        _ => Target::Nowhere,
    }
}

/// The place in the caller's photos that a `Destination` header names. None
/// when it leads elsewhere.
fn destination(headers: &HeaderMap, session: &NcSession) -> Option<Target> {
    let raw = headers.get("destination")?.to_str().ok()?;
    // Only the path counts, as for transfers between files.
    let path = match raw.split_once("://") {
        Some((_, rest)) => &rest[rest.find('/')?..],
        None => raw,
    };
    let below = path.strip_prefix(super::base())?.strip_prefix(PREFIX)?;
    let segs = below
        .split('/')
        .filter(|s| !s.is_empty())
        .map(|s| urlencoding::decode(s).ok().map(|s| s.into_owned()))
        .collect::<Option<Vec<String>>>()?;
    if segs
        .iter()
        .any(|s| s.contains(['/', '\\']) || s == "." || s == "..")
    {
        return None;
    }
    let (user, rest) = segs.split_first()?;
    super::is_own(session, user).then(|| target(rest))
}

pub(super) fn href(uid: &str, segs: &[&str]) -> String {
    let mut out = format!("{}{PREFIX}{}", super::base(), super::seg(uid));
    for s in segs {
        out.push('/');
        out.push_str(&super::seg(s));
    }
    out
}

pub(super) fn collection_href(uid: &str, segs: &[&str]) -> String {
    href(uid, segs) + "/"
}

pub async fn handle(State(state): State<Arc<AppState>>, req: Request) -> Response {
    match dispatch(&state, req).await {
        Ok(r) => r,
        Err(e) => e.into_response(),
    }
}

async fn dispatch(state: &Arc<AppState>, req: Request) -> Result<Response, AppError> {
    let session =
        super::session(&req).ok_or_else(|| AppError::unauthorized("authentication required"))?;
    let segs = collection::segments_after(&req, PREFIX)
        .ok_or_else(|| AppError::bad_request("invalid path"))?;
    let (url_user, rest) = segs
        .split_first()
        .ok_or_else(|| AppError::not_found("not found"))?;
    if !super::is_own(&session, url_user) {
        return Err(AppError::not_found("not found"));
    }
    let pool = pool(state)?;
    let albums = Albums::of(state, &pool, session.user.id);
    let method = req.method().as_str().to_owned();
    match (method.as_str(), target(rest)) {
        ("OPTIONS", _) => Ok(super::options_response(
            "OPTIONS, GET, HEAD, PUT, DELETE, PROPFIND, PROPPATCH, COPY, MOVE, MKCOL",
            "1, 3",
        )),
        (_, Target::Places(below)) => {
            let session = SharedNcSession::from_arc(session.clone());
            places::handle(state, &session, &albums, &below, req).await
        }
        (_, Target::Nowhere) if method != "MKCOL" => Err(AppError::not_found("not found")),
        ("PROPFIND", target) => propfind(&albums, super::uid(&session), target, req).await,
        ("MKCOL", Target::Album(Place::Own, name)) => {
            if albums.create(&session.user, &name).await? {
                Ok(StatusCode::CREATED.into_response())
            } else {
                Err(AppError::method_not_allowed("the album exists already"))
            }
        }
        ("MKCOL", Target::Item(Place::Own, album, _)) => match albums.find(&album).await? {
            Some(_) => Err(AppError::forbidden("an album holds no folders")),
            None => Err(AppError::conflict("the album does not exist")),
        },
        ("MOVE", Target::Album(Place::Own, name)) => {
            let album = albums.find(&name).await?.ok_or_else(no_album)?;
            let Some(Target::Album(Place::Own, new)) = destination(req.headers(), &session) else {
                return Err(AppError::forbidden("an album stays among the albums"));
            };
            if new == name {
                return Err(AppError::forbidden("source and destination are the same"));
            }
            let keep = req
                .headers()
                .get("overwrite")
                .is_some_and(|v| v.as_bytes().eq_ignore_ascii_case(b"F"));
            if keep && albums.find(&new).await?.is_some() {
                return Err(AppError::precondition_failed("the album exists already"));
            }
            Ok(if albums.rename(&album, &new).await? {
                StatusCode::NO_CONTENT.into_response()
            } else {
                StatusCode::CREATED.into_response()
            })
        }
        ("DELETE", Target::Album(place, name)) => {
            let album = place.find(&albums, &name).await?;
            match place {
                Place::Own => albums.delete(&album).await?,
                Place::Shared => albums.leave(&album).await?,
            }
            Ok(StatusCode::NO_CONTENT.into_response())
        }
        ("DELETE", Target::Item(place, name, item)) => {
            let album = place.find(&albums, &name).await?;
            let photo = albums.photo(&album, &item).await?;
            albums.remove(&album, &photo).await?;
            Ok(StatusCode::NO_CONTENT.into_response())
        }
        ("GET" | "HEAD", Target::Item(place, name, item)) => {
            let album = place.find(&albums, &name).await?;
            let photo = albums.photo(&album, &item).await?;
            let by = acting_as(&session.user, photo.by);
            content(state, req, by, &photo).await
        }
        ("PUT", Target::Item(place, name, file)) => {
            let album = place.find(&albums, &name).await?;
            let session = SharedNcSession::from_arc(session.clone());
            album_upload::put(state, &session, &albums, &album, &file, req).await
        }
        ("PROPPATCH", Target::Album(Place::Own, name)) => {
            let album = albums.find(&name).await?.ok_or_else(no_album)?;
            let href = href(super::uid(&session), &["albums", &name]);
            let mut r = xml::Response::new(href);
            let updates = updates(req).await?;
            if updates
                .iter()
                .any(|(p, _)| (p.namespace.as_str(), p.name.as_str()) == (NC, "collaborators"))
            {
                may_share(&session.user)?;
            }
            for (prop, value) in updates {
                match (prop.namespace.as_str(), prop.name.as_str()) {
                    (NC, "location") => {
                        albums
                            .set_location(&album, value.as_deref().unwrap_or(""))
                            .await?;
                        r.found(&prop, Value::Empty);
                    }
                    (NC, "collaborators") => {
                        let wanted = collaborators(value.as_deref())?;
                        albums.set_collaborators(&album, &wanted).await?;
                        r.found(&prop, Value::Empty);
                    }
                    _ => r.with_status(&prop, "403 Forbidden"),
                }
            }
            Ok(super::multistatus_response(xml::multistatus(&[r])))
        }
        ("PROPPATCH", Target::Item(place, name, item)) => {
            let album = place.find(&albums, &name).await?;
            let photo = albums.photo(&album, &item).await?;
            let href = View::Account(super::uid(&session)).photo(&album, &photo);
            patch_photo(&albums, &photo, href, req).await
        }
        _ => Err(AppError::forbidden("not possible here")),
    }
}

fn pool(state: &AppState) -> Result<Arc<PgPool>, AppError> {
    state
        .db_pool
        .clone()
        .ok_or_else(|| AppError::internal_error("no database"))
}

/// Whether the credential may change whom an album is shared with: `sharing`
/// on top of the `files` its path asks for, as `/api/photos/albums` declares
/// for its route. Which property a PROPPATCH sets is only known from its
/// body, so no declaration can say it.
fn may_share(caller: &CurrentCaller) -> Result<(), AppError> {
    let (scope, access) = (Scope::Sharing, Access::ReadWrite);
    if caller.scopes.allows(scope, access) {
        return Ok(());
    }
    let (event, reason) = Denial::ScopeNotGranted { scope, access }.audit();
    tracing::info!(
        target: "audit",
        event = event,
        reason = reason,
        op = "PROPPATCH nc:collaborators",
        required_area = scope.name(),
        required_access = access.as_str(),
        granted = caller.scopes.to_wire(),
        caller_id = %caller.id,
        "👮🏻‍♂️ photo album not shared: the credential may not share",
    );
    Err(AppError::forbidden(
        "This credential was not issued for this area",
    ))
}

/// The JSON array clients write into `nc:collaborators`.
fn collaborators(value: Option<&str>) -> Result<Vec<Wanted>, AppError> {
    match value {
        None | Some("") => Ok(Vec::new()),
        Some(json) => serde_json::from_str(json)
            .map_err(|_| AppError::bad_request("collaborators is not a list")),
    }
}

pub(super) async fn updates(req: Request) -> Result<Vec<xml::PropUpdate>, AppError> {
    let body = axum::body::to_bytes(req.into_body(), 64 * 1024)
        .await
        .map_err(|_| AppError::bad_request("body too large"))?;
    xml::proppatch(&body).ok_or_else(|| AppError::bad_request("invalid PROPPATCH body"))
}

/// `PROPPATCH` of a photo: the favourite, and nothing else.
pub(super) async fn patch_photo(
    albums: &Albums<'_>,
    photo: &Photo,
    href: String,
    req: Request,
) -> Result<Response, AppError> {
    let mut r = xml::Response::new(href);
    for (prop, value) in updates(req).await? {
        if prop.namespace == OC && prop.name == "favorite" {
            let on = !matches!(value.as_deref(), None | Some("" | "0" | "false"));
            albums.set_favorite(photo, on).await?;
            r.found(&prop, Value::Empty);
        } else {
            r.with_status(&prop, "403 Forbidden");
        }
    }
    Ok(super::multistatus_response(xml::multistatus(&[r])))
}

/// `COPY` from the files tree with a destination in the caller's photos:
/// add the file to an album. `None`: the destination is elsewhere. Called
/// from `inplace::files::handle_copy`, inside a share's mount too, where
/// `session` carries the share as its chroot.
pub(in crate::inplace) async fn add_by_copy(
    state: &Arc<AppState>,
    headers: &HeaderMap,
    session: &NcSession,
    subpath: &str,
) -> Result<Option<Response>, AppError> {
    let Some(target) = destination(headers, session) else {
        return Ok(None);
    };
    let Target::Item(place, name, _) = target else {
        return Err(AppError::forbidden("only an album takes photos"));
    };
    let chroot = session.require_chroot()?;
    let path = nc_to_internal_path(chroot, subpath)?;
    use crate::infrastructure::services::path_resolver_service::ResolvedResource;
    let file = match nc_resolve_or_fallback(state, &path, chroot.drive_id).await {
        Some(ResolvedResource::File(file)) => file,
        Some(ResolvedResource::Folder(_)) => {
            return Err(AppError::forbidden("The source is not a file"));
        }
        None => return Err(AppError::not_found("file not found")),
    };
    // Files of an external mount have no row an album could point to.
    let id = Uuid::parse_str(&file.id)
        .map_err(|_| AppError::forbidden("this file cannot be in an album"))?;
    let pool = pool(state)?;
    let albums = Albums::of(state, &pool, session.user.id);
    let album = match place {
        Place::Own => albums.find(&name).await?,
        Place::Shared => albums.find_shared(&name).await?,
    }
    .ok_or_else(|| AppError::conflict("The destination node is not found"))?;
    if !albums.add(&album, id).await? {
        return Err(AppError::conflict("the file is already in the album"));
    }
    Ok(Some(StatusCode::CREATED.into_response()))
}

fn acting_as(caller: &Arc<CurrentCaller>, id: Uuid) -> Arc<CurrentCaller> {
    if caller.id == id {
        return caller.clone();
    }
    let mut user = (**caller).clone();
    user.id = id;
    Arc::new(user)
}

/// `/apps/photos/api/v1/preview/<fileid>`: a preview of a photo the caller
/// can read or sees in an album.
pub async fn preview(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    Path(id): Path<i64>,
    Query(size): Query<Size>,
    req: Request,
) -> Result<Response, AppError> {
    let gone = || AppError::not_found("no preview");
    let nc = state.nextcloud.as_ref().ok_or_else(gone)?;
    let file = nc.file_ids.get_oxicloud_id(id).await.map_err(|_| gone())?;
    let file = Uuid::parse_str(&file).map_err(|_| gone())?;
    let pool = pool(&state)?;
    let albums = Albums::of(&state, &pool, user.id);
    // Whoever it is, the preview handler authorizes them for the file.
    let by = albums.contributor(file).await?.unwrap_or(user.id);
    render_preview(state, acting_as(&user.0, by), id, &size, req).await
}

async fn render_preview(
    state: Arc<AppState>,
    by: Arc<CurrentCaller>,
    id: i64,
    size: &Size,
    req: Request,
) -> Result<Response, AppError> {
    let mut query = format!("/?fileId={id}");
    for (name, v) in [("x", size.x), ("y", size.y)] {
        if let Some(v) = v {
            query.push_str(&format!("&{name}={v}"));
        }
    }
    let params = query
        .parse()
        .ok()
        .and_then(|uri| Query::try_from_uri(&uri).ok())
        .ok_or_else(|| AppError::not_found("no preview"))?;
    Ok(
        preview_handler::handle_preview(State(state), AuthUser(by), params, req)
            .await
            .into_response(),
    )
}

#[derive(Debug, serde::Deserialize)]
pub struct Size {
    x: Option<u32>,
    y: Option<u32>,
}

// ─── Public links ────────────────────────────────────────────────────────

/// The album behind a public link, and nothing else: what a visitor may see
/// starts from the token.
pub(super) async fn public_album(
    state: &Arc<AppState>,
    token: &str,
) -> Result<(Album, Vec<Arc<Photo>>), AppError> {
    let pool = pool(state)?;
    let albums = visitor(state, &pool);
    let album = albums.find_public(token).await?.ok_or_else(no_album)?;
    let photos = albums.photos_of(&album).await?;
    Ok((album, photos))
}

fn visitor<'a>(state: &'a Arc<AppState>, pool: &'a PgPool) -> Albums<'a> {
    Albums::of(state, pool, VISITOR)
}

/// Whoever added `photo`, reduced to reading files: a visitor has no
/// identity the file could be read with.
fn contributor(photo: &Photo) -> Arc<CurrentCaller> {
    Arc::new(CurrentCaller {
        id: photo.by,
        username: Arc::from(""),
        email: Arc::from(""),
        kind: CallerKind::Internal(UserRole::User),
        dpop_jkt: None,
        token: PresentedToken::default(),
        scopes: ScopeSet::ring(),
    })
}

/// A preview of a photo an album showed, at most `side` pixels wide or high.
pub(in crate::inplace) async fn photo_preview(
    state: Arc<AppState>,
    photo: &Photo,
    side: u32,
    req: Request,
) -> Result<Response, AppError> {
    let size = Size {
        x: Some(side),
        y: Some(side),
    };
    render_preview(state, contributor(photo), photo.nc_id, &size, req).await
}

/// The file of a photo an album showed.
pub(in crate::inplace) async fn photo_file(
    state: &Arc<AppState>,
    photo: &Photo,
    req: Request,
) -> Result<Response, AppError> {
    content(state, req, contributor(photo), photo).await
}

/// `/remote.php/dav/photospublic/<token>[/<item>]`.
pub async fn handle_public(State(state): State<Arc<AppState>>, req: Request) -> Response {
    match dispatch_public(&state, req).await {
        Ok(r) => r,
        Err(e) => e.into_response(),
    }
}

async fn dispatch_public(state: &Arc<AppState>, req: Request) -> Result<Response, AppError> {
    let segs = collection::segments_after(&req, PUBLIC)
        .ok_or_else(|| AppError::bad_request("invalid path"))?;
    let (token, item) = match segs.as_slice() {
        [token] => (token, None),
        [token, item] => (token, Some(item)),
        _ => return Err(no_album()),
    };
    let method = req.method().as_str().to_owned();
    if method == "OPTIONS" {
        return Ok(super::options_response(
            "OPTIONS, GET, HEAD, PROPFIND",
            "1, 3",
        ));
    }
    let pool = pool(state)?;
    let albums = visitor(state, &pool);
    let album = albums.find_public(token).await?.ok_or_else(no_album)?;
    let view = View::Link(token);
    match (method.as_str(), item) {
        ("PROPFIND", item) => {
            let children = super::depth(&req) > 0;
            let props = super::read_propfind(req)
                .await
                .map_err(|_| AppError::bad_request("invalid PROPFIND body"))?;
            let photo = |p: &Photo| photo_response(view, &album, p, VISITOR, &props);
            let out = match item {
                Some(item) => vec![photo(&*albums.photo(&album, item).await?)],
                None => {
                    let photos = albums.photos_of(&album).await?;
                    let mut out = vec![album_response(view, &album, &photos, &[], &props)];
                    if children {
                        out.extend(photos.iter().map(|p| photo(p)));
                    }
                    out
                }
            };
            Ok(super::multistatus_response(xml::multistatus(&out)))
        }
        ("GET" | "HEAD", Some(item)) => {
            let photo = albums.photo(&album, item).await?;
            content(state, req, contributor(&photo), &photo).await
        }
        _ => Err(AppError::forbidden("a public album is read-only")),
    }
}

#[derive(Debug, serde::Deserialize)]
pub struct Link {
    token: String,
}

/// `/apps/photos/api/v1/publicPreview/<fileid>?token=…`.
pub async fn public_preview(
    State(state): State<Arc<AppState>>,
    Path(id): Path<i64>,
    Query(link): Query<Link>,
    Query(size): Query<Size>,
    req: Request,
) -> Result<Response, AppError> {
    let pool = pool(&state)?;
    let photo = {
        let albums = visitor(&state, &pool);
        let album = albums
            .find_public(&link.token)
            .await?
            .ok_or_else(no_album)?;
        albums.photo_by_id(&album, id).await?
    };
    render_preview(state, contributor(&photo), id, &size, req).await
}

/// The photo's folder as `by`'s files tree, with the photo at its name.
pub(super) async fn tree_of(
    state: &Arc<AppState>,
    by: Arc<CurrentCaller>,
    photo: &Photo,
) -> Result<SharedNcSession, AppError> {
    let gone = || AppError::not_found("photo not found");
    let parent = photo.file.folder_id.clone().ok_or_else(gone)?;
    let folder = state
        .applications
        .folder_service
        .get_folder(&parent)
        .await
        .map_err(|_| gone())?;
    Ok(SharedNcSession::from_arc(Arc::new(NcSession {
        raw_username: by.username.to_string(),
        user: by,
        chroot: Some(Arc::new(folder)),
    })))
}

/// The file itself, ranges and conditions included, from the files handler:
/// the photo's folder as the tree and its name as the path. The handler
/// authorizes the file again, for `by`, who added it: the album shows it on
/// their authority. Reading only; the caller stays out of the file's tree.
pub(super) async fn content(
    state: &Arc<AppState>,
    req: Request,
    by: Arc<CurrentCaller>,
    photo: &Photo,
) -> Result<Response, AppError> {
    let session = tree_of(state, by, photo).await?;
    let (parts, _) = req.into_parts();
    let req = Request::from_parts(parts, Body::empty());
    let mut r = handle_nc_webdav_own(state.clone(), req, session, photo.file.name.clone()).await?;
    r.headers_mut().insert(
        header::CONTENT_DISPOSITION,
        HeaderValue::from_static("attachment"),
    );
    Ok(r)
}

async fn propfind(
    albums: &Albums<'_>,
    uid: &str,
    target: Target,
    req: Request,
) -> Result<Response, AppError> {
    let children = super::depth(&req) > 0;
    let props = super::read_propfind(req)
        .await
        .map_err(|_| AppError::bad_request("invalid PROPFIND body"))?;
    let view = View::Account(uid);
    let mut out = Vec::new();
    match target {
        Target::Home => {
            out.push(collection(collection_href(uid, &[]), 3, &props));
            if children {
                let own = albums.list().await?.len();
                let shared = albums.shared().await?.len();
                let places = places::list(albums).await?.len();
                for (name, n) in [
                    ("albums", own),
                    ("places", places),
                    ("sharedalbums", shared),
                ] {
                    out.push(collection(collection_href(uid, &[name]), n, &props));
                }
            }
        }
        Target::Albums(place) => {
            let list = place.list(albums).await?;
            out.push(collection(
                collection_href(uid, &[place.segment()]),
                list.len(),
                &props,
            ));
            if children {
                let mut photos = albums.photos(&list).await?;
                let mut people = albums.collaborators(&list).await?;
                for album in &list {
                    let photos = photos.remove(&album.id).unwrap_or_default();
                    let people = people.remove(&album.id).unwrap_or_default();
                    out.push(album_response(view, album, &photos, &people, &props));
                }
            }
        }
        Target::Album(place, name) => {
            let album = place.find(albums, &name).await?;
            let photos = albums.photos_of(&album).await?;
            let mut people = albums.collaborators(std::slice::from_ref(&album)).await?;
            let people = people.remove(&album.id).unwrap_or_default();
            out.push(album_response(view, &album, &photos, &people, &props));
            if children {
                out.extend(
                    photos
                        .iter()
                        .map(|p| photo_response(view, &album, p, albums.caller, &props)),
                );
            }
        }
        Target::Item(place, name, item) => {
            let album = place.find(albums, &name).await?;
            let photo = albums.photo(&album, &item).await?;
            out.push(photo_response(view, &album, &photo, albums.caller, &props));
        }
        Target::Places(_) | Target::Nowhere => return Err(AppError::not_found("not found")),
    }
    Ok(super::multistatus_response(xml::multistatus(&out)))
}

/// Fill in what `value` knows; `all` is the answer to `allprop`.
pub(super) fn answer(
    href: String,
    props: &PropFindType,
    all: &[(&str, &str)],
    value: impl Fn(&str, &str) -> Option<Value>,
) -> xml::Response {
    let default: Vec<QualifiedName>;
    let names = match props {
        PropFindType::Prop(names) => names,
        PropFindType::AllProp | PropFindType::PropName => {
            default = all.iter().map(|(ns, name)| qn(ns, name)).collect();
            &default
        }
    };
    let mut r = xml::Response::new(href);
    for n in names {
        match value(&n.namespace, &n.name) {
            Some(v) => r.found(n, v),
            None => r.missing(n),
        }
    }
    r
}

pub(super) fn is_collection() -> Value {
    Value::Xml("<d:collection/>".into())
}

pub(super) fn text(v: impl ToString) -> Option<Value> {
    Some(Value::Text(v.to_string()))
}

pub(super) fn collection(href: String, items: usize, props: &PropFindType) -> xml::Response {
    answer(href, props, &[(DAV, "resourcetype")], |ns, name| {
        match (ns, name) {
            (DAV, "resourcetype") => Some(is_collection()),
            (NC, "nbItems") => text(items),
            _ => None,
        }
    })
}

/// The owner sees whom the album is shared with; everyone else sees the
/// owner, with the way the album reached them as the type.
fn people(album: &Album, collaborators: &[Collaborator]) -> Value {
    let one = |id: &str, label: &str, kind: i64| {
        format!(
            "<nc:collaborator><id>{}</id><label>{}</label><type>{kind}</type></nc:collaborator>",
            xml::escape(id),
            xml::escape(label)
        )
    };
    let owner = &album.owner;
    Value::Xml(match album.via {
        Via::Own => collaborators
            .iter()
            .map(|c| one(&c.id, &c.label, c.kind()))
            .collect(),
        Via::User => one(&owner.uid, &owner.label, USER),
        Via::Group => one(&owner.uid, &owner.label, GROUP),
        // The link says nothing about who is behind it.
        Via::Link => String::new(),
    })
}

fn album_response(
    view: View<'_>,
    album: &Album,
    photos: &[Arc<Photo>],
    collaborators: &[Collaborator],
    props: &PropFindType,
) -> xml::Response {
    let href = view.album(album) + "/";
    answer(href, props, &[(DAV, "resourcetype")], |ns, name| {
        match (ns, name) {
            (DAV, "resourcetype") => Some(is_collection()),
            (NC, "nbItems") => text(photos.len()),
            // The cover. -1: the album is empty.
            (NC, "last-photo") => text(photos.last().map_or(-1, |p| p.nc_id)),
            (NC, "location") => text(&album.location),
            (NC, "dateRange") => {
                let taken = || photos.iter().map(|p| p.taken);
                text(serde_json::json!({ "start": taken().min(), "end": taken().max() }))
            }
            (NC, "collaborators") => Some(people(album, collaborators)),
            (NC, "original-name") => text(album.title()),
            _ => None,
        }
    })
}

/// The same types as below `files/` (`write_file_response`).
pub(super) fn has_preview(mime: &str) -> bool {
    matches!(
        mime,
        "image/jpeg" | "image/jpg" | "image/png" | "image/gif" | "image/webp"
    ) || crate::inplace::text_preview::handles(mime)
}

fn photo_response(
    view: View<'_>,
    album: &Album,
    p: &Photo,
    caller: Uuid,
    props: &PropFindType,
) -> xml::Response {
    let permissions = match view {
        View::Account(_) => "GDNVW",
        View::Link(_) => "G",
    };
    photo_answer(view.photo(album, p), p, permissions, props, |ns, name| {
        match (ns, name) {
            (NC, "photos-album-file-origin") => text("user"),
            // Where the caller's own photo is in their files.
            (NC, "photos-collection-file-original-filename") if p.by == caller => {
                let (_, path) = p.file.path.trim_start_matches('/').split_once('/')?;
                text(format!("/{path}"))
            }
            _ => None,
        }
    })
}

/// A photo in any collection. `more` knows what only this collection says.
pub(super) fn photo_answer(
    href: String,
    p: &Photo,
    permissions: &str,
    props: &PropFindType,
    more: impl Fn(&str, &str) -> Option<Value>,
) -> xml::Response {
    const ALL: [(&str, &str); 5] = [
        (DAV, "getlastmodified"),
        (DAV, "getcontentlength"),
        (DAV, "resourcetype"),
        (DAV, "getetag"),
        (DAV, "getcontenttype"),
    ];
    answer(href, props, &ALL, |ns, name| match (ns, name) {
        (DAV, "resourcetype") => Some(Value::Empty),
        // Without quotes, unlike below files/.
        (DAV, "getetag") => text(&p.file.etag),
        (DAV, "getcontenttype") => text(&p.file.mime_type),
        (DAV, "getcontentlength") => text(p.file.size),
        (DAV, "getlastmodified") => text(super::http_date(p.file.modified_at.timestamp())),
        (NC, "file-name") => text(&p.file.name),
        (NC, "metadata-photos-size") => p.size.map(|(w, h)| Value::Xml(photo_props::size(w, h))),
        (NC, "metadata-photos-original_date_time") if is_dated(&p.file.mime_type) => text(p.taken),
        (NC, "has-preview") => text(p.preview),
        (OC, "permissions") => text(permissions),
        (OC, "fileid") => text(p.nc_id),
        (OC, "favorite") => text(u8::from(p.favorite)),
        _ => more(ns, name),
    })
}

#[cfg(test)]
mod tests {
    use super::super::albums::Person;
    use super::*;

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| x.to_string()).collect()
    }

    #[test]
    fn paths_name_albums_and_their_items() {
        assert_eq!(target(&s(&[])), Target::Home);
        assert_eq!(target(&s(&["albums"])), Target::Albums(Place::Own));
        assert_eq!(
            target(&s(&["sharedalbums", "Tour (Bob)"])),
            Target::Album(Place::Shared, "Tour (Bob)".into())
        );
        assert_eq!(target(&s(&["places"])), Target::Places(vec![]));
        assert_eq!(
            target(&s(&["places", "Ulm", "7-a.jpg"])),
            Target::Places(s(&["Ulm", "7-a.jpg"]))
        );
        assert_eq!(target(&s(&["places", "Ulm", "a", "b"])), Target::Nowhere);
        assert_eq!(
            target(&s(&["albums", "Sommer"])),
            Target::Album(Place::Own, "Sommer".into())
        );
        assert_eq!(
            target(&s(&["albums", "Sommer", "7-a.jpg"])),
            Target::Item(Place::Own, "Sommer".into(), "7-a.jpg".into())
        );
        for nowhere in [&["tags"][..], &["albums", "a", "b", "c"]] {
            assert_eq!(target(&s(nowhere)), Target::Nowhere);
        }
    }

    #[test]
    fn collaborators_are_a_list_or_nobody() {
        for empty in [None, Some(""), Some("[]")] {
            assert!(collaborators(empty).unwrap().is_empty());
        }
        let list = collaborators(Some(r#"[{"id":"bob","label":"Bob","type":0}]"#)).unwrap();
        assert_eq!((list[0].id.as_str(), list[0].kind), ("bob", USER));
        // Not "nobody": a client that sends something else must not end
        // every share of the album.
        assert!(collaborators(Some("nonsense")).is_err());
    }

    fn album(via: Via) -> Album {
        Album {
            id: 1,
            name: "Ein & Zwei".into(),
            location: "Köln".into(),
            owner: Person {
                id: Uuid::nil(),
                uid: "Alice".into(),
                label: "Alice <A>".into(),
            },
            via,
        }
    }

    #[test]
    fn a_shared_album_names_its_owner() {
        let props = PropFindType::Prop(vec![qn(NC, "collaborators"), qn(NC, "original-name")]);
        for (via, kind) in [(Via::User, 0), (Via::Group, 1)] {
            let xml = xml::multistatus(&[album_response(
                View::Account("bob"),
                &album(via),
                &[],
                &[],
                &props,
            )]);
            assert!(xml.contains("/photos/bob/sharedalbums/Ein%20%26%20Zwei%20(Alice)/</d:href>"));
            assert!(xml.contains(&format!(
                "<id>Alice</id><label>Alice &lt;A&gt;</label><type>{kind}</type>"
            )));
        }
    }

    #[test]
    fn an_empty_album_has_no_cover_and_no_dates() {
        let props = PropFindType::Prop(vec![
            qn(NC, "last-photo"),
            qn(NC, "dateRange"),
            qn(NC, "location"),
        ]);
        let xml = xml::multistatus(&[album_response(
            View::Account("Alice"),
            &album(Via::Own),
            &[],
            &[],
            &props,
        )]);
        assert!(xml.contains("/remote.php/dav/photos/Alice/albums/Ein%20%26%20Zwei/</d:href>"));
        assert!(xml.contains("<nc:last-photo>-1</nc:last-photo>"));
        assert!(xml.contains("&quot;start&quot;:null"));
        assert!(xml.contains("<nc:location>Köln</nc:location>"));
    }
}
