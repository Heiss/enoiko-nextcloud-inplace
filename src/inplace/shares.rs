//! Nextcloud's OCS share API (`/ocs/v{1,2}.php/apps/files_sharing/api/v1/shares`),
//! public links first.
//!
//! Every Nextcloud client's share sheet talks to this API: the desktop
//! client's "Copy public link", the Android and iOS share dialogs. Upstream
//! Enoiko has the same feature under `/api/shares` (`ShareService`), keyed
//! by item UUID; this module answers in Nextcloud's shape and addresses items
//! by their path in the session's tree, as Nextcloud does. Creation,
//! changes and deletion go through `ShareService`, which authorizes
//! (`Permission::Share` on the item, ownership of the link).
//!
//! Public links (`shareType=3`) only, for now. User and group shares map to
//! upstream's role grants and are the next step; until then they are
//! refused with OCS 400 rather than pretended.
//!
//! What upstream does not store about a link — its label, note and
//! hide-download flag — is kept in `inplace.nc_share_meta` (layer schema
//! step 5), so a client never sees an edit it made silently dropped.

use std::collections::HashMap;
use std::sync::Arc;

use axum::{
    Router,
    body::Bytes,
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode, Uri, header},
    middleware,
    response::{IntoResponse, Response},
    routing::get,
};
use chrono::{DateTime, NaiveDate, Utc};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::application::dtos::share_dto::{CreateShareDto, ShareDto, UpdateShareDto};
use crate::application::ports::folder_ports::FolderUseCase;
use crate::application::ports::scope_ports::{Access, Condition, Op, Scope};
use crate::application::ports::share_ports::ShareUseCase;
use crate::application::services::scope_table::{PolicyRegistry, Site};
use crate::common::di::AppState;
use crate::domain::services::authorization::Subject;
use crate::infrastructure::services::path_resolver_service::ResolvedResource;
use crate::interfaces::errors::AppError;
use crate::interfaces::nextcloud::basic_auth_middleware::basic_auth_middleware;
use crate::interfaces::nextcloud::session::SharedNcSession;
use crate::interfaces::nextcloud::webdav_handler::{nc_resolve_or_fallback, nc_to_internal_path};

const V1_SHARES: &str = "/ocs/v1.php/apps/files_sharing/api/v1/shares";
const V1_SHARE: &str = "/ocs/v1.php/apps/files_sharing/api/v1/shares/{id}";
const V2_SHARES: &str = "/ocs/v2.php/apps/files_sharing/api/v1/shares";
const V2_SHARE: &str = "/ocs/v2.php/apps/files_sharing/api/v1/shares/{id}";

/// `shareType` of a public link.
const SHARE_TYPE_LINK: i64 = 3;
/// Nextcloud permission bits: read and share, what a read-only link carries.
const PERM_READ_SHARE: i64 = 1 | 16;
/// The owner's permissions on a file (no create) and on a folder.
const OWNER_FILE_PERMS: i64 = 27;
const OWNER_FOLDER_PERMS: i64 = 31;
/// Request bodies are a handful of form fields.
const MAX_BODY: usize = 64 * 1024;

// ───────────────────────────── routes ──────────────────────────────

pub fn routes(state: Arc<AppState>) -> Router<Arc<AppState>> {
    Router::new()
        .route(V1_SHARES, get(list).post(create))
        .route(V2_SHARES, get(list).post(create))
        .route(V1_SHARE, get(fetch).put(update).delete(remove))
        .route(V2_SHARE, get(fetch).put(update).delete(remove))
        .route_layer(middleware::from_fn_with_state(
            state.clone(),
            crate::interfaces::middleware::policy::policy_gate_layer,
        ))
        .layer(middleware::from_fn_with_state(state, basic_auth_middleware))
}

/// The `sharing` area, as upstream's `/api/shares` declares it: read to
/// list, write to change.
const POLICIES: [(&str, &str, Access); 10] = [
    ("GET", V1_SHARES, Access::ReadOnly),
    ("POST", V1_SHARES, Access::ReadWrite),
    ("GET", V1_SHARE, Access::ReadOnly),
    ("PUT", V1_SHARE, Access::ReadWrite),
    ("DELETE", V1_SHARE, Access::ReadWrite),
    ("GET", V2_SHARES, Access::ReadOnly),
    ("POST", V2_SHARES, Access::ReadWrite),
    ("GET", V2_SHARE, Access::ReadOnly),
    ("PUT", V2_SHARE, Access::ReadWrite),
    ("DELETE", V2_SHARE, Access::ReadWrite),
];

