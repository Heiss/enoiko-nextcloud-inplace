//! Albums: which there are, who sees which, and what is in them.
//!
//! An album belongs to one account, which can let other accounts and groups
//! in. Everyone let in sees every photo of the album and adds photos of
//! their own; only the owner changes the album itself.
//!
//! A photo is shown on the authority of whoever added it. That account must
//! still be able to read the file, and, for anyone else to see it, still be
//! allowed to share it. Both are asked of upstream's authorization engine on
//! every read, so a photo from a share that ended is gone from the album too.
//!
//! Whoever knows the token of an album's public link sees its photos, and
//! changes nothing. What the policy of a drive keeps from being shared, or
//! from public links, does not show to them.
//! Decision: `inplace/docs/decisions/nc-photo-albums.md`.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use serde::Deserialize;
use sqlx::PgPool;
use uuid::Uuid;

use crate::application::dtos::file_dto::FileDto;
use crate::application::ports::authorization_ports::AuthorizationEngine;
use crate::application::ports::favorites_ports::FavoritesUseCase;
use crate::common::di::AppState;
use crate::domain::repositories::drive_repository::DriveRepository;
use crate::domain::services::authorization::{Permission, Resource, Subject};
use crate::inplace::photos::facts::{COLUMNS, JOINS};
use crate::inplace::previews;
use crate::interfaces::errors::AppError;
use crate::interfaces::middleware::auth::CurrentCaller;

/// How the caller comes to an album.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Via {
    Own,
    /// Named as a collaborator.
    User,
    /// Member of a group that is one.
    Group,
    /// Through the public link.
    Link,
}

/// The `caller` of [`Albums`] for a visitor with a public link, who has no
/// account. No account has this id, so nothing is ever theirs.
pub const VISITOR: Uuid = Uuid::nil();

#[derive(Debug, Clone)]
pub struct Album {
    pub id: i64,
    /// What the owner calls it.
    pub name: String,
    pub location: String,
    pub owner: Person,
    pub via: Via,
}

impl Album {
    pub fn is_own(&self) -> bool {
        self.via == Via::Own
    }

    /// The caller's name for it: `Tour`, or `Tour (Alice)` for an album of
    /// Alice's.
    pub fn title(&self) -> String {
        match self.via {
            Via::Own | Via::Link => self.name.clone(),
            Via::User | Via::Group => format!("{} ({})", self.name, self.owner.uid),
        }
    }
}

#[derive(Debug, Clone)]
pub struct Person {
    pub id: Uuid,
    pub uid: String,
    pub label: String,
}

/// Nextcloud's numbers for the kinds of collaborator.
pub const USER: i64 = 0;
pub const GROUP: i64 = 1;
pub const LINK: i64 = 3;

/// One entry of `nc:collaborators`, as clients write it. Enoiko's own API
/// names accounts and groups by `uuid`, which then counts instead of `id`.
#[derive(Debug, Deserialize)]
pub struct Wanted {
    pub id: String,
    #[serde(skip)]
    pub uuid: Option<Uuid>,
    #[serde(rename = "type")]
    pub kind: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum Who {
    User(Uuid),
    Group(Uuid),
    Link(String),
}

#[derive(Debug, Clone)]
pub struct Collaborator {
    who: Who,
    pub id: String,
    pub label: String,
}

impl Collaborator {
    /// The account or group; none behind a link.
    pub fn uuid(&self) -> Option<Uuid> {
        match self.who {
            Who::User(id) | Who::Group(id) => Some(id),
            Who::Link(_) => None,
        }
    }

    fn is(&self, wanted: &Wanted) -> bool {
        self.kind() == wanted.kind
            && match (&self.who, wanted.uuid) {
                // An album has one link, so any link means that one.
                (Who::Link(_), _) => true,
                (_, Some(uuid)) => self.uuid() == Some(uuid),
                (_, None) => self.id.eq_ignore_ascii_case(&wanted.id),
            }
    }

