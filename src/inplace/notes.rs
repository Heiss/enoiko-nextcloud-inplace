//! The Nextcloud Notes app's API v1 (`/index.php/apps/notes/api/v1/`).
//!
//! Notes for Android, Notes for iOS and the desktop Notes apps sync through
//! this API rather than WebDAV. As in Nextcloud, a note IS a file: a
//! `<title><suffix>` file in the user's notes folder (`Notes/` by default),
//! a subfolder path is its category, and the note id is the file's
//! Nextcloud file id. Nothing about a note is stored apart from the file,
//! so a note edited over WebDAV, in the web UI or through this API is the
//! same note.
//!
//! Reads go through upstream's services with the caller's permissions
//! (`*_with_perms`); writes are handed to upstream's Nextcloud WebDAV
//! handler as the equivalent `PUT` / `MKCOL` / `MOVE` / `DELETE`, so
//! quota, locks, the content store and authorization stay in one place.
//!
//! The per-user app settings (notes folder, file suffix, …) are the only
//! state of their own, in `inplace.nc_notes_settings` (layer schema step 4).

use std::collections::HashSet;
use std::sync::Arc;

use axum::{
    Json, Router,
    body::Body,
    extract::{Path, Query, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    middleware,
    response::{IntoResponse, Response},
    routing::get,
};
use futures::{StreamExt, TryStreamExt};
use md5::{Digest, Md5};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

use super::dav::delegate;
use super::files;
use crate::application::dtos::file_dto::FileDto;
use crate::application::ports::favorites_ports::FavoritesUseCase;
use crate::application::ports::file_ports::FileRetrievalUseCase;
use crate::application::ports::folder_ports::FolderUseCase;
use crate::application::ports::scope_ports::{Access, Condition, Op, Scope};
use crate::application::services::scope_table::{PolicyRegistry, Site};
use crate::common::di::AppState;
use crate::domain::services::authorization::Subject;
use crate::interfaces::errors::AppError;
use crate::interfaces::nextcloud::basic_auth_middleware::basic_auth_middleware;
use crate::interfaces::nextcloud::session::SharedNcSession;
use crate::interfaces::nextcloud::webdav_handler::nc_to_internal_path;

const NOTES: &str = "/index.php/apps/notes/api/v1/notes";
const NOTE: &str = "/index.php/apps/notes/api/v1/notes/{id}";
const SETTINGS: &str = "/index.php/apps/notes/api/v1/settings";

/// Listing page size, as upstream's PROPFIND uses.
const BATCH: usize = 500;
/// Notes whose content is read at once while listing.
const READ_CONCURRENCY: usize = 8;
/// Category nesting followed while listing (Nextcloud has no limit; a
/// bound keeps a pathological tree from running unbounded).
const MAX_DEPTH: usize = 32;
/// Longest title kept, as the Notes app does.
const MAX_TITLE: usize = 100;

// ───────────────────────────── routes ──────────────────────────────

/// Routes of the Notes API, authenticated like the rest of the Nextcloud
/// surface (app passwords via Basic auth) and run through the policy gate.
pub fn routes(state: Arc<AppState>) -> Router<Arc<AppState>> {
    Router::new()
        .route(NOTES, get(list).post(create))
        .route(NOTE, get(fetch).put(update).delete(remove))
        .route(SETTINGS, get(settings_get).put(settings_put))
        .route_layer(middleware::from_fn_with_state(
            state.clone(),
            crate::interfaces::middleware::policy::policy_gate_layer,
        ))
        .layer(middleware::from_fn_with_state(state, basic_auth_middleware))
}

/// Notes are files, so the API needs the `files` area: read to list and
/// fetch, write to change anything — settings included, since they decide
/// where notes are written.
const POLICIES: [(&str, &str, Access); 7] = [
    ("GET", NOTES, Access::ReadOnly),
    ("POST", NOTES, Access::ReadWrite),
    ("GET", NOTE, Access::ReadOnly),
    ("PUT", NOTE, Access::ReadWrite),
    ("DELETE", NOTE, Access::ReadWrite),
    ("GET", SETTINGS, Access::ReadOnly),
    ("PUT", SETTINGS, Access::ReadWrite),
];

pub fn declare_policies(reg: &mut PolicyRegistry) {
    for (method, path, access) in POLICIES {
        reg.declare(
            Site::Exact(Op::Rest(method, path)),
            vec![Condition::scope(Scope::Files, access)],
        );
    }
}

pub fn non_spec_ops() -> Vec<Op> {
    POLICIES
        .iter()
        .map(|(method, path, _)| Op::Rest(method, path))
        .collect()
}

// ───────────────────────────── settings ────────────────────────────

/// A longer file is no note: the list sends the content of every note, from
/// memory. Cutting it short instead would lose the rest when a client saves.
const MAX_NOTE: u64 = 16 * 1024 * 1024;

/// The Notes app's per-user settings, with its defaults.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Settings {
    pub notes_path: String,
    pub file_suffix: String,
    pub note_mode: String,
    pub load_recent_on_start_up: bool,
    pub show_hidden: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            notes_path: "Notes".into(),
            file_suffix: ".md".into(),
            note_mode: "rich".into(),
            load_recent_on_start_up: true,
            show_hidden: false,
        }
    }
}