pub fn declare_policies(reg: &mut PolicyRegistry) {
    for (method, path, access) in POLICIES {
        reg.declare(
            Site::Exact(Op::Rest(method, path)),
            vec![Condition::scope(Scope::Sharing, access)],
        );
    }
}

pub fn non_spec_ops() -> Vec<Op> {
    POLICIES
        .iter()
        .map(|(method, path, _)| Op::Rest(method, path))
        .collect()
}

// ───────────────────────────── OCS envelope ────────────────────────

/// OCS v1 answers HTTP 200 with `statuscode` 100 on success; v2 uses the
/// HTTP status as the statuscode.
fn is_v1(uri: &Uri) -> bool {
    uri.path().contains("/ocs/v1.php/")
}

fn ocs(uri: &Uri, status: StatusCode, message: &str, data: Value) -> Response {
    let ok = status.is_success();
    let (http, code) = if is_v1(uri) {
        (StatusCode::OK, if ok { 100 } else { status.as_u16() })
    } else {
        (status, status.as_u16())
    };
    let body = json!({
        "ocs": {
            "meta": {
                "status": if ok { "ok" } else { "failure" },
                "statuscode": code,
                "message": if ok { "OK" } else { message },
            },
            "data": data,
        }
    });
    (http, axum::Json(body)).into_response()
}

fn ocs_error(uri: &Uri, status: StatusCode, message: &str) -> Response {
    ocs(uri, status, message, json!([]))
}

/// The OCS rendering of an upstream error: not found stays not found (the
/// service already turned "not yours" into that), the rest keeps its status.
fn ocs_from(uri: &Uri, e: AppError) -> Response {
    let status = match e.status_code {
        StatusCode::FORBIDDEN | StatusCode::NOT_FOUND => StatusCode::NOT_FOUND,
        s if s.is_client_error() => StatusCode::BAD_REQUEST,
        s => s,
    };
    ocs_error(uri, status, &e.message)
}

// ───────────────────────────── parameters ──────────────────────────

/// Parameters from the query string and the body, form-encoded or JSON —
/// clients use all three. The body wins on a clash.
fn params(uri: &Uri, headers: &HeaderMap, body: &[u8]) -> HashMap<String, String> {
    let mut out: HashMap<String, String> =
        url::form_urlencoded::parse(uri.query().unwrap_or("").as_bytes())
            .into_owned()
            .collect();
    let is_json = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|ct| ct.contains("json"));
    if is_json {
        if let Ok(Value::Object(map)) = serde_json::from_slice::<Value>(body) {
            for (k, v) in map {
                let s = match v {
                    Value::String(s) => s,
                    Value::Null => String::new(),
                    other => other.to_string(),
                };
                out.insert(k, s);
            }
        }
    } else {
        out.extend(url::form_urlencoded::parse(body).into_owned());
    }
    out
}

fn flag(p: &HashMap<String, String>, key: &str) -> bool {
    p.get(key).is_some_and(|v| v == "true" || v == "1")
}

/// `expireDate` as Nextcloud takes it: `YYYY-MM-DD` (end of that day is
/// not what Nextcloud does — it expires at the start of the day after),
/// or a full RFC 3339 time.
fn parse_expire(s: &str) -> Option<DateTime<Utc>> {
    let s = s.trim();
    if let Ok(d) = NaiveDate::parse_from_str(s.get(..10).unwrap_or(s), "%Y-%m-%d") {
        return d.succ_opt()?.and_hms_opt(0, 0, 0).map(|t| t.and_utc());
    }
    DateTime::parse_from_rfc3339(s)
        .ok()
        .map(|t| t.with_timezone(&Utc))
}

/// Nextcloud's `expiration` value: the day the link last works.
fn format_expire(t: DateTime<Utc>) -> String {
    let day = (t - chrono::Duration::seconds(1)).date_naive();
    format!("{} 00:00:00", day.format("%Y-%m-%d"))
}

// ───────────────────────────── extra metadata ──────────────────────

#[derive(Debug, Clone, Default, PartialEq)]
struct Meta {
    label: String,
    note: String,
    hide_download: bool,
}