    pub fn kind(&self) -> i64 {
        match self.who {
            Who::User(_) => USER,
            Who::Group(_) => GROUP,
            Who::Link(_) => LINK,
        }
    }
}

/// A file as an album shows it.
pub struct Photo {
    pub file: FileDto,
    /// Who put it into the album, or whose it is outside of albums.
    pub by: Uuid,
    pub nc_id: i64,
    pub favorite: bool,
    /// Capture time, else the modification time, as Nextcloud's
    /// `original_date_time`.
    pub taken: i64,
    pub size: Option<(i32, i32)>,
    pub preview: bool,
}

impl Photo {
    pub fn segment(&self) -> String {
        format!("{}-{}", self.nc_id, self.file.name)
    }
}

/// What the database knows about a photo.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct Facts {
    pub file_id: Uuid,
    created_at: Option<chrono::DateTime<chrono::Utc>>,
    width: Option<i32>,
    height: Option<i32>,
    /// A video with a still.
    preview: bool,
}

impl Facts {
    fn taken(&self, file: &FileDto) -> i64 {
        self.created_at.unwrap_or(file.modified_at).timestamp()
    }

    fn size(&self) -> Option<(i32, i32)> {
        self.width.zip(self.height)
    }
}

/// What a contributor may show others of the files on one drive.
#[derive(Clone, Copy)]
enum Sharing {
    Nothing,
    PerFile,
    Everything,
}

/// The albums as `caller` sees them. [`Self::list`], [`Self::shared`] and
/// the `find`s are the only ways to an [`Album`]. Each starts from the
/// caller, or from the token of a public link.
pub struct Albums<'a> {
    pub state: &'a Arc<AppState>,
    pub pool: &'a PgPool,
    pub caller: Uuid,
}

fn db_error(e: sqlx::Error) -> AppError {
    AppError::internal_error(format!("photo albums: {e}"))
}

fn photo_not_found() -> AppError {
    AppError::not_found("photo not found")
}

type Row = (i64, String, String, Uuid, String, bool);

impl<'a> Albums<'a> {
    pub fn of(state: &'a Arc<AppState>, pool: &'a PgPool, caller: Uuid) -> Self {
        Self {
            state,
            pool,
            caller,
        }
    }

    async fn person(&self, id: Uuid, username: &str) -> Person {
        let uid = crate::inplace::nc_uid::resolve(Some(self.pool), id, &Arc::from(username)).await;
        let label = crate::inplace::nc_profile::display_name(Some(self.pool), id, &uid).await;
        Person {
            id,
            uid: uid.to_string(),
            label: label.to_string(),
        }
    }

    async fn albums(&self, rows: Vec<Row>, own: bool) -> Vec<Album> {
        let mut out = Vec::with_capacity(rows.len());
        for (id, name, location, owner, username, direct) in rows {
            out.push(Album {
                id,
                name,
                location,
                owner: self.person(owner, &username).await,
                via: match (own, direct) {
                    (true, _) => Via::Own,
                    (false, true) => Via::User,
                    (false, false) => Via::Group,
                },
            });
        }
        out
    }

    /// The caller's own albums.
    pub async fn list(&self) -> Result<Vec<Album>, AppError> {
        let rows = sqlx::query_as(
            "SELECT a.id, a.name, a.location, a.user_id, u.username, TRUE
               FROM inplace.nc_albums a JOIN auth.users u ON u.id = a.user_id
              WHERE a.user_id = $1 ORDER BY a.id",
        )
        .bind(self.caller)
        .fetch_all(self.pool)
        .await
        .map_err(db_error)?;
        Ok(self.albums(rows, true).await)
    }