impl Settings {
    /// Apply the keys of `patch` that are present, validating each.
    fn merge(&mut self, patch: &Value) -> Result<(), AppError> {
        let Some(obj) = patch.as_object() else {
            return Err(AppError::bad_request("settings must be a JSON object"));
        };
        let text = |k: &str| obj.get(k).and_then(Value::as_str);
        let flag = |k: &str| obj.get(k).and_then(Value::as_bool);
        if let Some(p) = text("notesPath") {
            self.notes_path =
                clean_folder_path(p).ok_or_else(|| AppError::bad_request("invalid notesPath"))?;
        }
        if let Some(s) = text("fileSuffix") {
            if !valid_suffix(s) {
                return Err(AppError::bad_request("invalid fileSuffix"));
            }
            self.file_suffix = s.to_owned();
        }
        if let Some(m) = text("noteMode") {
            if !matches!(m, "rich" | "edit" | "preview") {
                return Err(AppError::bad_request("invalid noteMode"));
            }
            self.note_mode = m.to_owned();
        }
        if let Some(b) = flag("loadRecentOnStartUp") {
            self.load_recent_on_start_up = b;
        }
        if let Some(b) = flag("showHidden") {
            self.show_hidden = b;
        }
        Ok(())
    }
}

/// `.md`, `.txt`, or a custom `.<alnum>` suffix of up to 10 characters.
fn valid_suffix(s: &str) -> bool {
    s.strip_prefix('.').is_some_and(|ext| {
        !ext.is_empty() && ext.len() <= 10 && ext.chars().all(|c| c.is_ascii_alphanumeric())
    })
}

async fn load_settings(state: &AppState, user_id: Uuid) -> Result<Settings, AppError> {
    let Some(pool) = state.db_pool.as_deref() else {
        return Ok(Settings::default());
    };
    let row: Option<Value> =
        sqlx::query_scalar("SELECT settings FROM inplace.nc_notes_settings WHERE user_id = $1")
            .bind(user_id)
            .fetch_optional(pool)
            .await
            .map_err(|e| AppError::internal_error(format!("notes settings: {e}")))?;
    let mut settings = Settings::default();
    if let Some(stored) = row {
        // Stored values were validated on the way in; a row a later
        // release no longer accepts falls back to the defaults key by key.
        let _ = settings.merge(&stored);
    }
    Ok(settings)
}

async fn settings_get(
    State(state): State<Arc<AppState>>,
    session: SharedNcSession,
) -> Result<Json<Settings>, AppError> {
    Ok(Json(load_settings(&state, session.user.id).await?))
}

async fn settings_put(
    State(state): State<Arc<AppState>>,
    session: SharedNcSession,
    Json(patch): Json<Value>,
) -> Result<Json<Settings>, AppError> {
    let mut settings = load_settings(&state, session.user.id).await?;
    settings.merge(&patch)?;
    let pool = state
        .db_pool
        .as_deref()
        .ok_or_else(|| AppError::internal_error("no database"))?;
    save_settings(pool, session.user.id, &settings)
        .await
        .map_err(|e| AppError::internal_error(format!("notes settings: {e}")))?;
    Ok(Json(settings))
}

/// Take over the settings Nextcloud stored for an account. `false`: some of
/// them are not valid here.
pub(in crate::inplace) async fn adopt_settings(
    pool: &sqlx::PgPool,
    user: Uuid,
    stored: &Value,
) -> Result<bool, sqlx::Error> {
    let mut settings = Settings::default();
    let whole = settings.merge(stored).is_ok();
    save_settings(pool, user, &settings).await?;
    Ok(whole)
}

async fn save_settings(
    pool: &sqlx::PgPool,
    user: Uuid,
    settings: &Settings,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO inplace.nc_notes_settings (user_id, settings) VALUES ($1, $2)
         ON CONFLICT (user_id) DO UPDATE SET settings = EXCLUDED.settings, updated_at = now()",
    )
    .bind(user)
    .bind(serde_json::to_value(settings).unwrap_or_default())
    .execute(pool)
    .await?;
    Ok(())
}

// ───────────────────────────── names ───────────────────────────────