async fn load_meta(state: &AppState, ids: &[Uuid]) -> HashMap<Uuid, Meta> {
    let Some(pool) = state.db_pool.as_deref() else {
        return HashMap::new();
    };
    let rows: Result<Vec<(Uuid, String, String, bool)>, sqlx::Error> = sqlx::query_as(
        "SELECT share_id, label, note, hide_download FROM inplace.nc_share_meta
          WHERE share_id = ANY($1)",
    )
    .bind(ids)
    .fetch_all(pool)
    .await;
    match rows {
        Ok(rows) => rows
            .into_iter()
            .map(|(id, label, note, hide_download)| {
                (
                    id,
                    Meta {
                        label,
                        note,
                        hide_download,
                    },
                )
            })
            .collect(),
        Err(e) => {
            tracing::warn!(target: "oxicloud::inplace", error = %e, "share metadata lookup failed");
            HashMap::new()
        }
    }
}

async fn save_meta(state: &AppState, id: Uuid, meta: &Meta) -> Result<(), AppError> {
    let pool = state
        .db_pool
        .as_deref()
        .ok_or_else(|| AppError::internal_error("no database"))?;
    sqlx::query(
        "INSERT INTO inplace.nc_share_meta (share_id, label, note, hide_download)
         VALUES ($1, $2, $3, $4)
         ON CONFLICT (share_id) DO UPDATE
            SET label = EXCLUDED.label, note = EXCLUDED.note,
                hide_download = EXCLUDED.hide_download",
    )
    .bind(id)
    .bind(&meta.label)
    .bind(&meta.note)
    .bind(meta.hide_download)
    .execute(pool)
    .await
    .map_err(|e| AppError::internal_error(format!("share metadata: {e}")))?;
    Ok(())
}

/// Apply `label`, `note`, `hideDownload` from the request; `true` when any
/// was present.
fn apply_meta(meta: &mut Meta, p: &HashMap<String, String>) -> bool {
    let mut touched = false;
    if let Some(l) = p.get("label") {
        meta.label = l.chars().take(255).collect();
        touched = true;
    }
    if let Some(n) = p.get("note") {
        meta.note = n.clone();
        touched = true;
    }
    if p.contains_key("hideDownload") {
        meta.hide_download = flag(p, "hideDownload");
        touched = true;
    }
    touched
}

// ───────────────────────────── items ───────────────────────────────

/// The shared item as Nextcloud describes it.
struct Item {
    /// Path relative to the session's root, with a leading slash.
    path: String,
    is_file: bool,
    name: String,
    mime: String,
    size: u64,
    mtime: i64,
    nc_id: i64,
    nc_parent: i64,
}

struct Ctx {
    state: Arc<AppState>,
    session: SharedNcSession,
    uid: String,
    display_name: String,
}

impl Ctx {
    async fn new(state: Arc<AppState>, session: SharedNcSession) -> Self {
        let uid = session
            .raw_username
            .split_once('~')
            .map_or(session.raw_username.as_str(), |(u, _)| u)
            .to_owned();
        let display_name =
            super::nc_profile::display_name(state.db_pool.as_deref(), session.user.id, &uid)
                .await
                .to_string();
        Self {
            state,
            session,
            uid,
            display_name,
        }
    }

    fn shares(
        &self,
    ) -> Result<&Arc<crate::application::services::share_service::ShareService>, AppError> {
        self.state
            .applications
            .share_service
            .as_ref()
            .ok_or_else(|| AppError::not_found("sharing is disabled"))
    }

    /// The chroot path without its leading slash.
    fn root(&self) -> Result<String, AppError> {
        Ok(self
            .session
            .require_chroot()?
            .path
            .trim_start_matches('/')
            .to_owned())
    }

    /// `path` of a DTO relative to the session root, or `None` outside it.
    fn relative(&self, dto_path: &str) -> Option<String> {
        let root = self.root().ok()?;
        let p = dto_path.trim_start_matches('/');
        let rest = if root.is_empty() {
            Some(p)
        } else {
            p.strip_prefix(root.as_str()).and_then(|r| {
                if r.is_empty() {
                    Some("")
                } else {
                    r.strip_prefix('/')
                }
            })
        }?;
        Some(format!("/{rest}"))
    }

