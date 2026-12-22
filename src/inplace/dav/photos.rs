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
//! | `COPY files/<uid>/…` to `albums/<name>/…` | add a file |
//! | `GET`, `PROPPATCH oc:favorite`, `DELETE albums/<name>/<item>` | one photo |
//!
//! `places/` and `sharedalbums/` exist and are empty.
//!
//! What an album shows is decided when it is read: upstream's authorization
//! engine filters its files for the caller each time, so a photo from a
//! share that ended is gone from the album too.
//! Decision: `inplace/docs/decisions/nc-photo-albums.md`.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use axum::{
    body::Body,
    extract::{Request, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use sqlx::PgPool;
use uuid::Uuid;

use super::collection;
use super::xml::{self, DAV, NC, OC, Value, qn};
use crate::application::adapters::webdav_adapter::{PropFindType, QualifiedName};
use crate::application::dtos::file_dto::FileDto;
use crate::application::ports::authorization_ports::AuthorizationEngine;
use crate::application::ports::favorites_ports::FavoritesUseCase;
use crate::application::ports::folder_ports::FolderUseCase;
use crate::common::di::AppState;
use crate::domain::services::authorization::{Permission, Resource, Subject};
use crate::interfaces::errors::AppError;
use crate::interfaces::middleware::auth::CurrentCaller;
use crate::interfaces::nextcloud::session::{NcSession, SharedNcSession};
use crate::interfaces::nextcloud::webdav_handler::{
    handle_nc_webdav_own, nc_resolve_or_fallback, nc_to_internal_path,
};

const PREFIX: &str = "/remote.php/dav/photos/";

// ─── service ─────────────────────────────────────────────────────────────

#[derive(Debug, Clone, sqlx::FromRow)]
struct Album {
    id: i64,
    name: String,
    location: String,
}

/// A file as an album shows it.
struct Photo {
    file: FileDto,
    nc_id: i64,
    favorite: bool,
    /// Capture time, else the modification time, as Nextcloud's
    /// `original_date_time`.
    taken: i64,
    size: Option<(i32, i32)>,
}

impl Photo {
    fn segment(&self) -> String {
        format!("{}-{}", self.nc_id, self.file.name)
    }
}

/// The caller's own albums. An album is reached only through its owner, so
/// every query carries the caller.
struct Albums<'a> {
    state: &'a Arc<AppState>,
    pool: &'a PgPool,
    caller: Uuid,
}

fn db_error(e: sqlx::Error) -> AppError {
    AppError::internal_error(format!("photo albums: {e}"))
}

fn no_album() -> AppError {
    AppError::not_found("album not found")
}