/// A title or category segment as the Notes app stores it: the characters
/// a file name cannot hold removed, no leading dots, trimmed.
fn clean_segment(s: &str) -> String {
    let kept: String = s
        .chars()
        .filter(|c| {
            !matches!(c, '*' | '|' | '/' | '\\' | ':' | '"' | '<' | '>' | '?') && !c.is_control()
        })
        .collect();
    kept.trim().trim_start_matches('.').trim().to_owned()
}

/// A title for a file name: cleaned, at most [`MAX_TITLE`] characters;
/// derived from the content's first line when empty, as Nextcloud does.
fn clean_title(title: &str, content: &str) -> String {
    let mut t = clean_segment(title);
    if t.is_empty() {
        let first = content
            .lines()
            .map(|l| l.trim_start_matches(['#', '*', '-', '>', ' ', '\t']))
            .find(|l| !l.trim().is_empty())
            .unwrap_or("");
        t = clean_segment(first);
    }
    if t.is_empty() {
        t = "New note".into();
    }
    t.chars()
        .take(MAX_TITLE)
        .collect::<String>()
        .trim()
        .to_owned()
}

/// A category (`a/b`) as folder segments, each cleaned, empties dropped.
fn clean_category(category: &str) -> Vec<String> {
    category
        .split('/')
        .map(clean_segment)
        .filter(|s| !s.is_empty())
        .collect()
}

/// The notes folder setting as a relative path; `None` when nothing is left.
fn clean_folder_path(p: &str) -> Option<String> {
    let segs = clean_category(p);
    (!segs.is_empty()).then(|| segs.join("/"))
}

/// The title of a note file, or `None` when the name does not end in the
/// suffix (Nextcloud lists `.md` and `.txt` notes whatever the setting).
fn title_of(name: &str, suffix: &str) -> Option<String> {
    [suffix, ".md", ".txt"]
        .iter()
        .find_map(|s| name.strip_suffix(s))
        .filter(|t| !t.is_empty())
        .map(str::to_owned)
}

// ───────────────────────────── notes ───────────────────────────────

#[derive(Debug, Clone, Serialize)]
pub struct Note {
    pub id: i64,
    pub etag: String,
    pub readonly: bool,
    pub modified: i64,
    pub title: String,
    pub category: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content: Option<String>,
    pub favorite: bool,
}

impl Note {
    /// Nextcloud's note ETag: a hash over everything a client shows, so a
    /// rename or a favorite toggle changes it as an edit does.
    fn compute_etag(&mut self, content_etag: &str) {
        let mut h = Md5::new();
        for part in [
            content_etag,
            &self.title,
            &self.category,
            if self.favorite { "1" } else { "0" },
            &self.modified.to_string(),
        ] {
            h.update(part.as_bytes());
            h.update([0]);
        }
        self.etag = hex::encode(h.finalize());
    }

    /// The JSON of the note with the fields in `exclude` left out.
    fn to_json(&self, exclude: &HashSet<String>) -> Value {
        let mut v = serde_json::to_value(self).unwrap_or_default();
        if let Some(obj) = v.as_object_mut() {
            obj.retain(|k, _| k == "id" || !exclude.contains(k));
        }
        v
    }
}

/// A note file found under the notes folder.
struct Found {
    file: FileDto,
    /// Folder segments below the notes folder.
    category: Vec<String>,
    title: String,
}

/// What a request needs to address the user's notes.
struct Ctx {
    state: Arc<AppState>,
    session: SharedNcSession,
    settings: Settings,
}

impl Ctx {
    async fn new(state: Arc<AppState>, session: SharedNcSession) -> Result<Self, AppError> {
        let settings = load_settings(&state, session.user.id).await?;
        Ok(Self {
            state,
            session,
            settings,
        })
    }

    fn user(&self) -> Uuid {
        self.session.user.id
    }

    /// The path of a note relative to the session's root.
    fn subpath(&self, category: &[String], file_name: &str) -> String {
        let mut p = self.settings.notes_path.clone();
        for c in category {
            p.push('/');
            p.push_str(c);
        }
        p.push('/');
        p.push_str(file_name);
        p
    }