    async fn nc_ids(&self, file: Option<&str>, folders: &[&str]) -> (Option<i64>, Vec<i64>) {
        let Some(nc) = self.state.nextcloud.as_ref() else {
            return (None, vec![0; folders.len()]);
        };
        let files = match file {
            Some(f) => nc
                .file_ids
                .get_or_create_file_ids(&[f])
                .await
                .unwrap_or_default(),
            None => Default::default(),
        };
        let fids = nc
            .file_ids
            .get_or_create_folder_ids(folders)
            .await
            .unwrap_or_default();
        let get = |m: &HashMap<Uuid, i64>, id: &str| {
            Uuid::parse_str(id).ok().and_then(|u| m.get(&u).copied())
        };
        (
            file.and_then(|f| get(&files, f)),
            folders.iter().map(|f| get(&fids, f).unwrap_or(0)).collect(),
        )
    }

    async fn item_from(&self, r: ResolvedResource) -> Option<Item> {
        match r {
            ResolvedResource::File(f) => {
                let path = self.relative(&f.path)?;
                let parent = f.folder_id.clone().unwrap_or_default();
                let (id, parents) = self.nc_ids(Some(&f.id), &[parent.as_str()]).await;
                Some(Item {
                    path,
                    is_file: true,
                    name: f.name,
                    mime: f.mime_type.to_string(),
                    size: f.size,
                    mtime: f.modified_at.timestamp(),
                    nc_id: id?,
                    nc_parent: parents[0],
                })
            }
            ResolvedResource::Folder(d) => {
                let path = self.relative(&d.path)?;
                let parent = d.parent_id.clone().unwrap_or_default();
                let (_, ids) = self.nc_ids(None, &[d.id.as_str(), parent.as_str()]).await;
                Some(Item {
                    path,
                    is_file: false,
                    name: d.name,
                    mime: "httpd/unix-directory".into(),
                    size: 0,
                    mtime: d.modified_at.timestamp(),
                    nc_id: ids[0],
                    nc_parent: ids[1],
                })
            }
        }
    }

    /// The item at `path` (relative to the session root), with its UUID.
    async fn resolve(&self, path: &str) -> Result<(String, Item), AppError> {
        let chroot = self.session.require_chroot()?;
        let internal = nc_to_internal_path(chroot, path)?;
        let r = nc_resolve_or_fallback(&self.state, &internal, chroot.drive_id)
            .await
            .ok_or_else(|| AppError::not_found("Wrong path, file/folder does not exist"))?;
        let id = match &r {
            ResolvedResource::File(f) => f.id.clone(),
            ResolvedResource::Folder(d) => d.id.clone(),
        };
        let item = self
            .item_from(r)
            .await
            .ok_or_else(|| AppError::not_found("Wrong path, file/folder does not exist"))?;
        Ok((id, item))
    }

    /// The item a link points at, read with the caller's permissions.
    async fn item_of(&self, share: &ShareDto) -> Option<Item> {
        let caller = Subject::User(self.session.user.id);
        let r = if share.item_type == "folder" {
            self.state
                .applications
                .folder_service
                .get_folder_with_perms(&share.item_id, caller)
                .await
                .ok()
                .map(ResolvedResource::Folder)?
        } else {
            use crate::application::ports::file_ports::FileRetrievalUseCase;
            self.state
                .applications
                .file_retrieval_service
                .get_file_with_perms(&share.item_id, caller)
                .await
                .ok()
                .map(ResolvedResource::File)?
        };
        self.item_from(r).await
    }

    fn render(&self, share: &ShareDto, item: &Item, meta: &Meta) -> Value {
        let storage_id = format!("home::{}", self.uid);
        let file_target = format!("/{}", item.name);
        json!({
            "id": share.id,
            "share_type": SHARE_TYPE_LINK,
            "uid_owner": self.uid,
            "displayname_owner": self.display_name,
            "permissions": PERM_READ_SHARE,
            "can_edit": true,
            "can_delete": true,
            "stime": share.created_at.timestamp(),
            "parent": null,
            "expiration": share.expires_at.map(format_expire),
            "token": share.token,
            "uid_file_owner": self.uid,
            "note": meta.note,
            "label": meta.label,
            "displayname_file_owner": self.display_name,
            "path": item.path,
            "item_type": if item.is_file { "file" } else { "folder" },
            "item_permissions": if item.is_file { OWNER_FILE_PERMS } else { OWNER_FOLDER_PERMS },
            "is-mount-root": false,
            "mount-type": "",
            "mimetype": item.mime,
            "has_preview": item.is_file && super::text_preview::handles(&item.mime)
                || item.mime.starts_with("image/"),
            "storage_id": storage_id,
            "storage": 1,
            "item_source": item.nc_id,
            "file_source": item.nc_id,
            "file_parent": item.nc_parent,
            "file_target": file_target,
            "item_size": item.size,
            "item_mtime": item.mtime,
            // Nextcloud sends the password hash; the hash stays on the
            // server here, and a placeholder says that one is set.
            "password": if share.has_password { Value::from("********") } else { Value::Null },
            "share_with": null,
            "share_with_displayname": "",
            "send_password_by_talk": false,
            "url": share.url,
            "mail_send": 0,
            "hide_download": i64::from(meta.hide_download),
            "attributes": null,
        })
    }