impl Albums<'_> {
    async fn list(&self) -> Result<Vec<Album>, AppError> {
        sqlx::query_as(
            "SELECT id, name, location FROM inplace.nc_albums
              WHERE user_id = $1 ORDER BY id",
        )
        .bind(self.caller)
        .fetch_all(self.pool)
        .await
        .map_err(db_error)
    }

    async fn find(&self, name: &str) -> Result<Option<Album>, AppError> {
        sqlx::query_as(
            "SELECT id, name, location FROM inplace.nc_albums
              WHERE user_id = $1 AND name = $2",
        )
        .bind(self.caller)
        .bind(name)
        .fetch_optional(self.pool)
        .await
        .map_err(db_error)
    }

    /// Whether the album was created; `false` when the name is taken.
    async fn create(&self, caller: &CurrentCaller, name: &str) -> Result<bool, AppError> {
        // An album belongs to an account, and an external is none.
        if !caller.kind.is_internal() {
            tracing::info!(
                target: "audit",
                event = "photo_album.denied",
                reason = "external_caller",
                caller_id = %caller.id,
                "👮🏻‍♂️ photo album creation refused",
            );
            return Err(AppError::forbidden("not allowed to create albums"));
        }
        sqlx::query(
            "INSERT INTO inplace.nc_albums (user_id, name) VALUES ($1, $2)
             ON CONFLICT DO NOTHING",
        )
        .bind(self.caller)
        .bind(name)
        .execute(self.pool)
        .await
        .map(|r| r.rows_affected() == 1)
        .map_err(db_error)
    }

    /// Rename. An album that has the new name is replaced, as a DAV `MOVE`
    /// does. Answers whether there was one.
    async fn rename(&self, album: &Album, name: &str) -> Result<bool, AppError> {
        let mut tx = self.pool.begin().await.map_err(db_error)?;
        let replaced = sqlx::query(
            "DELETE FROM inplace.nc_albums WHERE user_id = $1 AND name = $2 AND id <> $3",
        )
        .bind(self.caller)
        .bind(name)
        .bind(album.id)
        .execute(&mut *tx)
        .await
        .map_err(db_error)?
        .rows_affected()
            > 0;
        sqlx::query("UPDATE inplace.nc_albums SET name = $3 WHERE user_id = $1 AND id = $2")
            .bind(self.caller)
            .bind(album.id)
            .bind(name)
            .execute(&mut *tx)
            .await
            .map_err(db_error)?;
        tx.commit().await.map_err(db_error)?;
        Ok(replaced)
    }

    async fn set_location(&self, album: &Album, location: &str) -> Result<(), AppError> {
        sqlx::query("UPDATE inplace.nc_albums SET location = $3 WHERE user_id = $1 AND id = $2")
            .bind(self.caller)
            .bind(album.id)
            .bind(location)
            .execute(self.pool)
            .await
            .map_err(db_error)?;
        Ok(())
    }

    async fn delete(&self, album: &Album) -> Result<(), AppError> {
        sqlx::query("DELETE FROM inplace.nc_albums WHERE user_id = $1 AND id = $2")
            .bind(self.caller)
            .bind(album.id)
            .execute(self.pool)
            .await
            .map_err(db_error)?;
        Ok(())
    }

    /// Whether the file was added; `false` when the album has it already.
    async fn add(&self, album: &Album, file: Uuid) -> Result<bool, AppError> {
        self.state
            .authorization
            .require(
                Subject::User(self.caller),
                Permission::Read,
                Resource::File(file),
            )
            .await?;
        sqlx::query(
            "INSERT INTO inplace.nc_album_files (album_id, file_id) VALUES ($1, $2)
             ON CONFLICT DO NOTHING",
        )
        .bind(album.id)
        .bind(file)
        .execute(self.pool)
        .await
        .map(|r| r.rows_affected() == 1)
        .map_err(db_error)
    }

    async fn remove(&self, album: &Album, photo: &Photo) -> Result<(), AppError> {
        sqlx::query(
            "DELETE FROM inplace.nc_album_files WHERE album_id = $1 AND file_id = $2::uuid",
        )
        .bind(album.id)
        .bind(&photo.file.id)
        .execute(self.pool)
        .await
        .map_err(db_error)?;
        Ok(())
    }

    /// The files of each album that the caller may read, in the order they
    /// were added.
    async fn photos(&self, albums: &[Album]) -> Result<HashMap<i64, Vec<Arc<Photo>>>, AppError> {
        type Row = (
            i64,
            Uuid,
            Option<chrono::DateTime<chrono::Utc>>,
            Option<i32>,
            Option<i32>,
        );
        let ids: Vec<i64> = albums.iter().map(|a| a.id).collect();
        let rows: Vec<Row> = sqlx::query_as(
            "SELECT a.album_id, a.file_id, m.created_at, m.width, m.height
               FROM inplace.nc_album_files a
               JOIN storage.files f ON f.id = a.file_id
               LEFT JOIN storage.content_metadata m ON m.source_hash = f.blob_hash
              WHERE a.album_id = ANY($1)
              ORDER BY a.added_at, a.file_id",
        )
        .bind(&ids)
        .fetch_all(self.pool)
        .await
        .map_err(db_error)?;
        let unique: HashSet<Uuid> = rows.iter().map(|r| r.1).collect();
        let unique: Vec<String> = unique.iter().map(Uuid::to_string).collect();
        let files = self
            .state
            .applications
            .file_retrieval_service
            .get_files_by_ids_with_perms(&unique, self.caller)
            .await?;
        let files = crate::inplace::nc_etags::keep(self.state, files).await;
        let refs: Vec<&str> = files.iter().map(|f| f.id.as_str()).collect();
        let nc_ids = match self.state.nextcloud.as_ref() {
            Some(nc) => nc
                .file_ids
                .get_or_create_file_ids(&refs)
                .await
                .unwrap_or_default(),
            None => HashMap::new(),
        };
        let favorites = match self.state.favorites_service.as_ref() {
            Some(f) => {
                let items: Vec<(&str, &str)> = refs.iter().map(|id| (*id, "file")).collect();
                f.batch_check_favorites(self.caller, &items)
                    .await
                    .unwrap_or_default()
            }
            None => HashSet::new(),
        };
        let mut files: HashMap<Uuid, FileDto> = files
            .into_iter()
            .filter_map(|f| Some((Uuid::parse_str(&f.id).ok()?, f)))
            .collect();
        let mut photos: HashMap<Uuid, Arc<Photo>> = HashMap::new();
        let mut out: HashMap<i64, Vec<Arc<Photo>>> = HashMap::new();
        for (album, id, taken, width, height) in rows {
            let photo = match photos.get(&id) {
                Some(p) => p.clone(),
                None => {
                    let (Some(file), Some(nc_id)) = (files.remove(&id), nc_ids.get(&id)) else {
                        continue;
                    };
                    let photo = Arc::new(Photo {
                        nc_id: *nc_id,
                        favorite: favorites.contains(&file.id),
                        taken: taken.unwrap_or(file.modified_at).timestamp(),
                        size: width.zip(height),
                        file,
                    });
                    photos.insert(id, photo.clone());
                    photo
                }
            };
            out.entry(album).or_default().push(photo);
        }
        Ok(out)
    }

    async fn photos_of(&self, album: &Album) -> Result<Vec<Arc<Photo>>, AppError> {
        let mut all = self.photos(std::slice::from_ref(album)).await?;
        Ok(all.remove(&album.id).unwrap_or_default())
    }

    async fn photo(&self, album: &Album, segment: &str) -> Result<Arc<Photo>, AppError> {
        // The number is the identity. The name may have changed since the
        // client listed the album.
        let id: i64 = segment
            .split_once('-')
            .and_then(|(id, _)| id.parse().ok())
            .ok_or_else(|| AppError::not_found("photo not found"))?;
        self.photos_of(album)
            .await?
            .into_iter()
            .find(|p| p.nc_id == id)
            .ok_or_else(|| AppError::not_found("photo not found"))
    }

    async fn set_favorite(&self, photo: &Photo, on: bool) -> Result<(), AppError> {
        let Some(favorites) = self.state.favorites_service.as_ref() else {
            return Ok(());
        };
        let id = &photo.file.id;
        if on {
            favorites.add_to_favorites(self.caller, id, "file").await?;
        } else {
            favorites
                .remove_from_favorites(self.caller, id, "file")
                .await?;
        }
        Ok(())
    }
}