    /// Every note, walking the notes folder and its subfolders.
    async fn walk(&self, only_category: Option<&[String]>) -> Result<Vec<Found>, AppError> {
        let chroot = self.session.require_chroot()?;
        let root_path = nc_to_internal_path(chroot, &self.settings.notes_path)?;
        let folders = &self.state.applications.folder_service;
        // No notes folder yet: no notes (Nextcloud creates it on first
        // write; a read creates nothing here).
        let Ok(root) = folders
            .get_folder_by_path(&root_path, chroot.drive_id)
            .await
        else {
            return Ok(Vec::new());
        };
        let mut found = Vec::new();
        let mut queue = vec![(root.id.clone(), Vec::<String>::new())];
        while let Some((folder_id, category)) = queue.pop() {
            let wanted = only_category.is_none_or(|c| c == category.as_slice());
            if wanted {
                self.files_in(&folder_id, &category, &mut found).await?;
            }
            if category.len() >= MAX_DEPTH {
                continue;
            }
            let mut after: Option<String> = None;
            loop {
                let batch = folders
                    .list_folders_batch_with_perms(
                        Some(&folder_id),
                        self.user(),
                        after.as_deref(),
                        BATCH,
                    )
                    .await?;
                let Some(last) = batch.last() else { break };
                after = Some(last.name.clone());
                for f in batch {
                    if f.name.starts_with('.') && !self.settings.show_hidden {
                        continue;
                    }
                    let mut sub = category.clone();
                    sub.push(f.name.clone());
                    if only_category.is_none_or(|c| c.starts_with(&sub)) {
                        queue.push((f.id.clone(), sub));
                    }
                }
            }
        }
        Ok(found)
    }

    async fn files_in(
        &self,
        folder_id: &str,
        category: &[String],
        out: &mut Vec<Found>,
    ) -> Result<(), AppError> {
        let files = &self.state.applications.file_retrieval_service;
        let mut after: Option<String> = None;
        loop {
            let batch = files
                .list_files_batch_with_perms(
                    Some(folder_id),
                    self.user(),
                    after.as_deref(),
                    BATCH as i64,
                )
                .await?;
            let Some(last) = batch.last() else { break };
            after = Some(last.name.clone());
            for file in batch {
                if file.name.starts_with('.') && !self.settings.show_hidden {
                    continue;
                }
                if file.size > MAX_NOTE {
                    continue;
                }
                if let Some(title) = title_of(&file.name, &self.settings.file_suffix) {
                    out.push(Found {
                        file,
                        category: category.to_vec(),
                        title,
                    });
                }
            }
        }
        Ok(())
    }

    /// The note with Nextcloud file id `id`, if it is one of the caller's
    /// notes (a file in the notes tree the caller may read).
    async fn find(&self, id: i64) -> Result<Found, AppError> {
        let not_found = || AppError::not_found("note not found");
        let nc = self.state.nextcloud.as_ref().ok_or_else(not_found)?;
        let file_id = nc
            .file_ids
            .get_oxicloud_id(id)
            .await
            .map_err(|_| not_found())?;
        let file = self
            .state
            .applications
            .file_retrieval_service
            .get_file_with_perms(&file_id, Subject::User(self.user()))
            .await
            .map_err(|_| not_found())?;
        if file.size > MAX_NOTE {
            return Err(not_found());
        }
        let chroot = self.session.require_chroot()?;
        let root = nc_to_internal_path(chroot, &self.settings.notes_path)?;
        let rel = file
            .path
            .trim_start_matches('/')
            .strip_prefix(root.as_str())
            .and_then(|r| r.strip_prefix('/'))
            .ok_or_else(not_found)?;
        let mut segs: Vec<String> = rel.split('/').map(str::to_owned).collect();
        segs.pop(); // the file name
        let title = title_of(&file.name, &self.settings.file_suffix).ok_or_else(not_found)?;
        Ok(Found {
            file,
            category: segs,
            title,
        })
    }

    async fn content(&self, file_id: &str) -> Result<String, AppError> {
        let stream = self
            .state
            .applications
            .file_retrieval_service
            .get_file_range_stream_with_perms(file_id, Subject::User(self.user()), 0, None)
            .await?;
        let chunks: Vec<bytes::Bytes> = Box::into_pin(stream)
            .try_collect()
            .await
            .map_err(|e| AppError::internal_error(format!("note content: {e}")))?;
        Ok(String::from_utf8_lossy(&chunks.concat()).into_owned())
    }

    async fn favorites(&self, ids: &[&str]) -> HashSet<String> {
        let Some(fav) = self.state.favorites_service.as_ref() else {
            return HashSet::new();
        };
        let items: Vec<(&str, &str)> = ids.iter().map(|id| (*id, "file")).collect();
        fav.batch_check_favorites(self.user(), &items)
            .await
            .unwrap_or_default()
    }

    async fn set_favorite(&self, file_id: &str, on: bool) -> Result<(), AppError> {
        let Some(fav) = self.state.favorites_service.as_ref() else {
            return Ok(());
        };
        let r = if on {
            fav.add_to_favorites(self.user(), file_id, "file").await
        } else {
            fav.remove_from_favorites(self.user(), file_id, "file")
                .await
                .map(|_| ())
        };
        r.map_err(|e| AppError::internal_error(format!("favorite: {e}")))
    }