    async fn render_one(&self, share: &ShareDto) -> Result<Value, AppError> {
        let item = self
            .item_of(share)
            .await
            .ok_or_else(|| AppError::not_found("Wrong share ID, share does not exist"))?;
        let meta = match Uuid::parse_str(&share.id) {
            Ok(id) => load_meta(&self.state, &[id])
                .await
                .remove(&id)
                .unwrap_or_default(),
            Err(_) => Meta::default(),
        };
        Ok(self.render(share, &item, &meta))
    }

    /// Every link the caller owns.
    async fn all_links(&self) -> Result<Vec<ShareDto>, AppError> {
        let svc = self.shares()?;
        let mut out = Vec::new();
        for page in 1.. {
            let r = svc
                .get_user_shared_links(self.session.user.id, page, 100)
                .await?;
            let n = r.items.len();
            out.extend(r.items);
            if n < 100 || page >= 1000 {
                break;
            }
        }
        Ok(out)
    }
}

fn share_id(uri: &Uri, id: &str) -> Result<Uuid, Response> {
    Uuid::parse_str(id).map_err(|_| {
        ocs_error(
            uri,
            StatusCode::NOT_FOUND,
            "Wrong share ID, share does not exist",
        )
    })
}

// ───────────────────────────── handlers ────────────────────────────

/// `GET shares` — the caller's links; `path` narrows to one item,
/// `subfiles=true` to the items directly inside the folder at `path`.
/// `shared_with_me=true` lists shares from others, which are user shares
/// and therefore none yet.
async fn list(
    State(state): State<Arc<AppState>>,
    session: SharedNcSession,
    uri: Uri,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let ctx = Ctx::new(state, session).await;
    if flag(&q, "shared_with_me") {
        return ocs(&uri, StatusCode::OK, "", json!([]));
    }
    let links = match ctx.all_links().await {
        Ok(l) => l,
        Err(e) => return ocs_from(&uri, e),
    };
    let want_path = q.get("path").map(|p| format!("/{}", p.trim_matches('/')));
    let subfiles = flag(&q, "subfiles");
    if let Some(p) = &want_path
        && let Err(e) = ctx.resolve(p).await
    {
        return ocs_from(&uri, e);
    }
    let ids: Vec<Uuid> = links
        .iter()
        .filter_map(|s| Uuid::parse_str(&s.id).ok())
        .collect();
    let metas = load_meta(&ctx.state, &ids).await;
    let mut out = Vec::new();
    for share in &links {
        let Some(item) = ctx.item_of(share).await else {
            continue;
        };
        if let Some(p) = &want_path {
            let parent = item.path.rsplit_once('/').map_or("", |(d, _)| d);
            let parent = if parent.is_empty() { "/" } else { parent };
            let hit = if subfiles {
                parent == p.as_str() || (p == "/" && parent == "/")
            } else {
                item.path == *p
            };
            if !hit {
                continue;
            }
        }
        let meta = Uuid::parse_str(&share.id)
            .ok()
            .and_then(|id| metas.get(&id).cloned())
            .unwrap_or_default();
        out.push((share.created_at, ctx.render(share, &item, &meta)));
    }
    out.sort_by_key(|(t, _)| *t);
    ocs(
        &uri,
        StatusCode::OK,
        "",
        Value::Array(out.into_iter().map(|(_, v)| v).collect()),
    )
}