    /// The albums the caller was let into, by name or as a group's member.
    pub async fn shared(&self) -> Result<Vec<Album>, AppError> {
        let groups: Vec<Uuid> = match self.state.subject_group_service.as_ref() {
            Some(s) => s.groups_for_user(self.caller).await?.into_iter().collect(),
            None => Vec::new(),
        };
        let rows = sqlx::query_as(
            "SELECT a.id, a.name, a.location, a.user_id, u.username,
                    bool_or(c.user_id IS NOT NULL)
               FROM inplace.nc_album_collaborators c
               JOIN inplace.nc_albums a ON a.id = c.album_id
               JOIN auth.users u ON u.id = a.user_id
              WHERE c.user_id = $1 OR c.group_id = ANY($2)
              GROUP BY a.id, u.username ORDER BY a.id",
        )
        .bind(self.caller)
        .bind(&groups)
        .fetch_all(self.pool)
        .await
        .map_err(db_error)?;
        Ok(self.albums(rows, false).await)
    }

    pub async fn find(&self, name: &str) -> Result<Option<Album>, AppError> {
        let rows = sqlx::query_as(
            "SELECT a.id, a.name, a.location, a.user_id, u.username, TRUE
               FROM inplace.nc_albums a JOIN auth.users u ON u.id = a.user_id
              WHERE a.user_id = $1 AND a.name = $2",
        )
        .bind(self.caller)
        .bind(name)
        .fetch_all(self.pool)
        .await
        .map_err(db_error)?;
        Ok(self.albums(rows, true).await.pop())
    }

    /// By the caller's name for it, `Tour (Alice)`.
    pub async fn find_shared(&self, title: &str) -> Result<Option<Album>, AppError> {
        let shared = self.shared().await?;
        Ok(shared.into_iter().find(|a| a.title() == title))
    }

    /// An album the caller sees, by its number.
    pub async fn by_id(&self, id: i64) -> Result<Album, AppError> {
        let mut all = self.list().await?;
        all.extend(self.shared().await?);
        all.into_iter()
            .find(|a| a.id == id)
            .ok_or_else(|| AppError::not_found("album not found"))
    }

    /// The album behind a public link, for a [`VISITOR`].
    pub async fn find_public(&self, token: &str) -> Result<Option<Album>, AppError> {
        // Absent when the administrator turned public links off.
        if self.state.share_service.is_none() {
            return Ok(None);
        }
        let rows = sqlx::query_as(
            "SELECT a.id, a.name, a.location, a.user_id, u.username, TRUE
               FROM inplace.nc_album_collaborators c
               JOIN inplace.nc_albums a ON a.id = c.album_id
               JOIN auth.users u ON u.id = a.user_id
              WHERE c.link_token = $1 AND u.active",
        )
        .bind(token)
        .fetch_all(self.pool)
        .await
        .map_err(db_error)?;
        Ok(self.albums(rows, false).await.pop().map(|mut album| {
            album.via = Via::Link;
            album
        }))
    }