// ─── DAV ─────────────────────────────────────────────────────────────────

/// What a path names, below `/remote.php/dav/photos/<uid>/`.
#[derive(Debug, PartialEq, Eq)]
enum Target {
    Home,
    Albums,
    /// `places` or `sharedalbums`: always empty here.
    Empty(&'static str),
    Album(String),
    Item(String, String),
    /// Nothing can be there.
    Nowhere,
}

fn target(rest: &[String]) -> Target {
    match rest {
        [] => Target::Home,
        [c] if c == "albums" => Target::Albums,
        [c] if c == "places" => Target::Empty("places"),
        [c] if c == "sharedalbums" => Target::Empty("sharedalbums"),
        [c, album] if c == "albums" => Target::Album(album.clone()),
        [c, album, item] if c == "albums" => Target::Item(album.clone(), item.clone()),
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

fn href(uid: &str, segs: &[&str]) -> String {
    let mut out = format!("{}{PREFIX}{}", super::base(), super::seg(uid));
    for s in segs {
        out.push('/');
        out.push_str(&super::seg(s));
    }
    out
}

fn collection_href(uid: &str, segs: &[&str]) -> String {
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
    let albums = Albums {
        state,
        pool: &pool,
        caller: session.user.id,
    };
    let method = req.method().as_str().to_owned();
    match (method.as_str(), target(rest)) {
        ("OPTIONS", _) => Ok(super::options_response(
            "OPTIONS, GET, HEAD, DELETE, PROPFIND, PROPPATCH, COPY, MOVE, MKCOL",
            "1, 3",
        )),
        (_, Target::Nowhere) if method != "MKCOL" => Err(AppError::not_found("not found")),
        ("PROPFIND", target) => propfind(&albums, super::uid(&session), target, req).await,
        ("MKCOL", Target::Album(name)) => {
            if albums.create(&session.user, &name).await? {
                Ok(StatusCode::CREATED.into_response())
            } else {
                Err(AppError::method_not_allowed("the album exists already"))
            }
        }
        ("MKCOL", Target::Item(album, _)) => match albums.find(&album).await? {
            Some(_) => Err(AppError::forbidden("an album holds no folders")),
            None => Err(AppError::conflict("the album does not exist")),
        },
        ("MOVE", Target::Album(name)) => {
            let album = albums.find(&name).await?.ok_or_else(no_album)?;
            let Some(Target::Album(new)) = destination(req.headers(), &session) else {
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
        ("DELETE", Target::Album(name)) => {
            let album = albums.find(&name).await?.ok_or_else(no_album)?;
            albums.delete(&album).await?;
            Ok(StatusCode::NO_CONTENT.into_response())
        }
        ("DELETE", Target::Item(name, item)) => {
            let album = albums.find(&name).await?.ok_or_else(no_album)?;
            let photo = albums.photo(&album, &item).await?;
            albums.remove(&album, &photo).await?;
            Ok(StatusCode::NO_CONTENT.into_response())
        }
        ("GET" | "HEAD", Target::Item(name, item)) => {
            let album = albums.find(&name).await?.ok_or_else(no_album)?;
            let photo = albums.photo(&album, &item).await?;
            content(state, req, &session, &photo).await
        }
        ("PROPPATCH", Target::Album(name)) => {
            let album = albums.find(&name).await?.ok_or_else(no_album)?;
            let href = href(super::uid(&session), &["albums", &name]);
            let mut r = xml::Response::new(href);
            for (prop, value) in updates(req).await? {
                match (prop.namespace.as_str(), prop.name.as_str()) {
                    (NC, "location") => {
                        albums
                            .set_location(&album, value.as_deref().unwrap_or(""))
                            .await?;
                        r.found(&prop, Value::Empty);
                    }
                    // Nobody to share with: what is stored already.
                    (NC, "collaborators") if nobody(value.as_deref()) => {
                        r.found(&prop, Value::Empty);
                    }
                    _ => r.with_status(&prop, "403 Forbidden"),
                }
            }
            Ok(super::multistatus_response(xml::multistatus(&[r])))
        }
        ("PROPPATCH", Target::Item(name, item)) => {
            let album = albums.find(&name).await?.ok_or_else(no_album)?;
            let photo = albums.photo(&album, &item).await?;
            let href = href(super::uid(&session), &["albums", &name, &photo.segment()]);
            let mut r = xml::Response::new(href);
            for (prop, value) in updates(req).await? {
                if prop.namespace == OC && prop.name == "favorite" {
                    let on = !matches!(value.as_deref(), None | Some("" | "0" | "false"));
                    albums.set_favorite(&photo, on).await?;
                    r.found(&prop, Value::Empty);
                } else {
                    r.with_status(&prop, "403 Forbidden");
                }
            }
            Ok(super::multistatus_response(xml::multistatus(&[r])))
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

/// An empty list of collaborators.
fn nobody(value: Option<&str>) -> bool {
    match value {
        None | Some("") => true,
        Some(json) => serde_json::from_str::<Vec<serde_json::Value>>(json)
            .is_ok_and(|people| people.is_empty()),
    }
}

async fn updates(req: Request) -> Result<Vec<xml::PropUpdate>, AppError> {
    let body = axum::body::to_bytes(req.into_body(), 64 * 1024)
        .await
        .map_err(|_| AppError::bad_request("body too large"))?;
    xml::proppatch(&body).ok_or_else(|| AppError::bad_request("invalid PROPPATCH body"))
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
    let Target::Item(name, _) = target else {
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
    let albums = Albums {
        state,
        pool: &pool,
        caller: session.user.id,
    };
    let album = albums
        .find(&name)
        .await?
        .ok_or_else(|| AppError::conflict("The destination node is not found"))?;
    if !albums.add(&album, id).await? {
        return Err(AppError::conflict("the file is already in the album"));
    }
    Ok(Some(StatusCode::CREATED.into_response()))
}

/// The file itself, ranges and conditions included, from the files handler:
/// the photo's folder as the tree and its name as the path. The handler
/// authorizes the file for the caller, so the folder grants nothing.
async fn content(
    state: &Arc<AppState>,
    req: Request,
    session: &NcSession,
    photo: &Photo,
) -> Result<Response, AppError> {
    let gone = || AppError::not_found("photo not found");
    let parent = photo.file.folder_id.clone().ok_or_else(gone)?;
    let folder = state
        .applications
        .folder_service
        .get_folder(&parent)
        .await
        .map_err(|_| gone())?;
    let session = SharedNcSession::from_arc(Arc::new(NcSession {
        user: session.user.clone(),
        raw_username: session.raw_username.clone(),
        chroot: Some(Arc::new(folder)),
    }));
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
    let mut out = Vec::new();
    match target {
        Target::Home => {
            out.push(collection(collection_href(uid, &[]), 3, &props));
            if children {
                let n = albums.list().await?.len();
                for (name, n) in [("albums", n), ("places", 0), ("sharedalbums", 0)] {
                    out.push(collection(collection_href(uid, &[name]), n, &props));
                }
            }
        }
        Target::Empty(name) => out.push(collection(collection_href(uid, &[name]), 0, &props)),
        Target::Albums => {
            let list = albums.list().await?;
            out.push(collection(
                collection_href(uid, &["albums"]),
                list.len(),
                &props,
            ));
            if children {
                let mut photos = albums.photos(&list).await?;
                for album in &list {
                    let photos = photos.remove(&album.id).unwrap_or_default();
                    out.push(album_response(uid, album, &photos, &props));
                }
            }
        }
        Target::Album(name) => {
            let album = albums.find(&name).await?.ok_or_else(no_album)?;
            let photos = albums.photos_of(&album).await?;
            out.push(album_response(uid, &album, &photos, &props));
            if children {
                out.extend(photos.iter().map(|p| photo_response(uid, &name, p, &props)));
            }
        }
        Target::Item(name, item) => {
            let album = albums.find(&name).await?.ok_or_else(no_album)?;
            let photo = albums.photo(&album, &item).await?;
            out.push(photo_response(uid, &name, &photo, &props));
        }
        Target::Nowhere => return Err(AppError::not_found("not found")),
    }
    Ok(super::multistatus_response(xml::multistatus(&out)))
}

/// Fill in what `value` knows; `all` is the answer to `allprop`.
fn answer(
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

fn is_collection() -> Value {
    Value::Xml("<d:collection/>".into())
}

fn text(v: impl ToString) -> Option<Value> {
    Some(Value::Text(v.to_string()))
}

fn collection(href: String, items: usize, props: &PropFindType) -> xml::Response {
    answer(href, props, &[(DAV, "resourcetype")], |ns, name| {
        match (ns, name) {
            (DAV, "resourcetype") => Some(is_collection()),
            (NC, "nbItems") => text(items),
            _ => None,
        }
    })
}

fn album_response(
    uid: &str,
    album: &Album,
    photos: &[Arc<Photo>],
    props: &PropFindType,
) -> xml::Response {
    let href = collection_href(uid, &["albums", &album.name]);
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
            (NC, "collaborators") => Some(Value::Empty),
            _ => None,
        }
    })
}

/// The same types as below `files/` (`write_file_response`).
fn has_preview(mime: &str) -> bool {
    matches!(
        mime,
        "image/jpeg" | "image/jpg" | "image/png" | "image/gif" | "image/webp"
    ) || crate::inplace::text_preview::handles(mime)
}

fn photo_response(uid: &str, album: &str, p: &Photo, props: &PropFindType) -> xml::Response {
    const ALL: [(&str, &str); 5] = [
        (DAV, "getlastmodified"),
        (DAV, "getcontentlength"),
        (DAV, "resourcetype"),
        (DAV, "getetag"),
        (DAV, "getcontenttype"),
    ];
    let href = href(uid, &["albums", album, &p.segment()]);
    answer(href, props, &ALL, |ns, name| match (ns, name) {
        (DAV, "resourcetype") => Some(Value::Empty),
        // Without quotes, unlike below files/.
        (DAV, "getetag") => text(&p.file.etag),
        (DAV, "getcontenttype") => text(&p.file.mime_type),
        (DAV, "getcontentlength") => text(p.file.size),
        (DAV, "getlastmodified") => text(super::http_date(p.file.modified_at.timestamp())),
        (NC, "photos-album-file-origin") => text("user"),
        (NC, "file-name") => text(&p.file.name),
        (NC, "metadata-photos-size") => p
            .size
            .map(|(w, h)| Value::Xml(format!("<width>{w}</width><height>{h}</height>"))),
        (NC, "metadata-photos-original_date_time") => text(p.taken),
        (NC, "has-preview") => text(has_preview(&p.file.mime_type)),
        (OC, "permissions") => text("GDNVW"),
        (OC, "fileid") => text(p.nc_id),
        (OC, "favorite") => text(u8::from(p.favorite)),
        _ => None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| x.to_string()).collect()
    }

    #[test]
    fn paths_name_albums_and_their_items() {
        assert_eq!(target(&s(&[])), Target::Home);
        assert_eq!(target(&s(&["albums"])), Target::Albums);
        assert_eq!(target(&s(&["places"])), Target::Empty("places"));
        assert_eq!(
            target(&s(&["albums", "Sommer"])),
            Target::Album("Sommer".into())
        );
        assert_eq!(
            target(&s(&["albums", "Sommer", "7-a.jpg"])),
            Target::Item("Sommer".into(), "7-a.jpg".into())
        );
        for nowhere in [&["tags"][..], &["places", "x"], &["albums", "a", "b", "c"]] {
            assert_eq!(target(&s(nowhere)), Target::Nowhere);
        }
    }

    #[test]
    fn only_an_empty_list_shares_with_nobody() {
        for empty in [None, Some(""), Some("[]")] {
            assert!(nobody(empty));
        }
        assert!(!nobody(Some(r#"[{"id":"bob","type":0}]"#)));
        assert!(!nobody(Some("nonsense")));
    }

    #[test]
    fn an_empty_album_has_no_cover_and_no_dates() {
        let album = Album {
            id: 1,
            name: "Ein & Zwei".into(),
            location: "Köln".into(),
        };
        let props = PropFindType::Prop(vec![
            qn(NC, "last-photo"),
            qn(NC, "dateRange"),
            qn(NC, "location"),
        ]);
        let xml = xml::multistatus(&[album_response("Alice", &album, &[], &props)]);
        assert!(xml.contains("/remote.php/dav/photos/Alice/albums/Ein%20%26%20Zwei/</d:href>"));
        assert!(xml.contains("<nc:last-photo>-1</nc:last-photo>"));
        assert!(xml.contains("&quot;start&quot;:null"));
        assert!(xml.contains("<nc:location>Köln</nc:location>"));
    }
}