/// `POST shares` — `path` and `shareType=3` make a public link;
/// `password`, `expireDate`, `label`, `note`, `hideDownload` optional.
async fn create(
    State(state): State<Arc<AppState>>,
    session: SharedNcSession,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if body.len() > MAX_BODY {
        return ocs_error(&uri, StatusCode::BAD_REQUEST, "request too large");
    }
    let p = params(&uri, &headers, &body);
    let ctx = Ctx::new(state, session).await;
    let Some(path) = p.get("path").filter(|s| !s.trim_matches('/').is_empty()) else {
        return ocs_error(
            &uri,
            StatusCode::NOT_FOUND,
            "Please specify a file or folder path",
        );
    };
    let share_type: i64 = p
        .get("shareType")
        .and_then(|s| s.parse().ok())
        .unwrap_or(-1);
    if share_type != SHARE_TYPE_LINK {
        return ocs_error(
            &uri,
            StatusCode::BAD_REQUEST,
            "Only public links are supported on this server yet",
        );
    }
    let (item_id, item) = match ctx.resolve(path).await {
        Ok(r) => r,
        Err(e) => return ocs_from(&uri, e),
    };
    let expires_at = match p.get("expireDate").filter(|s| !s.is_empty()) {
        Some(s) => match parse_expire(s) {
            Some(t) => Some(t),
            None => {
                return ocs_error(
                    &uri,
                    StatusCode::NOT_FOUND,
                    "Invalid date. Format must be YYYY-MM-DD",
                );
            }
        },
        None => None,
    };
    let dto = CreateShareDto {
        item_id,
        item_name: Some(item.name.clone()),
        item_type: if item.is_file { "file" } else { "folder" }.into(),
        password: p.get("password").filter(|s| !s.is_empty()).cloned(),
        expires_at,
        max_downloads: None,
    };
    let svc = match ctx.shares() {
        Ok(s) => s,
        Err(e) => return ocs_from(&uri, e),
    };
    let share = match svc.create_shared_link(ctx.session.user.id, dto).await {
        Ok(s) => s,
        Err(e) => return ocs_from(&uri, e.into()),
    };
    let mut meta = Meta::default();
    if apply_meta(&mut meta, &p)
        && let Ok(id) = Uuid::parse_str(&share.id)
        && let Err(e) = save_meta(&ctx.state, id, &meta).await
    {
        return ocs_from(&uri, e);
    }
    ocs(&uri, StatusCode::OK, "", ctx.render(&share, &item, &meta))
}

/// `GET shares/{id}` — a list of one, as Nextcloud answers.
async fn fetch(
    State(state): State<Arc<AppState>>,
    session: SharedNcSession,
    uri: Uri,
    Path(id): Path<String>,
) -> Response {
    let id = match share_id(&uri, &id) {
        Ok(id) => id,
        Err(r) => return r,
    };
    let ctx = Ctx::new(state, session).await;
    let share = match ctx.shares() {
        Ok(s) => s
            .get_shared_link(id, ctx.session.user.id)
            .await
            .map_err(AppError::from),
        Err(e) => Err(e),
    };
    match share {
        Ok(share) => match ctx.render_one(&share).await {
            Ok(v) => ocs(&uri, StatusCode::OK, "", json!([v])),
            Err(e) => ocs_from(&uri, e),
        },
        Err(e) => ocs_from(&uri, e),
    }
}

/// `PUT shares/{id}` — `password` (empty removes it), `expireDate`,
/// `label`, `note`, `hideDownload`.
async fn update(
    State(state): State<Arc<AppState>>,
    session: SharedNcSession,
    uri: Uri,
    headers: HeaderMap,
    Path(id): Path<String>,
    body: Bytes,
) -> Response {
    if body.len() > MAX_BODY {
        return ocs_error(&uri, StatusCode::BAD_REQUEST, "request too large");
    }
    let id = match share_id(&uri, &id) {
        Ok(id) => id,
        Err(r) => return r,
    };
    let p = params(&uri, &headers, &body);
    let ctx = Ctx::new(state, session).await;
    let svc = match ctx.shares() {
        Ok(s) => s,
        Err(e) => return ocs_from(&uri, e),
    };
    // Ownership first, so a stranger's id is "does not exist" before any
    // metadata is touched.
    if let Err(e) = svc.get_shared_link(id, ctx.session.user.id).await {
        return ocs_from(&uri, e.into());
    }
    let expires_at = match p.get("expireDate").filter(|s| !s.is_empty()) {
        Some(s) => match parse_expire(s) {
            Some(t) => Some(t),
            None => {
                return ocs_error(
                    &uri,
                    StatusCode::BAD_REQUEST,
                    "Invalid date. Format must be YYYY-MM-DD",
                );
            }
        },
        None => None,
    };
    let share = if p.contains_key("password") || expires_at.is_some() {
        let dto = UpdateShareDto {
            password: p.get("password").cloned(),
            expires_at,
            max_downloads: None,
        };
        match svc.update_shared_link(id, ctx.session.user.id, dto).await {
            Ok(s) => s,
            Err(e) => return ocs_from(&uri, e.into()),
        }
    } else {
        match svc.get_shared_link(id, ctx.session.user.id).await {
            Ok(s) => s,
            Err(e) => return ocs_from(&uri, e.into()),
        }
    };
    let mut meta = load_meta(&ctx.state, &[id])
        .await
        .remove(&id)
        .unwrap_or_default();
    if apply_meta(&mut meta, &p)
        && let Err(e) = save_meta(&ctx.state, id, &meta).await
    {
        return ocs_from(&uri, e);
    }
    match ctx.item_of(&share).await {
        Some(item) => ocs(&uri, StatusCode::OK, "", ctx.render(&share, &item, &meta)),
        None => ocs_error(
            &uri,
            StatusCode::NOT_FOUND,
            "Wrong share ID, share does not exist",
        ),
    }
}