    /// Notes for `found`, content read unless `with_content` is false.
    async fn notes(&self, found: Vec<Found>, with_content: bool) -> Result<Vec<Note>, AppError> {
        let ids: Vec<&str> = found.iter().map(|f| f.file.id.as_str()).collect();
        let favs = self.favorites(&ids).await;
        let nc_ids = match self.state.nextcloud.as_ref() {
            Some(nc) => nc
                .file_ids
                .get_or_create_file_ids(&ids)
                .await
                .unwrap_or_default(),
            None => Default::default(),
        };
        futures::stream::iter(found)
            .map(|f| {
                let fav = favs.contains(&f.file.id);
                let nc_id = Uuid::parse_str(&f.file.id)
                    .ok()
                    .and_then(|u| nc_ids.get(&u).copied());
                async move {
                    let Some(id) = nc_id else {
                        return Ok(None);
                    };
                    let content = if with_content {
                        Some(self.content(&f.file.id).await?)
                    } else {
                        None
                    };
                    let mut note = Note {
                        id,
                        etag: String::new(),
                        readonly: false,
                        modified: f.file.modified_at.timestamp(),
                        title: f.title,
                        category: f.category.join("/"),
                        content,
                        favorite: fav,
                    };
                    note.compute_etag(&f.file.etag);
                    Ok::<_, AppError>(Some(note))
                }
            })
            .buffered(READ_CONCURRENCY)
            .try_filter_map(|n| async move { Ok(n) })
            .try_collect()
            .await
    }

    async fn note(&self, found: Found) -> Result<Note, AppError> {
        self.notes(vec![found], true)
            .await?
            .pop()
            .ok_or_else(|| AppError::not_found("note not found"))
    }

    /// Run a WebDAV request on the session's file tree through upstream's
    /// Nextcloud handler.
    async fn dav(
        &self,
        method: &str,
        subpath: &str,
        headers: &[(&str, String)],
        body: Body,
    ) -> Result<Response, AppError> {
        files::own_dav(&self.state, &self.session, method, subpath, headers, body).await
    }

    /// Create the notes folder and `category` below it where missing.
    async fn ensure_folders(&self, category: &[String]) -> Result<(), AppError> {
        let notes = self.settings.notes_path.split('/');
        let path: Vec<&str> = notes.chain(category.iter().map(String::as_str)).collect();
        files::ensure_folders(&self.state, &self.session, &path).await
    }

    /// Whether `subpath` names an existing file.
    async fn exists(&self, subpath: &str) -> Result<bool, AppError> {
        let chroot = self.session.require_chroot()?;
        let internal = nc_to_internal_path(chroot, subpath)?;
        Ok(self
            .state
            .applications
            .file_retrieval_service
            .get_file_by_path(&internal, chroot.drive_id)
            .await
            .is_ok())
    }

    /// A free file name for `title` in `category`: `Title.md`, then
    /// `Title (2).md`, … as Nextcloud numbers a clash. `keep` is the note's
    /// own current path, which does not count as a clash.
    async fn free_name(
        &self,
        category: &[String],
        title: &str,
        keep: Option<&str>,
    ) -> Result<(String, String), AppError> {
        let suffix = &self.settings.file_suffix;
        for n in 1..1000 {
            let t = if n == 1 {
                title.to_owned()
            } else {
                format!("{title} ({n})")
            };
            let sub = self.subpath(category, &format!("{t}{suffix}"));
            if Some(sub.as_str()) == keep || !self.exists(&sub).await? {
                return Ok((t, sub));
            }
        }
        Err(AppError::conflict("no free note name"))
    }

    async fn put_content(
        &self,
        subpath: &str,
        content: String,
        modified: Option<i64>,
    ) -> Result<(), AppError> {
        let mut headers = vec![("content-type", "text/markdown".to_owned())];
        if let Some(m) = modified.filter(|m| *m > 0) {
            headers.push(("x-oc-mtime", m.to_string()));
        }
        let r = self
            .dav("PUT", subpath, &headers, Body::from(content))
            .await?;
        if !r.status().is_success() {
            return Err(files::write_refused(r.status()));
        }
        Ok(())
    }

    async fn found_at(&self, subpath: &str, category: Vec<String>) -> Result<Found, AppError> {
        let chroot = self.session.require_chroot()?;
        let internal = nc_to_internal_path(chroot, subpath)?;
        let file = self
            .state
            .applications
            .file_retrieval_service
            .get_file_by_path(&internal, chroot.drive_id)
            .await?;
        let title = title_of(&file.name, &self.settings.file_suffix)
            .ok_or_else(|| AppError::internal_error("note file without suffix"))?;
        Ok(Found {
            file,
            category,
            title,
        })
    }
}