    /// Whether the album was created; `false` when the name is taken.
    pub async fn create(&self, caller: &CurrentCaller, name: &str) -> Result<bool, AppError> {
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
    pub async fn rename(&self, album: &Album, name: &str) -> Result<bool, AppError> {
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

    /// Rename, unless an album has the name. Answers whether it was free.
    pub async fn rename_to_free(&self, album: &Album, name: &str) -> Result<bool, AppError> {
        owner_only(album)?;
        sqlx::query(
            "UPDATE inplace.nc_albums SET name = $3
              WHERE user_id = $1 AND id = $2
                AND NOT EXISTS (SELECT 1 FROM inplace.nc_albums
                                 WHERE user_id = $1 AND name = $3)",
        )
        .bind(self.caller)
        .bind(album.id)
        .bind(name)
        .execute(self.pool)
        .await
        .map(|r| r.rows_affected() == 1)
        .map_err(db_error)
    }

    pub async fn set_location(&self, album: &Album, location: &str) -> Result<(), AppError> {
        owner_only(album)?;
        sqlx::query("UPDATE inplace.nc_albums SET location = $3 WHERE user_id = $1 AND id = $2")
            .bind(self.caller)
            .bind(album.id)
            .bind(location)
            .execute(self.pool)
            .await
            .map_err(db_error)?;
        Ok(())
    }

    pub async fn delete(&self, album: &Album) -> Result<(), AppError> {
        sqlx::query("DELETE FROM inplace.nc_albums WHERE user_id = $1 AND id = $2")
            .bind(self.caller)
            .bind(album.id)
            .execute(self.pool)
            .await
            .map_err(db_error)?;
        Ok(())
    }

    /// Whether the file was added; `false` when the album has it already.
    ///
    /// Only a file the caller may share: everyone in the album will see it.
    /// Nextcloud asks for the file's owner, also where nobody else is in the
    /// album.
    pub async fn add(&self, album: &Album, file: Uuid) -> Result<bool, AppError> {
        let caller = Subject::User(self.caller);
        let authz = &self.state.authorization;
        authz
            .require(caller, Permission::Read, Resource::File(file))
            .await?;
        if !authz
            .check(caller, Permission::Share, Resource::File(file))
            .await?
        {
            tracing::info!(
                target: "audit",
                event = "photo_album.denied",
                reason = "file_not_shareable",
                caller_id = %self.caller,
                album_id = album.id,
                resource_id = %file,
                "👮🏻‍♂️ photo not put into an album: the caller may not share it",
            );
            return Err(AppError::forbidden("only your own files can be added"));
        }
        sqlx::query(
            "INSERT INTO inplace.nc_album_files (album_id, file_id, added_by)
             VALUES ($1, $2, $3) ON CONFLICT DO NOTHING",
        )
        .bind(album.id)
        .bind(file)
        .bind(self.caller)
        .execute(self.pool)
        .await
        .map(|r| r.rows_affected() == 1)
        .map_err(db_error)
    }

    pub async fn remove(&self, album: &Album, photo: &Photo) -> Result<(), AppError> {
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

    /// The files among `files` that may be shown on `by`'s authority.
    async fn shown_by(
        &self,
        by: Uuid,
        files: &HashMap<Uuid, Uuid>,
    ) -> Result<Vec<FileDto>, AppError> {
        let ids: Vec<String> = files.keys().map(Uuid::to_string).collect();
        let mut readable = self
            .state
            .applications
            .file_retrieval_service
            .get_files_by_ids_with_perms(&ids, by)
            .await?;
        if by == self.caller {
            return Ok(readable);
        }
        let authz = &self.state.authorization;
        let by = Subject::User(by);
        let mut drives: HashMap<Uuid, Sharing> = HashMap::new();
        let mut kept = Vec::with_capacity(readable.len());
        for file in readable.drain(..) {
            let Ok(id) = Uuid::parse_str(&file.id) else {
                continue;
            };
            let Some(drive) = files.get(&id).copied() else {
                continue;
            };
            let sharing = match drives.get(&drive) {
                Some(known) => *known,
                None => {
                    let known = self.sharing_from(by, drive, id).await?;
                    drives.insert(drive, known);
                    known
                }
            };
            let shown = match sharing {
                Sharing::Nothing => false,
                Sharing::Everything => true,
                Sharing::PerFile => {
                    authz
                        .check(by, Permission::Share, Resource::File(id))
                        .await?
                }
            };
            if shown {
                kept.push(file);
            }
        }
        Ok(kept)
    }

    /// What `by` may show the caller of the files on `drive`, `file` being
    /// one of them.
    async fn sharing_from(
        &self,
        by: Subject,
        drive: Uuid,
        file: Uuid,
    ) -> Result<Sharing, AppError> {
        let Ok(policies) = self.state.drive_repo.get_policies_for_file(file).await else {
            return Ok(Sharing::Nothing);
        };
        // An album's link has no password and no end.
        let closed = policies.forbid_sharing
            || (self.caller == VISITOR
                && (policies.forbid_public_links
                    || policies.require_public_link_password
                    || policies.max_public_link_days.is_some()));
        if closed {
            return Ok(Sharing::Nothing);
        }
        // Whoever may share a drive may share every file on it, so a whole
        // album is usually one question.
        let whole = self
            .state
            .authorization
            .check(by, Permission::Share, Resource::Drive(drive))
            .await?;
        Ok(if whole {
            Sharing::Everything
        } else {
            Sharing::PerFile
        })
    }

    /// The photos of each album, in the order they were added.
    pub async fn photos(
        &self,
        albums: &[Album],
    ) -> Result<HashMap<i64, Vec<Arc<Photo>>>, AppError> {
        self.photos_among(albums, None).await
    }

    /// The numbers clients know files by, and the ones the caller likes.
    async fn known(
        &self,
        files: impl Iterator<Item = &FileDto>,
    ) -> (HashMap<Uuid, i64>, HashSet<String>) {
        let unique: HashSet<&str> = files.map(|f| f.id.as_str()).collect();
        let refs: Vec<&str> = unique.into_iter().collect();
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
        (nc_ids, favorites)
    }

    /// Photos the caller can read, outside any album, in the order given.
    pub async fn own_photos(&self, facts: &[Facts]) -> Result<Vec<Photo>, AppError> {
        let ids: Vec<String> = facts.iter().map(|f| f.file_id.to_string()).collect();
        let service = &self.state.applications.file_retrieval_service;
        let files = service
            .get_files_by_ids_with_perms(&ids, self.caller)
            .await?;
        let files = crate::inplace::nc_etags::keep(self.state, files).await;
        let (nc_ids, favorites) = self.known(files.iter()).await;
        let mut files: HashMap<String, FileDto> =
            files.into_iter().map(|f| (f.id.clone(), f)).collect();
        Ok(facts
            .iter()
            .zip(&ids)
            .filter_map(|(facts, id)| {
                let file = files.remove(id)?;
                Some(Photo {
                    by: self.caller,
                    nc_id: *nc_ids.get(&facts.file_id)?,
                    favorite: favorites.contains(id),
                    taken: facts.taken(&file),
                    size: facts.size(),
                    preview: facts.preview || previews::has(&file.mime_type, &file.name, file.size),
                    file,
                })
            })
            .collect())
    }

    /// [`Self::photos`], or only `file` where the albums have it.
    async fn photos_among(
        &self,
        albums: &[Album],
        file: Option<Uuid>,
    ) -> Result<HashMap<i64, Vec<Arc<Photo>>>, AppError> {
        #[derive(sqlx::FromRow)]
        struct Entry {
            album_id: i64,
            added_by: Uuid,
            drive_id: Uuid,
            #[sqlx(flatten)]
            facts: Facts,
        }
        let ids: Vec<i64> = albums.iter().map(|a| a.id).collect();
        let entries: Vec<Entry> = sqlx::query_as(&format!(
            "SELECT e.album_id, e.file_id, COALESCE(e.added_by, a.user_id) AS added_by,
                    f.drive_id, {COLUMNS}
               FROM inplace.nc_album_files e
               JOIN inplace.nc_albums a ON a.id = e.album_id
               JOIN storage.files f ON f.id = e.file_id
               {JOINS}
              WHERE e.album_id = ANY($1) AND ($2::uuid IS NULL OR e.file_id = $2)
              ORDER BY e.added_at, e.file_id"
        ))
        .bind(&ids)
        .bind(file)
        .fetch_all(self.pool)
        .await
        .map_err(db_error)?;
        // Contributor → file → drive.
        let mut added: HashMap<Uuid, HashMap<Uuid, Uuid>> = HashMap::new();
        for e in &entries {
            added
                .entry(e.added_by)
                .or_default()
                .insert(e.facts.file_id, e.drive_id);
        }
        let mut files: HashMap<(Uuid, Uuid), FileDto> = HashMap::new();
        for (by, wanted) in &added {
            let shown = self.shown_by(*by, wanted).await?;
            let shown = crate::inplace::nc_etags::keep(self.state, shown).await;
            files.extend(
                shown
                    .into_iter()
                    .filter_map(|f| Some(((*by, Uuid::parse_str(&f.id).ok()?), f))),
            );
        }
        let (nc_ids, favorites) = self.known(files.values()).await;
        let mut photos: HashMap<(Uuid, Uuid), Arc<Photo>> = HashMap::new();
        let mut out: HashMap<i64, Vec<Arc<Photo>>> = HashMap::new();
        for e in entries {
            let key = (e.added_by, e.facts.file_id);
            let photo = match photos.get(&key) {
                Some(p) => p.clone(),
                None => {
                    let (Some(file), Some(nc_id)) =
                        (files.remove(&key), nc_ids.get(&e.facts.file_id))
                    else {
                        continue;
                    };
                    let photo = Arc::new(Photo {
                        by: e.added_by,
                        nc_id: *nc_id,
                        favorite: favorites.contains(&file.id),
                        taken: e.facts.taken(&file),
                        size: e.facts.size(),
                        preview: e.facts.preview
                            || previews::has(&file.mime_type, &file.name, file.size),
                        file,
                    });
                    photos.insert(key, photo.clone());
                    photo
                }
            };
            out.entry(e.album_id).or_default().push(photo);
        }
        Ok(out)
    }

    pub async fn photos_of(&self, album: &Album) -> Result<Vec<Arc<Photo>>, AppError> {
        let mut all = self.photos(std::slice::from_ref(album)).await?;
        Ok(all.remove(&album.id).unwrap_or_default())
    }

    pub async fn photo(&self, album: &Album, segment: &str) -> Result<Arc<Photo>, AppError> {
        // The number is the identity. The name may have changed since the
        // client listed the album.
        let id: i64 = segment
            .split_once('-')
            .and_then(|(id, _)| id.parse().ok())
            .ok_or_else(photo_not_found)?;
        self.photo_by_id(album, id).await
    }

    /// By the number clients know the file by.
    pub async fn photo_by_id(&self, album: &Album, id: i64) -> Result<Arc<Photo>, AppError> {
        let nc = self.state.nextcloud.as_ref().ok_or_else(photo_not_found)?;
        let file = nc.file_ids.get_oxicloud_id(id).await;
        let file = file
            .ok()
            .and_then(|file| Uuid::parse_str(&file).ok())
            .ok_or_else(photo_not_found)?;
        self.photo_of_file(album, file).await
    }

    pub async fn photo_of_file(&self, album: &Album, file: Uuid) -> Result<Arc<Photo>, AppError> {
        self.photos_among(std::slice::from_ref(album), Some(file))
            .await?
            .remove(&album.id)
            .and_then(|mut photos| photos.pop())
            .ok_or_else(photo_not_found)
    }

    pub async fn set_favorite(&self, photo: &Photo, on: bool) -> Result<(), AppError> {
        if photo.by != self.caller {
            return Err(AppError::forbidden(
                "only the owner can favorite its photos",
            ));
        }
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

    /// Who added `file` to an album the caller sees, if it shows there.
    pub async fn contributor(&self, file: Uuid) -> Result<Option<Uuid>, AppError> {
        let mut albums = self.list().await?;
        albums.extend(self.shared().await?);
        Ok(self
            .photos_among(&albums, Some(file))
            .await?
            .into_values()
            .flatten()
            .next()
            .map(|p| p.by))
    }

    /// Whom the album is shared with. Empty for anyone but the owner.
    pub async fn collaborators(
        &self,
        albums: &[Album],
    ) -> Result<HashMap<i64, Vec<Collaborator>>, AppError> {
        #[derive(sqlx::FromRow)]
        struct Entry {
            album_id: i64,
            user_id: Option<Uuid>,
            username: Option<String>,
            group_id: Option<Uuid>,
            group_name: Option<String>,
            link_token: Option<String>,
        }
        let ids: Vec<i64> = albums
            .iter()
            .filter(|a| a.via == Via::Own)
            .map(|a| a.id)
            .collect();
        let entries: Vec<Entry> = sqlx::query_as(
            "SELECT c.album_id, c.user_id, u.username, c.group_id, g.name::text AS group_name,
                    c.link_token
               FROM inplace.nc_album_collaborators c
               LEFT JOIN auth.users u ON u.id = c.user_id
               LEFT JOIN auth.subject_groups g ON g.id = c.group_id
              WHERE c.album_id = ANY($1) ORDER BY c.id",
        )
        .bind(&ids)
        .fetch_all(self.pool)
        .await
        .map_err(db_error)?;
        let mut out: HashMap<i64, Vec<Collaborator>> = HashMap::new();
        for e in entries {
            let one = match (e.user_id, e.group_id, e.link_token) {
                (Some(id), ..) => {
                    let person = self.person(id, &e.username.unwrap_or_default()).await;
                    Collaborator {
                        who: Who::User(id),
                        id: person.uid,
                        label: person.label,
                    }
                }
                (_, Some(id), _) => {
                    let name = e.group_name.unwrap_or_default();
                    Collaborator {
                        who: Who::Group(id),
                        id: name.clone(),
                        label: name,
                    }
                }
                (.., Some(token)) => Collaborator {
                    who: Who::Link(token.clone()),
                    id: token,
                    label: "Public link".into(),
                },
                _ => continue,
            };
            out.entry(e.album_id).or_default().push(one);
        }
        Ok(out)
    }

    async fn resolve(&self, wanted: &Wanted) -> Result<Who, AppError> {
        let unknown = || AppError::bad_request("unknown collaborator");
        match wanted.kind {
            USER => {
                let users = self.state.auth_service.as_ref().ok_or_else(unknown)?;
                // Upstream's lookup decides whom the caller may know about,
                // and writes the audit line.
                let users = &users.auth_application_service;
                let expose = self.state.core.config.features.expose_system_users;
                let user = match wanted.uuid {
                    Some(id) => {
                        users
                            .get_user_profile(self.caller, id, expose, self.pool)
                            .await
                    }
                    None => {
                        let name = wanted.id.to_ascii_lowercase();
                        users
                            .get_user_profile_by_username_with_perms(
                                self.caller,
                                &name,
                                expose,
                                self.pool,
                            )
                            .await
                    }
                }
                .map_err(|_| unknown())?;
                // An external has no photos view.
                if user.is_external {
                    return Err(unknown());
                }
                Uuid::parse_str(&user.id)
                    .map(Who::User)
                    .map_err(|_| unknown())
            }
            GROUP => sqlx::query_scalar(
                "SELECT id FROM auth.subject_groups
                  WHERE CASE WHEN $2::uuid IS NULL THEN name = $1::citext ELSE id = $2 END
                    AND NOT is_virtual",
            )
            .bind(&wanted.id)
            .bind(wanted.uuid)
            .fetch_optional(self.pool)
            .await
            .map_err(db_error)?
            .map(Who::Group)
            .ok_or_else(unknown),
            LINK if self.state.share_service.is_none() => {
                tracing::info!(
                    target: "audit",
                    event = "photo_album.denied",
                    reason = "public_links_disabled",
                    caller_id = %self.caller,
                    "👮🏻‍♂️ no public link to an album: the server has them turned off",
                );
                Err(AppError::forbidden("public links are turned off"))
            }
            // The server chooses the token, whatever the client sent.
            LINK => Ok(Who::Link(Uuid::new_v4().simple().to_string())),
            _ => Err(AppError::bad_request("unknown type of collaborator")),
        }
    }

    /// Share the caller's album with exactly these. An account that is no
    /// longer named takes its photos along; what a group's members added
    /// stays. Both as in Nextcloud.
    pub async fn set_collaborators(
        &self,
        album: &Album,
        wanted: &[Wanted],
    ) -> Result<(), AppError> {
        owner_only(album)?;
        let mut all = self.collaborators(std::slice::from_ref(album)).await?;
        let current = all.remove(&album.id).unwrap_or_default();
        let mut keep: HashSet<Who> = HashSet::new();
        for w in wanted {
            // Who is in stays in, visible to the caller today or not.
            let known = current.iter().find(|c| c.is(w));
            if w.kind == LINK && keep.iter().any(|who| matches!(who, Who::Link(_))) {
                continue;
            }
            keep.insert(match known {
                Some(c) => c.who.clone(),
                None => self.resolve(w).await?,
            });
        }
        let mut tx = self.pool.begin().await.map_err(db_error)?;
        for gone in current.iter().filter(|c| !keep.contains(&c.who)) {
            let (user, group, link) = match &gone.who {
                Who::User(id) => (Some(*id), None, None),
                Who::Group(id) => (None, Some(*id), None),
                Who::Link(token) => (None, None, Some(token.as_str())),
            };
            sqlx::query(
                "DELETE FROM inplace.nc_album_collaborators
                  WHERE album_id = $1 AND (user_id = $2 OR group_id = $3 OR link_token = $4)",
            )
            .bind(album.id)
            .bind(user)
            .bind(group)
            .bind(link)
            .execute(&mut *tx)
            .await
            .map_err(db_error)?;
            if let Some(user) = user {
                take_photos_along(&mut tx, album, user).await?;
            }
        }
        for who in keep {
            let (user, group, link) = match who {
                Who::User(id) => (Some(id), None, None),
                Who::Group(id) => (None, Some(id), None),
                Who::Link(token) => (None, None, Some(token)),
            };
            sqlx::query(
                "INSERT INTO inplace.nc_album_collaborators
                        (album_id, user_id, group_id, link_token)
                 VALUES ($1, $2, $3, $4) ON CONFLICT DO NOTHING",
            )
            .bind(album.id)
            .bind(user)
            .bind(group)
            .bind(link)
            .execute(&mut *tx)
            .await
            .map_err(db_error)?;
        }
        tx.commit().await.map_err(db_error)
    }

    /// Leave an album of someone else's, with the photos one added. A member
    /// of a group stays in, as in Nextcloud: the share is the group's.
    pub async fn leave(&self, album: &Album) -> Result<(), AppError> {
        let mut tx = self.pool.begin().await.map_err(db_error)?;
        sqlx::query(
            "DELETE FROM inplace.nc_album_collaborators WHERE album_id = $1 AND user_id = $2",
        )
        .bind(album.id)
        .bind(self.caller)
        .execute(&mut *tx)
        .await
        .map_err(db_error)?;
        take_photos_along(&mut tx, album, self.caller).await?;
        tx.commit().await.map_err(db_error)
    }
}

fn owner_only(album: &Album) -> Result<(), AppError> {
    if album.is_own() {
        Ok(())
    } else {
        Err(AppError::forbidden("the album is someone else's"))
    }
}

/// Remove what `user`, who leaves the album, had added to it. The owner's
/// own photos stay, whoever the owner shared the album with.
async fn take_photos_along(
    tx: &mut sqlx::PgConnection,
    album: &Album,
    user: Uuid,
) -> Result<(), AppError> {
    if user == album.owner.id {
        return Ok(());
    }
    sqlx::query("DELETE FROM inplace.nc_album_files WHERE album_id = $1 AND added_by = $2")
        .bind(album.id)
        .bind(user)
        .execute(tx)
        .await
        .map_err(db_error)?;
    Ok(())
}