/// `DELETE shares/{id}`.
async fn remove(
    State(state): State<Arc<AppState>>,
    session: SharedNcSession,
    uri: Uri,
    Path(id): Path<String>,
) -> Response {
    let id = match share_id(&uri, &id) {
        Ok(id) => id,
        Err(r) => return r,
    };
    let ctx = Ctx::new(state, session).await;
    let svc = match ctx.shares() {
        Ok(s) => s,
        Err(e) => return ocs_from(&uri, e),
    };
    match svc.delete_shared_link(id, ctx.session.user.id).await {
        // The metadata row goes with the share (foreign key cascade).
        Ok(()) => ocs(&uri, StatusCode::OK, "", json!([])),
        Err(e) => ocs_from(&uri, e.into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn v1_answers_100_inside_http_200() {
        let v1: Uri = "/ocs/v1.php/apps/files_sharing/api/v1/shares"
            .parse()
            .unwrap();
        let v2: Uri = "/ocs/v2.php/apps/files_sharing/api/v1/shares"
            .parse()
            .unwrap();
        assert_eq!(
            ocs_error(&v1, StatusCode::NOT_FOUND, "x").status(),
            StatusCode::OK
        );
        assert_eq!(
            ocs_error(&v2, StatusCode::NOT_FOUND, "x").status(),
            StatusCode::NOT_FOUND
        );
    }

    #[test]
    fn params_merge_query_form_and_json() {
        let uri: Uri = "/x?format=json&path=/q".parse().unwrap();
        let mut h = HeaderMap::new();
        let p = params(&uri, &h, b"path=%2Fa%20b&shareType=3");
        assert_eq!(p["path"], "/a b");
        assert_eq!(p["shareType"], "3");
        assert_eq!(p["format"], "json");
        h.insert(header::CONTENT_TYPE, "application/json".parse().unwrap());
        let p = params(
            &uri,
            &h,
            br#"{"path":"/j","shareType":3,"hideDownload":true}"#,
        );
        assert_eq!((p["path"].as_str(), p["shareType"].as_str()), ("/j", "3"));
        assert!(flag(&p, "hideDownload"));
    }

    /// Nextcloud's `expireDate=2030-01-31` means the link works through
    /// that day, and `expiration` echoes the same day back.
    #[test]
    fn expire_date_round_trips_as_the_last_valid_day() {
        let t = parse_expire("2030-01-31").unwrap();
        assert_eq!(t.to_rfc3339(), "2030-02-01T00:00:00+00:00");
        assert_eq!(format_expire(t), "2030-01-31 00:00:00");
        assert!(parse_expire("31.01.2030").is_none());
    }

    #[test]
    fn meta_only_counts_keys_that_were_sent() {
        let mut m = Meta::default();
        assert!(!apply_meta(&mut m, &HashMap::new()));
        let p: HashMap<String, String> = [
            ("label".to_owned(), "Team".to_owned()),
            ("hideDownload".to_owned(), "1".to_owned()),
        ]
        .into();
        assert!(apply_meta(&mut m, &p));
        assert_eq!((m.label.as_str(), m.hide_download), ("Team", true));
    }
}