/// `?exclude=content,etag` as a set.
fn excluded(q: &ListQuery) -> HashSet<String> {
    q.exclude
        .as_deref()
        .unwrap_or("")
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect()
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ListQuery {
    category: Option<String>,
    exclude: Option<String>,
    prune_before: Option<i64>,
}

#[derive(Debug, Default, Deserialize)]
struct NoteBody {
    title: Option<String>,
    category: Option<String>,
    content: Option<String>,
    modified: Option<i64>,
    favorite: Option<bool>,
}

fn json(status: StatusCode, v: Value) -> Response {
    (status, Json(v)).into_response()
}

// ───────────────────────────── handlers ────────────────────────────

/// `GET notes` — every note, newest first. `pruneBefore` sends only the
/// id of a note not modified since (the client keeps its copy).
async fn list(
    State(state): State<Arc<AppState>>,
    session: SharedNcSession,
    Query(q): Query<ListQuery>,
) -> Result<Response, AppError> {
    let ctx = Ctx::new(state, session).await?;
    let category = q.category.as_deref().map(clean_category);
    let found = ctx.walk(category.as_deref()).await?;
    let exclude = excluded(&q);
    let prune = q.prune_before.unwrap_or(0);
    // Content is only read for notes that are sent whole.
    let (fresh, pruned): (Vec<Found>, Vec<Found>) = found
        .into_iter()
        .partition(|f| f.file.modified_at.timestamp() >= prune);
    let mut notes = ctx.notes(fresh, !exclude.contains("content")).await?;
    notes.sort_by(|a, b| b.modified.cmp(&a.modified).then(a.id.cmp(&b.id)));
    let mut out: Vec<Value> = notes.iter().map(|n| n.to_json(&exclude)).collect();
    for n in ctx.notes(pruned, false).await? {
        out.push(serde_json::json!({ "id": n.id }));
    }
    Ok(json(StatusCode::OK, Value::Array(out)))
}

/// How many notes the account has (the dashboard's "More notes" button).
pub(super) async fn count(state: Arc<AppState>, session: SharedNcSession) -> usize {
    match Ctx::new(state, session).await {
        Ok(ctx) => ctx.walk(None).await.map_or(0, |f| f.len()),
        Err(_) => 0,
    }
}

/// The dashboard's notes: favourites first, then the most recently
/// modified, at most `limit`, each with its excerpt (Nextcloud's
/// `getTopNotes` and `getExcerpt`). Content is read only for those.
pub(super) async fn top(
    state: Arc<AppState>,
    session: SharedNcSession,
    limit: usize,
) -> Result<Vec<(Note, String)>, AppError> {
    let ctx = Ctx::new(state, session).await?;
    let mut found = ctx.walk(None).await?;
    let ids: Vec<&str> = found.iter().map(|f| f.file.id.as_str()).collect();
    let favs = ctx.favorites(&ids).await;
    found.sort_by_key(|f| {
        (
            !favs.contains(&f.file.id),
            std::cmp::Reverse(f.file.modified_at.timestamp()),
        )
    });
    found.truncate(limit);
    let mut notes = ctx.notes(found, true).await?;
    notes.sort_by_key(|n| (!n.favorite, std::cmp::Reverse(n.modified)));
    Ok(notes
        .into_iter()
        .map(|n| {
            let e = excerpt(&n.title, n.content.as_deref().unwrap_or(""), 100);
            (n, e)
        })
        .collect())
}

/// Nextcloud's `Note::getExcerpt`: the content without Markdown marks and
/// without its leading title, cut at `max` characters with "…", line
/// breaks as em spaces.
pub(super) fn excerpt(title: &str, content: &str, max: usize) -> String {
    let stripped = strip_markdown(content);
    let mut text = stripped.trim().to_owned();
    if !title.is_empty() {
        let n = title.chars().count();
        let prefix: String = text.chars().take(n).collect();
        if prefix.to_lowercase() == title.to_lowercase() {
            text = text.chars().skip(n).collect();
        }
    }
    let text = text.trim();
    let mut out: String = text.chars().take(max).collect();
    if text.chars().count() > max {
        out.push('…');
    }
    out.replace('\n', "\u{2003}")
}

/// Nextcloud's `NoteUtil::stripMarkdown`: list bullets, headline marks,
/// headline underlines and emphasis removed, line by line.
fn strip_markdown(s: &str) -> String {
    s.split('\n')
        .map(|line| {
            let t = line.trim_start();
            // list item: `* `, `+ `, `- `
            let line = match t.chars().next() {
                Some('*' | '+' | '-') if t[1..].starts_with(char::is_whitespace) => {
                    t[1..].trim_start().to_owned()
                }
                _ => line.to_owned(),
            };
            // headline: `## text ##`
            let line = if line.starts_with('#')
                && line
                    .trim_start_matches('#')
                    .starts_with(char::is_whitespace)
            {
                line.trim_start_matches('#')
                    .trim()
                    .trim_end_matches('#')
                    .trim_end()
                    .to_owned()
            } else {
                line
            };
            // headline underline: a line of only `=` or only `-`
            let line = if !line.is_empty()
                && (line.chars().all(|c| c == '=') || line.chars().all(|c| c == '-'))
            {
                String::new()
            } else {
                line
            };
            strip_emphasis(&line)
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// `(\*+|_+)(.*?)\1` → `$2` on one line.
fn strip_emphasis(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut rest = line;
    while let Some(pos) = rest.find(['*', '_']) {
        out.push_str(&rest[..pos]);
        let mark = rest.as_bytes()[pos];
        let run = rest[pos..].bytes().take_while(|b| *b == mark).count();
        let delim = &rest[pos..pos + run];
        let after = &rest[pos + run..];
        match after.find(delim) {
            Some(end) => {
                out.push_str(&after[..end]);
                rest = &after[end + run..];
            }
            None => {
                out.push_str(delim);
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

/// `GET notes/{id}`.
async fn fetch(
    State(state): State<Arc<AppState>>,
    session: SharedNcSession,
    Path(id): Path<i64>,
    Query(q): Query<ListQuery>,
) -> Result<Response, AppError> {
    let ctx = Ctx::new(state, session).await?;
    let note = ctx.note(ctx.find(id).await?).await?;
    let mut r = json(StatusCode::OK, note.to_json(&excluded(&q)));
    if let Ok(v) = HeaderValue::from_str(&format!("\"{}\"", note.etag)) {
        r.headers_mut().insert(header::ETAG, v);
    }
    Ok(r)
}

/// `POST notes` — a new note; the title is made unique as Nextcloud does.
async fn create(
    State(state): State<Arc<AppState>>,
    session: SharedNcSession,
    Json(body): Json<NoteBody>,
) -> Result<Response, AppError> {
    let ctx = Ctx::new(state, session).await?;
    let content = body.content.unwrap_or_default();
    let category = clean_category(body.category.as_deref().unwrap_or(""));
    let title = clean_title(body.title.as_deref().unwrap_or(""), &content);
    ctx.ensure_folders(&category).await?;
    let (_, sub) = ctx.free_name(&category, &title, None).await?;
    ctx.put_content(&sub, content, body.modified).await?;
    let found = ctx.found_at(&sub, category).await?;
    if body.favorite == Some(true) {
        ctx.set_favorite(&found.file.id, true).await?;
    }
    let note = ctx.note(found).await?;
    Ok(json(StatusCode::OK, note.to_json(&HashSet::new())))
}

/// `PUT notes/{id}` — change content, title, category, favorite. An
/// `If-Match` that does not name the current note ETag is refused with
/// 412, so a client never overwrites an edit it has not seen.
async fn update(
    State(state): State<Arc<AppState>>,
    session: SharedNcSession,
    Path(id): Path<i64>,
    headers: HeaderMap,
    Json(body): Json<NoteBody>,
) -> Result<Response, AppError> {
    let ctx = Ctx::new(state, session).await?;
    let found = ctx.find(id).await?;
    if let Some(want) = headers.get(header::IF_MATCH).and_then(|v| v.to_str().ok()) {
        let current = ctx.notes(vec![ctx.find(id).await?], false).await?;
        let etag = current.first().map(|n| n.etag.as_str()).unwrap_or("");
        let want = want.trim();
        if want != "*" && want.trim_matches('"') != etag {
            let note = ctx.note(found).await?;
            return Ok(json(
                StatusCode::PRECONDITION_FAILED,
                note.to_json(&HashSet::new()),
            ));
        }
    }

    let mut sub = ctx.subpath(&found.category, &found.file.name);
    let file_id = found.file.id.clone();
    if let Some(content) = body.content {
        ctx.put_content(&sub, content, body.modified).await?;
    }

    let new_category = body
        .category
        .as_deref()
        .map(clean_category)
        .unwrap_or_else(|| found.category.clone());
    let new_title = match body.title.as_deref() {
        Some(t) => clean_title(t, ""),
        None => found.title.clone(),
    };
    let mut category = found.category.clone();
    if new_category != found.category || new_title != found.title {
        ctx.ensure_folders(&new_category).await?;
        let (_, dest) = ctx.free_name(&new_category, &new_title, Some(&sub)).await?;
        if dest != sub {
            let destination = format!(
                "{}/remote.php/dav/files/{}/{}",
                crate::common::config::server_base_path(),
                urlencoding::encode(&ctx.session.raw_username),
                delegate::encode_path(&dest)
            );
            let r = ctx
                .dav(
                    "MOVE",
                    &sub,
                    &[("destination", destination), ("overwrite", "F".into())],
                    Body::empty(),
                )
                .await?;
            if !r.status().is_success() {
                return Err(files::write_refused(r.status()));
            }
            sub = dest;
        }
        category = new_category;
    }

    if let Some(fav) = body.favorite {
        ctx.set_favorite(&file_id, fav).await?;
    }
    let note = ctx.note(ctx.found_at(&sub, category).await?).await?;
    Ok(json(StatusCode::OK, note.to_json(&HashSet::new())))
}

/// `DELETE notes/{id}` — the file goes to the trash, as in Nextcloud.
async fn remove(
    State(state): State<Arc<AppState>>,
    session: SharedNcSession,
    Path(id): Path<i64>,
) -> Result<Response, AppError> {
    let ctx = Ctx::new(state, session).await?;
    let found = ctx.find(id).await?;
    let sub = ctx.subpath(&found.category, &found.file.name);
    let r = ctx.dav("DELETE", &sub, &[], Body::empty()).await?;
    if !r.status().is_success() {
        return Err(files::write_refused(r.status()));
    }
    Ok(json(StatusCode::OK, Value::Array(Vec::new())))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn excerpt_follows_nextcloud() {
        // Measured on the reference: "Probe note\nbody text" → "body text".
        assert_eq!(
            excerpt("Probe note", "Probe note\nbody text", 100),
            "body text"
        );
        assert_eq!(
            excerpt("T", "# T\n\n* **bold** and _it_\n===\nend", 100),
            "bold and it\u{2003}\u{2003}end"
        );
        let long = "x".repeat(120);
        assert_eq!(excerpt("", &long, 100), format!("{}…", "x".repeat(100)));
    }

    #[test]
    fn titles_lose_what_a_file_name_cannot_hold() {
        assert_eq!(clean_title("a/b:c?", ""), "abc");
        assert_eq!(clean_title("  ..hidden ", ""), "hidden");
        assert_eq!(clean_title("", "\n# Shopping list\nmilk"), "Shopping list");
        assert_eq!(clean_title("", ""), "New note");
        assert_eq!(clean_title(&"x".repeat(300), "").len(), MAX_TITLE);
    }

    #[test]
    fn categories_are_folder_segments() {
        assert_eq!(clean_category("Work/ Projects /"), vec!["Work", "Projects"]);
        assert!(clean_category("").is_empty());
        assert_eq!(clean_category("../etc"), vec!["etc"]);
    }

    #[test]
    fn note_files_are_md_txt_or_the_configured_suffix() {
        assert_eq!(title_of("a.md", ".md").as_deref(), Some("a"));
        assert_eq!(title_of("a.txt", ".md").as_deref(), Some("a"));
        assert_eq!(title_of("a.org", ".org").as_deref(), Some("a"));
        assert_eq!(title_of("a.pdf", ".md"), None);
        assert_eq!(title_of(".md", ".md"), None);
    }

    #[test]
    fn settings_merge_validates_each_key() {
        let mut s = Settings::default();
        s.merge(&serde_json::json!({"notesPath": "My/Notes", "fileSuffix": ".txt"}))
            .unwrap();
        assert_eq!(s.notes_path, "My/Notes");
        assert_eq!(s.file_suffix, ".txt");
        assert!(s.merge(&serde_json::json!({"fileSuffix": "md"})).is_err());
        assert!(s.merge(&serde_json::json!({"notesPath": "../"})).is_err());
        assert!(s.merge(&serde_json::json!({"noteMode": "wild"})).is_err());
    }

    /// The settings answer has exactly the keys Nextcloud 35 sends.
    /// Loading recent notes at the start is on by default; the importer suite
    /// found the layer saying it is off.
    #[test]
    fn settings_shape_matches_nextcloud() {
        let v = serde_json::to_value(Settings::default()).unwrap();
        assert_eq!(v["loadRecentOnStartUp"], true);
        let mut keys: Vec<_> = v.as_object().unwrap().keys().cloned().collect();
        keys.sort();
        assert_eq!(
            keys,
            [
                "fileSuffix",
                "loadRecentOnStartUp",
                "noteMode",
                "notesPath",
                "showHidden"
            ]
        );
    }

    #[test]
    fn etag_changes_with_title_and_favorite() {
        let mut n = Note {
            id: 1,
            etag: String::new(),
            readonly: false,
            modified: 5,
            title: "a".into(),
            category: String::new(),
            content: None,
            favorite: false,
        };
        n.compute_etag("x");
        let first = n.etag.clone();
        n.favorite = true;
        n.compute_etag("x");
        assert_ne!(first, n.etag);
        assert_eq!(first.len(), 32);
    }
}
