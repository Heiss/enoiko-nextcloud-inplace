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
//! Public links (`shareType=3`) go through `ShareService`; user and group
//! shares (`shareType=0`, `1`) are upstream's role grants and go through upstream's
//! grant handlers (`grant_handler::create_grant`, `set_role`,
//! `revoke_grant`), so drive policies, external-sharing rules, the
//! recipient's notification and the audit lines are upstream's. Group
//! shares are refused with OCS 400 rather than pretended.
//!
//! What upstream does not store about a link — its label, note and
//! hide-download flag — is kept in `inplace.nc_share_meta` (layer schema
//! step 5), so a client never sees an edit it made silently dropped.

use std::collections::HashMap;
use std::sync::Arc;

use axum::{
    Json, Router,
    body::Bytes,
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode, Uri, header},
    middleware,
    response::{IntoResponse, Response},
    routing::{get, post},
};
use chrono::{DateTime, NaiveDate, Utc};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::application::dtos::grant_dto::{
    CreateGrantDto, ResourceDto, ResourceTypeDto, RoleDto, SubjectDto, SubjectInputDto,
    SubjectTypeDto, UpdateGrantRoleDto,
};
use crate::application::dtos::share_dto::{CreateShareDto, ShareDto, UpdateShareDto};
use crate::application::ports::authorization_ports::AuthorizationEngine;
use crate::application::ports::folder_ports::FolderUseCase;
use crate::application::ports::scope_ports::{Access, Condition, Op, Scope};
use crate::application::ports::share_ports::ShareUseCase;
use crate::application::services::scope_table::{PolicyRegistry, Site};
use crate::common::di::AppState;
use crate::common::errors::DomainError;
use crate::domain::services::authorization::{Permission, Resource, ResourceKind, Role, Subject};
use crate::infrastructure::services::path_resolver_service::ResolvedResource;
use crate::interfaces::api::handlers::grant_handler;
use crate::interfaces::errors::AppError;
use crate::interfaces::middleware::auth::AuthUser;
use crate::interfaces::nextcloud::basic_auth_middleware::basic_auth_middleware;
use crate::interfaces::nextcloud::session::SharedNcSession;
use crate::interfaces::nextcloud::webdav_handler::{nc_resolve_or_fallback, nc_to_internal_path};

use super::federation::outgoing;
use super::federation::reshare as federated_reshare;
use super::reshare::{self, Give};
use super::share_mounts::{self, Mount};
use super::share_notes;
use super::{grant_rights, link_rights, share_attributes, share_mail};

const V1_SHARES: &str = "/ocs/v1.php/apps/files_sharing/api/v1/shares";
const V1_SHARE: &str = "/ocs/v1.php/apps/files_sharing/api/v1/shares/{id}";
const V1_SEND: &str = "/ocs/v1.php/apps/files_sharing/api/v1/shares/{id}/send-email";
const V2_SHARES: &str = "/ocs/v2.php/apps/files_sharing/api/v1/shares";
const V2_SHARE: &str = "/ocs/v2.php/apps/files_sharing/api/v1/shares/{id}";
const V2_SEND: &str = "/ocs/v2.php/apps/files_sharing/api/v1/shares/{id}/send-email";
const V1_PENDING: &str = "/ocs/v1.php/apps/files_sharing/api/v1/shares/pending";
const V1_DELETED: &str = "/ocs/v1.php/apps/files_sharing/api/v1/deletedshares";
const V1_RESTORE: &str = "/ocs/v1.php/apps/files_sharing/api/v1/deletedshares/{id}";
const V2_PENDING: &str = "/ocs/v2.php/apps/files_sharing/api/v1/shares/pending";
const V2_DELETED: &str = "/ocs/v2.php/apps/files_sharing/api/v1/deletedshares";
const V2_RESTORE: &str = "/ocs/v2.php/apps/files_sharing/api/v1/deletedshares/{id}";

/// `shareType` of a public link.
const SHARE_TYPE_LINK: i64 = 3;
/// `shareType` of a share with one user.
const SHARE_TYPE_USER: i64 = 0;
/// A share with a group (`shareType=1`): a role grant to an upstream group.
const SHARE_TYPE_GROUP: i64 = 1;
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
        .route(V1_SEND, post(send_email))
        .route(V2_SEND, post(send_email))
        .route(V1_PENDING, get(pending))
        .route(V2_PENDING, get(pending))
        .route(V1_DELETED, get(deleted))
        .route(V2_DELETED, get(deleted))
        .route(V1_RESTORE, post(restore))
        .route(V2_RESTORE, post(restore))
        .route_layer(middleware::from_fn_with_state(
            state.clone(),
            crate::interfaces::middleware::policy::policy_gate_layer,
        ))
        .layer(middleware::from_fn_with_state(
            state.clone(),
            super::share_numbers::layer,
        ))
        .layer(middleware::from_fn_with_state(state, basic_auth_middleware))
}

/// The `sharing` area, as upstream's `/api/shares` declares it: read to
/// list, write to change.
const POLICIES: [(&str, &str, Access); 18] = [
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
    ("POST", V1_SEND, Access::ReadWrite),
    ("POST", V2_SEND, Access::ReadWrite),
    ("GET", V1_PENDING, Access::ReadOnly),
    ("GET", V2_PENDING, Access::ReadOnly),
    ("GET", V1_DELETED, Access::ReadOnly),
    ("GET", V2_DELETED, Access::ReadOnly),
    ("POST", V1_RESTORE, Access::ReadWrite),
    ("POST", V2_RESTORE, Access::ReadWrite),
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

pub(super) fn ocs(uri: &Uri, status: StatusCode, message: &str, data: Value) -> Response {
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

pub(super) fn ocs_error(uri: &Uri, status: StatusCode, message: &str) -> Response {
    ocs(uri, status, message, json!([]))
}

/// The OCS rendering of an upstream error. The service already turned "not
/// yours" into not found; refused is what the caller can see but not share.
fn ocs_from(uri: &Uri, e: AppError) -> Response {
    let status = match e.status_code {
        s @ (StatusCode::FORBIDDEN | StatusCode::NOT_FOUND) => s,
        s if s.is_client_error() => StatusCode::BAD_REQUEST,
        s => s,
    };
    ocs_error(uri, status, &e.message)
}

// ───────────────────────────── parameters ──────────────────────────

/// Parameters from the query string and the body, form-encoded or JSON —
/// clients use all three. The body wins on a clash.
pub(super) fn params(uri: &Uri, headers: &HeaderMap, body: &[u8]) -> HashMap<String, String> {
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

/// Nextcloud's `expiration` value: the last second the link works.
fn format_expire(t: DateTime<Utc>) -> String {
    let day = (t - chrono::Duration::seconds(1)).date_naive();
    format!("{} 23:59:59", day.format("%Y-%m-%d"))
}

/// Which of Nextcloud's expiry settings a new share falls under.
#[derive(Clone, Copy)]
pub(crate) enum Expiry {
    /// Shares with people and groups.
    Internal,
    /// Shares with another server.
    Remote,
    /// Links and shares by mail.
    Link,
}

impl Expiry {
    /// `(default on, enforced, days, the days a user chose)` in `core`.
    fn keys(self) -> (&'static str, &'static str, &'static str, &'static str) {
        match self {
            Expiry::Internal => (
                "shareapi_default_internal_expire_date",
                "shareapi_enforce_internal_expire_date",
                "shareapi_internal_expire_after_n_days",
                "internal_defaultExpDays",
            ),
            Expiry::Remote => (
                "shareapi_default_remote_expire_date",
                "shareapi_enforce_remote_expire_date",
                "shareapi_remote_expire_after_n_days",
                "remote_defaultExpDays",
            ),
            Expiry::Link => (
                "shareapi_default_expire_date",
                "shareapi_enforce_expire_date",
                "shareapi_expire_after_n_days",
                "link_defaultExpDays",
            ),
        }
    }
}

/// The expiry of a new share, as Nextcloud's share manager decides it
/// from `expireDate` and the administrator's settings (app config): an
/// empty `expireDate` asks for none, a missing one gets the default when
/// one is configured, an enforced expiry must be there and within the
/// days allowed. Stored as the first moment the share no longer works.
pub(crate) async fn new_expiry(
    state: &AppState,
    kind: Expiry,
    given: Option<&String>,
) -> Result<Option<DateTime<Utc>>, (StatusCode, String)> {
    let mut date = match given.map(|s| s.trim()).filter(|s| !s.is_empty()) {
        Some(s) => Some(parse_expire(s).ok_or_else(|| {
            (
                StatusCode::NOT_FOUND,
                "Invalid date. Format must be YYYY-MM-DD".to_owned(),
            )
        })?),
        None => None,
    };
    let (default_key, enforce_key, days_key, chosen_key) = kind.keys();
    let default_on = super::app_config::flag(state, "core", default_key, false).await;
    let enforced = default_on && super::app_config::flag(state, "core", enforce_key, false).await;
    let none_asked = given.is_some_and(|s| s.trim().is_empty());
    if none_asked && !enforced {
        return Ok(None);
    }
    let max_days = super::app_config::number(state, "core", days_key, 7).await;
    let today = Utc::now().date_naive();
    let start_of = |d: NaiveDate| d.and_hms_opt(0, 0, 0).map(|t| t.and_utc());
    if let Some(t) = date
        && start_of(today).is_some_and(|start| t <= start)
    {
        return Err((
            StatusCode::NOT_FOUND,
            "Expiration date is in the past".to_owned(),
        ));
    }
    if date.is_none() && default_on {
        let days = super::app_config::number(state, "core", chosen_key, max_days)
            .await
            .min(max_days);
        date = start_of(today + chrono::Duration::days(days + 1));
    }
    if enforced {
        let Some(t) = date else {
            return Err((
                StatusCode::FORBIDDEN,
                "Expiration date is enforced".to_owned(),
            ));
        };
        if start_of(today + chrono::Duration::days(max_days + 1)).is_some_and(|max| t > max) {
            let unit = if max_days == 1 { "day" } else { "days" };
            return Err((
                StatusCode::NOT_FOUND,
                format!("Cannot set expiration date more than {max_days} {unit} in the future"),
            ));
        }
    }
    Ok(date)
}

// ───────────────────────────── extra metadata ──────────────────────

#[derive(Debug, Clone, Default, PartialEq, sqlx::FromRow)]
pub(crate) struct Meta {
    pub(crate) label: String,
    pub(crate) note: String,
    pub(crate) hide_download: bool,
    /// A file request (`link_rights::is_request`).
    pub(crate) file_request: bool,
}

async fn load_meta(state: &AppState, ids: &[Uuid]) -> HashMap<Uuid, Meta> {
    let Some(pool) = state.db_pool.as_deref() else {
        return HashMap::new();
    };
    #[derive(sqlx::FromRow)]
    struct Row {
        share_id: Uuid,
        #[sqlx(flatten)]
        meta: Meta,
    }
    let rows: Result<Vec<Row>, sqlx::Error> = sqlx::query_as(
        "SELECT share_id, label, note, hide_download, file_request FROM inplace.nc_share_meta
          WHERE share_id = ANY($1)",
    )
    .bind(ids)
    .fetch_all(pool)
    .await;
    match rows {
        Ok(rows) => rows.into_iter().map(|r| (r.share_id, r.meta)).collect(),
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
    write_meta(pool, id, meta)
        .await
        .map_err(|e| AppError::internal_error(format!("share metadata: {e}")))
}

/// Also the importer's.
pub(crate) async fn write_meta(
    pool: &sqlx::PgPool,
    id: Uuid,
    meta: &Meta,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO inplace.nc_share_meta (share_id, label, note, hide_download, file_request)
         VALUES ($1, $2, $3, $4, $5)
         ON CONFLICT (share_id) DO UPDATE
            SET label = EXCLUDED.label, note = EXCLUDED.note,
                hide_download = EXCLUDED.hide_download,
                file_request = EXCLUDED.file_request",
    )
    .bind(id)
    .bind(&meta.label)
    .bind(&meta.note)
    .bind(meta.hide_download)
    .bind(meta.file_request)
    .execute(pool)
    .await?;
    Ok(())
}

/// The `attributes` of a file request.
const FILE_REQUEST: &str = r#"[{"scope":"fileRequest","key":"enabled","value":true}]"#;

/// `attributes` that are not a list.
fn unreadable_attributes(p: &HashMap<String, String>) -> Option<&str> {
    let sent = p.get("attributes").filter(|a| !a.is_empty())?;
    asks_for_files(sent).is_none().then_some(sent)
}

fn refuse_attributes(uri: &Uri, sent: &str) -> Response {
    let message = format!("Invalid share attributes provided: \"{sent}\"");
    ocs_error(uri, StatusCode::BAD_REQUEST, &message)
}

/// Whether the `attributes` of a share make it a file request; `None` when
/// they are not a list.
pub(crate) fn asks_for_files(attributes: &str) -> Option<bool> {
    let list: Vec<Value> = serde_json::from_str(attributes).ok()?;
    Some(list.iter().any(|a| {
        a["scope"] == "fileRequest" && a["key"] == "enabled" && a["value"] == Value::Bool(true)
    }))
}

/// Apply `label`, `note`, `hideDownload` and `attributes` from the request;
/// `true` when any was present.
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
    if let Some(on) = p.get("attributes").and_then(|a| asks_for_files(a)) {
        meta.file_request = on;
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
    /// In whose files it is, when it was shared with the caller.
    owner: Option<Uuid>,
    /// The caller's permission bits on it.
    held: i64,
}

struct Ctx {
    state: Arc<AppState>,
    session: SharedNcSession,
    uid: String,
    display_name: String,
    mounts: tokio::sync::OnceCell<Vec<Mount>>,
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
            mounts: tokio::sync::OnceCell::new(),
        }
    }

    /// What others share with the caller, where it is in the caller's tree.
    async fn mounts(&self) -> Result<&[Mount], AppError> {
        self.mounts
            .get_or_try_init(|| share_mounts::mounts(&self.state, &self.session))
            .await
            .map(Vec::as_slice)
    }

    /// Where `r` is in the caller's tree, and through which incoming share.
    async fn place(&self, r: &ResolvedResource) -> Option<(String, Option<&Mount>)> {
        let (kind, id, path) = match r {
            ResolvedResource::File(f) => ("file", &f.id, &f.path),
            ResolvedResource::Folder(d) => ("folder", &d.id, &d.path),
        };
        let mounts = self.mounts().await.ok()?;
        if !mounts.is_empty() {
            // The item and the folders above it, the item first.
            let chain: Vec<(Uuid, String, Uuid)> = sqlx::query_as(
                "WITH RECURSIVE above(id, name, drive_id, up, n) AS (
                     SELECT id, name, drive_id, folder_id, 0 FROM storage.files
                      WHERE $1 = 'file' AND id = $2
                     UNION ALL
                     SELECT id, name, drive_id, parent_id, 0 FROM storage.folders
                      WHERE $1 = 'folder' AND id = $2
                     UNION ALL
                     SELECT f.id, f.name, f.drive_id, f.parent_id, n + 1
                       FROM storage.folders f JOIN above ON f.id = above.up
                 )
                 SELECT id, name, drive_id FROM above ORDER BY n",
            )
            .bind(kind)
            .bind(Uuid::parse_str(id).ok()?)
            .fetch_all(self.state.db_pool.as_deref()?)
            .await
            .ok()?;
            let own = self.session.require_chroot().ok()?.drive_id;
            if chain.first().is_some_and(|(_, _, drive)| *drive != own) {
                let mut below = String::new();
                for (id, name, _) in &chain {
                    if let Some(m) = mounts.iter().find(|m| m.resource_id == *id) {
                        return Some((format!("{}{below}", m.target), Some(m)));
                    }
                    below = format!("/{name}{below}");
                }
            }
        }
        Some((self.relative(path)?, None))
    }

    /// Whether the caller may share the item as its owner does.
    async fn owns(&self, resource: Resource) -> bool {
        let me = Subject::User(self.session.user.id);
        let engine = &self.state.authorization;
        engine
            .check(me, Permission::Share, resource)
            .await
            .unwrap_or(false)
    }

    /// The item of someone else's share `id` (a user or group share, or a
    /// link) that the caller received with the right to share it: on
    /// Nextcloud they see every share of it, but change only their own.
    async fn reshared_item(&self, id: Uuid) -> Option<(Uuid, Resource)> {
        let (by, resource) = match self.state.authorization.find_grant_full_by_id(id).await {
            Ok(Some((Subject::User(_) | Subject::Group(_), resource, by))) => (by, resource),
            _ => self.link_of(id).await?,
        };
        (by != self.session.user.id && self.reshares(resource).await).then_some((by, resource))
    }

    /// Whether the caller received `resource` (or a folder above it) with
    /// the right to share it.
    async fn reshares(&self, resource: Resource) -> bool {
        let Some(pool) = self.state.db_pool.as_deref() else {
            return false;
        };
        reshare::held(pool, self.session.user.id, resource)
            .await
            .is_ok_and(|h| !h.is_empty())
    }

    /// Nobody passes on more than they hold. Whoever may not share the item
    /// at all is told so by the grant handler.
    async fn may_give(
        &self,
        uri: &Uri,
        resource: Resource,
        item: &Item,
        bits: i64,
    ) -> Result<(), Response> {
        if item.held & 16 == 0 {
            return Ok(());
        }
        reshare::require(
            &self.state.authorization,
            self.session.user.id,
            resource,
            Give::Bits(bits),
        )
        .await
        .map_err(|_| {
            let why = format!(
                "You cannot share \"{}\" with more permission than you have yourself.",
                item.path
            );
            ocs_error(uri, StatusCode::FORBIDDEN, &why)
        })
    }

    /// As whom to look after the link `id`: its maker, when that is the
    /// caller or passed on what is the caller's. Anyone else is told that
    /// there is no such link.
    async fn maker(&self, id: Uuid) -> Uuid {
        let me = self.session.user.id;
        match self.link_of(id).await {
            Some((by, resource)) if by != me && self.owns(resource).await => by,
            _ => me,
        }
    }

    /// Who made the link `id`, and of what.
    async fn link_of(&self, id: Uuid) -> Option<(Uuid, Resource)> {
        link_rights::link_of(self.state.db_pool.as_deref()?, id).await
    }

    /// The permission bits of the links `ids` that have other than a
    /// read-only link's.
    async fn rights(&self, ids: &[Uuid]) -> HashMap<Uuid, i64> {
        let Some(pool) = self.state.db_pool.as_deref() else {
            return HashMap::new();
        };
        link_rights::load(pool, ids).await.unwrap_or_else(|e| {
            tracing::warn!(target: "oxicloud::inplace", error = %e, "link rights lookup failed");
            HashMap::new()
        })
    }

    /// Send `mails` about a share by mail.
    async fn mail(
        &self,
        share: &ShareDto,
        item: &Item,
        meta: &Meta,
        to: &share_mail::Sent,
        mails: &[share_mail::Mail<'_>],
    ) -> Result<(), ()> {
        let email = &*self.session.user.email;
        let about = share_mail::About {
            owner: &self.display_name,
            owner_email: if email.ends_with("@no-email.invalid") {
                ""
            } else {
                email
            },
            item: &item.name,
            url: &share.url,
            note: &meta.note,
            expires: share.expires_at,
        };
        share_mail::notify(&self.state, &about, to, mails).await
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

    /// `r` where it is in the caller's tree, or at `at`, inside that
    /// incoming share.
    async fn item_from(
        &self,
        r: ResolvedResource,
        at: Option<(String, Option<&Mount>)>,
    ) -> Option<Item> {
        let (path, mount) = match at {
            Some(at) => at,
            None => self.place(&r).await?,
        };
        let owner = mount.map(|m| m.owner_id);
        let is_folder = matches!(r, ResolvedResource::Folder(_));
        let held = match mount {
            Some(m) => m.share_bits(is_folder),
            None if is_folder => OWNER_FOLDER_PERMS,
            None => OWNER_FILE_PERMS,
        };
        match r {
            ResolvedResource::File(f) => {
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
                    owner,
                    held,
                })
            }
            ResolvedResource::Folder(d) => {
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
                    owner,
                    held,
                })
            }
        }
    }

    /// The item at `path` (relative to the session root), with its UUID.
    async fn resolve(&self, path: &str) -> Result<(String, Item), AppError> {
        let unknown = || AppError::not_found("Wrong path, file/folder does not exist");
        let mount = share_mounts::find(self.mounts().await?, path);
        let (chroot, sub) = match &mount {
            Some((m, rest)) => {
                share_mounts::side(&self.state, &self.session, Some(m), rest).await?
            }
            None => (self.session.require_chroot()?.clone(), path.to_owned()),
        };
        let internal = nc_to_internal_path(&chroot, &sub)?;
        let r = nc_resolve_or_fallback(&self.state, &internal, chroot.drive_id)
            .await
            .ok_or_else(unknown)?;
        let id = match &r {
            ResolvedResource::File(f) => f.id.clone(),
            ResolvedResource::Folder(d) => d.id.clone(),
        };
        let at = mount.map(|(m, _)| (format!("/{}", path.trim_matches('/')), Some(m)));
        let item = self.item_from(r, at).await.ok_or_else(unknown)?;
        Ok((id, item))
    }

    /// The item a link points at, read with the caller's permissions.
    async fn item_of(&self, share: &ShareDto) -> Option<Item> {
        self.item_by(share.item_type == "folder", &share.item_id)
            .await
    }

    /// The item with upstream id `id`, read with the caller's permissions.
    async fn item_by(&self, is_folder: bool, id: &str) -> Option<Item> {
        self.item_by_at(is_folder, id, None).await
    }

    async fn item_by_at(
        &self,
        is_folder: bool,
        id: &str,
        at: Option<(String, Option<&Mount>)>,
    ) -> Option<Item> {
        let caller = Subject::User(self.session.user.id);
        let r = if is_folder {
            self.state
                .applications
                .folder_service
                .get_folder_with_perms(id, caller)
                .await
                .ok()
                .map(ResolvedResource::Folder)?
        } else {
            use crate::application::ports::file_ports::FileRetrievalUseCase;
            self.state
                .applications
                .file_retrieval_service
                .get_file_with_perms(id, caller)
                .await
                .ok()
                .map(ResolvedResource::File)?
        };
        self.item_from(r, at).await
    }

    /// An incoming share, as `shared_with_me=true` lists it: at the
    /// recipient's mount target, owned by the sharer.
    async fn render_incoming(&self, m: &Mount) -> Option<Value> {
        let item = self
            .item_by_at(
                m.is_folder,
                &m.resource_id.to_string(),
                Some((m.target.clone(), Some(m))),
            )
            .await?;
        let share_type = if m.group_name.is_some() {
            SHARE_TYPE_GROUP
        } else {
            SHARE_TYPE_USER
        };
        let mut v = self
            .base(
                &m.grant_id.to_string(),
                share_type,
                m.stime,
                &item,
                m.granted_by,
            )
            .await;
        let bits = m.share_bits(m.is_folder);
        let (with, with_name) = match &m.group_name {
            Some(g) => (g.clone(), g.clone()),
            None => (self.uid.clone(), self.display_name.clone()),
        };
        let extra = json!({
            "can_edit": false,
            "can_delete": true,
            "permissions": bits,
            "is-mount-root": true,
            "file_target": m.target,
            "note": m.note,
            "expiration": null,
            "token": null,
            "share_with": with,
            "share_with_displayname": with_name,
            "share_with_displayname_unique": with,
        });
        if let Value::Object(e) = extra {
            v.extend(e);
        }
        let mut v = Value::Object(v);
        share_attributes::mark_one(&self.state, m.grant_id, &mut v).await;
        Some(v)
    }

    /// The fields every share type carries, for `item` shared by `by`.
    async fn base(
        &self,
        id: &str,
        share_type: i64,
        stime: i64,
        item: &Item,
        by: Uuid,
    ) -> serde_json::Map<String, Value> {
        let me = self.session.user.id;
        let who = async |id: Uuid| {
            if id == me {
                (self.uid.clone(), self.display_name.clone())
            } else {
                self.person(id, None).await
            }
        };
        let (by_uid, by_name) = who(by).await;
        let (owner_uid, owner_name) = who(item.owner.unwrap_or(me)).await;
        // The owner looks after everything others made of their files.
        let mine = by == me || item.owner.is_none();
        let v = json!({
            "id": id,
            "share_type": share_type,
            "uid_owner": by_uid,
            "displayname_owner": by_name,
            "can_edit": mine,
            "can_delete": mine,
            "stime": stime,
            "parent": null,
            "uid_file_owner": owner_uid,
            "displayname_file_owner": owner_name,
            "path": item.path,
            "item_type": if item.is_file { "file" } else { "folder" },
            "item_permissions": item.held,
            "is-mount-root": false,
            "mount-type": if item.owner.is_some() { "shared" } else { "" },
            "mimetype": item.mime,
            "has_preview": item.is_file && super::previews::has(&item.mime, &item.name, item.size),
            "storage_id": match item.owner {
                Some(_) => format!("shared::{}", item.path),
                None => format!("home::{}", self.uid),
            },
            "storage": 1,
            "item_source": item.nc_id,
            "file_source": item.nc_id,
            "file_parent": item.nc_parent,
            "file_target": format!("/{}", item.name),
            "item_size": item.size,
            "item_mtime": item.mtime,
            "send_password_by_talk": false,
            "mail_send": 0,
            "hide_download": 0,
            "attributes": null,
            "note": "",
            "label": "",
        });
        match v {
            Value::Object(m) => m,
            _ => serde_json::Map::new(),
        }
    }

    async fn render(&self, share: &ShareDto, item: &Item, meta: &Meta, bits: i64) -> Value {
        let by = Uuid::parse_str(&share.created_by).unwrap_or(self.session.user.id);
        let mut m = self
            .base(
                &share.id,
                SHARE_TYPE_LINK,
                share.created_at.timestamp(),
                item,
                by,
            )
            .await;
        let extra = json!({
            "permissions": bits,
            "expiration": share.expires_at.map(format_expire),
            "token": share.token,
            "note": meta.note,
            "label": meta.label,
            // Nextcloud sends the password hash; the hash stays on the
            // server here, and a placeholder says that one is set.
            "password": if share.has_password { Value::from("********") } else { Value::Null },
            "share_with": null,
            "share_with_displayname": "",
            "url": share.url,
            "hide_download": i64::from(meta.hide_download),
            "attributes": meta.file_request.then(|| FILE_REQUEST.to_owned()),
        });
        if let Value::Object(e) = extra {
            m.extend(e);
        }
        let mut v = Value::Object(m);
        if let Ok(id) = Uuid::parse_str(&share.id) {
            share_attributes::mark_one(&self.state, id, &mut v).await;
        }
        v
    }

    async fn render_user(&self, g: &UserShare, item: &Item) -> Value {
        let mut v = self.render_user_fields(g, item).await;
        share_attributes::mark_one(&self.state, g.id, &mut v).await;
        v
    }

    async fn render_user_fields(&self, g: &UserShare, item: &Item) -> Value {
        let kind = if g.group {
            SHARE_TYPE_GROUP
        } else {
            SHARE_TYPE_USER
        };
        let mut m = self
            .base(&g.id.to_string(), kind, g.granted_at, item, g.by)
            .await;
        m.insert("note".into(), g.note.clone().into());
        if g.group {
            m.insert("permissions".into(), g.bits().into());
            m.insert("expiration".into(), json!(g.expires_at.map(format_expire)));
            m.insert("token".into(), Value::Null);
            m.insert("password".into(), Value::Null);
            m.insert("share_with".into(), g.uid.clone().into());
            m.insert(
                "share_with_displayname".into(),
                g.display_name.clone().into(),
            );
            return Value::Object(m);
        }
        let extra = json!({
            "permissions": g.bits(),
            "expiration": g.expires_at.map(format_expire),
            "token": null,
            "password": null,
            "share_with": g.uid,
            "share_with_displayname": g.display_name,
            "share_with_displayname_unique": g.uid,
            "status": [],
        });
        if let Value::Object(e) = extra {
            m.extend(e);
        }
        Value::Object(m)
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
        let bits = match Uuid::parse_str(&share.id) {
            Ok(id) => self.rights(&[id]).await.remove(&id),
            Err(_) => None,
        };
        let bits = bits.unwrap_or(link_rights::READ_ONLY);
        let mut v = self.render(share, &item, &meta, bits).await;
        if let Ok(id) = Uuid::parse_str(&share.id) {
            Recipients::load(&self.state, &[id])
                .await
                .mark(&mut v, Some(id));
        }
        Ok(v)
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

/// A user share: one role grant on a file or folder, made by the caller.
struct UserShare {
    id: Uuid,
    /// A share with a group (`shareType=1`): `uid` and `display_name` are
    /// then the group's name, which is Nextcloud's group id.
    group: bool,
    is_folder: bool,
    item_id: Uuid,
    /// What it allows, in Nextcloud's bits, without sharing on.
    rights: i64,
    /// Whether the recipient may pass the item on.
    resharable: bool,
    /// Who made it: the caller, or someone who passed on the caller's item.
    by: Uuid,
    granted_at: i64,
    expires_at: Option<DateTime<Utc>>,
    uid: String,
    display_name: String,
    note: String,
}

impl UserShare {
    fn bits(&self) -> i64 {
        grant_rights::on_item(self.rights, self.is_folder) | if self.resharable { 16 } else { 0 }
    }

    fn resource(&self) -> Resource {
        if self.is_folder {
            Resource::Folder(self.item_id)
        } else {
            Resource::File(self.item_id)
        }
    }
}

pub(crate) fn resource_of(is_folder: bool, id: &str) -> Option<Resource> {
    let id = Uuid::parse_str(id).ok()?;
    Some(if is_folder {
        Resource::Folder(id)
    } else {
        Resource::File(id)
    })
}

/// Nextcloud's permission bits for a grant's permissions: read 1, update 2,
/// create 4, delete 8, share 16. Create and delete only mean something on
/// a folder, as in Nextcloud.
fn nc_permissions(perms: &[Permission], is_file: bool) -> i64 {
    let mut bits = 0;
    for p in perms {
        bits |= match p {
            Permission::Read => 1,
            Permission::Update => 2,
            Permission::Create if !is_file => 4,
            Permission::Delete if !is_file => 8,
            Permission::Share => 16,
            _ => 0,
        };
    }
    bits
}

/// The role that carries Nextcloud's permission bits. Upstream's roles are
/// coarser than the bits, so the smallest role covering what was asked is
/// chosen: any write bit is an editor, create alone a contributor, else a
/// viewer. The share bit is kept beside the grant (`reshare`).
pub(crate) fn role_for(bits: i64) -> RoleDto {
    if bits & (2 | 8) != 0 {
        RoleDto::Editor
    } else if bits & 4 != 0 {
        RoleDto::Contributor
    } else {
        RoleDto::Viewer
    }
}

/// The JSON body and status of an upstream handler's response.
async fn json_of(resp: Response) -> (StatusCode, Value) {
    let status = resp.status();
    let bytes = axum::body::to_bytes(resp.into_body(), 1024 * 1024)
        .await
        .unwrap_or_default();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

/// An upstream handler's refusal as an OCS error.
fn ocs_refusal(uri: &Uri, status: StatusCode, body: &Value) -> Response {
    let message = body
        .get("message")
        .or_else(|| body.get("error"))
        .and_then(Value::as_str)
        .unwrap_or("Could not change the share");
    let status = match status {
        StatusCode::NOT_FOUND | StatusCode::FORBIDDEN => status,
        s if s.is_client_error() => StatusCode::BAD_REQUEST,
        s => s,
    };
    ocs_error(uri, status, message)
}

impl Ctx {
    /// Nextcloud uid and display name of the account `user_id`.
    async fn person(&self, user_id: Uuid, username: Option<String>) -> (String, String) {
        person(self.state.db_pool.as_deref(), user_id, username).await
    }

    /// Every user share the caller made on a file or folder.
    async fn all_user_shares(&self) -> Result<Vec<UserShare>, AppError> {
        let authz = &self.state.authorization;
        let order = crate::application::dtos::grant_dto::OutgoingGrantOrderBy::default();
        let order = serde_json::to_value(order)
            .ok()
            .and_then(|v| v.as_str().map(str::to_owned))
            .unwrap_or_else(|| "first_shared_at".into());
        let mut out = Vec::new();
        let mut cursor = None;
        for _ in 0..1000 {
            let (page, next) = authz
                .list_outgoing_resources_paged(self.session.user.id, 200, cursor, &order, false)
                .await?;
            for r in page {
                let is_folder = match r.resource_type {
                    ResourceKind::File => false,
                    ResourceKind::Folder => true,
                    _ => continue,
                };
                for g in r.grants {
                    let group = match g.subject_type.as_str() {
                        "user" => false,
                        "group" => true,
                        _ => continue,
                    };
                    let (uid, display_name) = if group {
                        let Some(name) = self.group_name(g.subject_id).await else {
                            continue;
                        };
                        (name.clone(), name)
                    } else {
                        self.person(g.subject_id, Some(g.subject_display.clone()))
                            .await
                    };
                    out.push(UserShare {
                        id: g.grant_id,
                        group,
                        is_folder,
                        item_id: r.resource_id,
                        rights: nc_permissions(&g.permissions, false) & 15,
                        resharable: false,
                        by: self.session.user.id,
                        granted_at: g.granted_at.timestamp(),
                        expires_at: g.expires_at,
                        uid,
                        display_name,
                        note: String::new(),
                    });
                }
            }
            match next {
                Some(c) => cursor = Some(c),
                None => break,
            }
        }
        if let Some(pool) = self.state.db_pool.as_deref() {
            let ids: Vec<Uuid> = out.iter().map(|g| g.id).collect();
            let again = reshare::allowed(pool, &ids).await?;
            let rights = grant_rights::load(pool, &ids).await?;
            let mut notes = share_notes::load(pool, &ids)
                .await
                .map_err(|e| AppError::internal_error(format!("share notes: {e}")))?;
            for g in &mut out {
                g.resharable = again.contains(&g.id);
                g.rights = rights.get(&g.id).copied().unwrap_or(g.rights);
                g.note = notes.remove(&g.id).unwrap_or_default();
            }
        }
        Ok(out)
    }

    /// The user share `id`, if the caller made it or it is of the caller's
    /// item.
    async fn user_share(&self, id: Uuid) -> Option<UserShare> {
        let (_, resource, granter) = self
            .state
            .authorization
            .find_grant_full_by_id(id)
            .await
            .ok()??;
        if granter != self.session.user.id && !self.owns(resource).await {
            return None;
        }
        self.any_user_share(id).await
    }

    /// The user share `id`, whoever made it: for a caller who may see it.
    async fn any_user_share(&self, id: Uuid) -> Option<UserShare> {
        let authz = &self.state.authorization;
        let (subject, resource, granter) = authz.find_grant_full_by_id(id).await.ok()??;
        let (group, (uid, display_name)) = match subject {
            Subject::User(recipient) => (false, self.person(recipient, None).await),
            Subject::Group(g) => {
                let name = self.group_name(g).await?;
                (true, (name.clone(), name))
            }
            _ => return None,
        };
        let (is_folder, item_id) = match resource {
            Resource::File(f) => (false, f),
            Resource::Folder(f) => (true, f),
            _ => return None,
        };
        let grant = authz
            .list_grants_on_resource(resource)
            .await
            .ok()?
            .into_iter()
            .find(|g| g.id == id)?;
        Some(UserShare {
            id,
            group,
            is_folder,
            item_id,
            rights: grant_rights::load(self.state.db_pool.as_deref()?, &[id])
                .await
                .ok()?
                .remove(&id)
                .unwrap_or_else(|| grant_rights::of_role(grant.role)),
            resharable: !reshare::allowed(self.state.db_pool.as_deref()?, &[id])
                .await
                .ok()?
                .is_empty(),
            by: granter,
            granted_at: grant.granted_at.timestamp(),
            expires_at: grant.expires_at,
            uid,
            display_name,
            note: share_notes::load(self.state.db_pool.as_deref()?, &[id])
                .await
                .ok()?
                .remove(&id)
                .unwrap_or_default(),
        })
    }

    /// The name of group `id`, Nextcloud's group id.
    async fn group_name(&self, id: Uuid) -> Option<String> {
        let svc = self.state.subject_group_service.as_ref()?;
        svc.get_by_id(id).await.ok().map(|g| g.name.to_string())
    }

    /// The group named `name` (case-insensitive, as Nextcloud's group ids).
    async fn group_named(&self, name: &str) -> Option<Uuid> {
        let svc = self.state.subject_group_service.as_ref()?;
        svc.search_for_share(name, 50)
            .await
            .ok()?
            .into_iter()
            .find(|g| g.name.eq_ignore_ascii_case(name))
            .map(|g| g.id)
    }

    /// The grant of `subject` on `resource`, if someone else made it.
    async fn made_by_others(&self, subject: Subject, resource: Resource) -> Option<Uuid> {
        self.state
            .authorization
            .list_grants_on_resource(resource)
            .await
            .ok()?
            .into_iter()
            .find(|g| {
                g.subject == subject
                    && g.granted_by != self.session.user.id
                    && g.expires_at.is_none_or(|t| t > Utc::now())
            })
            .map(|g| g.id)
    }

    /// What others made of the caller's item `parent`, or with `inside` of
    /// what is directly in it: shares with people and links.
    async fn by_others(&self, parent: Uuid, inside: bool) -> Vec<(i64, Value)> {
        let Some(pool) = self.state.db_pool.as_deref() else {
            return Vec::new();
        };
        // Links by their own row: the grant of one that takes uploads
        // without showing anything is not on the folder.
        let rows: Vec<(Uuid, bool, String, Uuid)> = sqlx::query_as(
            "WITH items AS (
                 SELECT $2 AS id WHERE NOT $3
                 UNION ALL SELECT id FROM storage.folders WHERE $3 AND parent_id = $2
                 UNION ALL SELECT id FROM storage.files WHERE $3 AND folder_id = $2)
             SELECT g.id, FALSE, g.resource_type::text, g.resource_id
               FROM storage.role_grants g
              WHERE g.resource_type::text IN ('file', 'folder') AND g.granted_by <> $1
                AND g.resource_id IN (SELECT id FROM items)
                AND g.subject_type::text <> 'token'
                AND NOT (g.subject_type::text = 'user' AND g.subject_id = $1)
                AND (g.expires_at IS NULL OR g.expires_at > now())
             UNION ALL
             SELECT s.id, TRUE, s.item_type, s.item_id::uuid
               FROM storage.shares s
              WHERE s.created_by <> $1 AND s.item_id IN (SELECT id::text FROM items)",
        )
        .bind(self.session.user.id)
        .bind(parent)
        .bind(inside)
        .fetch_all(pool)
        .await
        .unwrap_or_default();
        let mut out = Vec::new();
        for (id, is_link, kind, item) in rows {
            let Some(resource) = resource_of(kind == "folder", &item.to_string()) else {
                continue;
            };
            if !self.owns(resource).await && !self.reshares(resource).await {
                continue;
            }
            if is_link {
                let Some((by, _)) = self.link_of(id).await else {
                    continue;
                };
                if let Ok(svc) = self.shares()
                    && let Ok(link) = svc.get_shared_link(id, by).await
                    && let Ok(v) = self.render_one(&link).await
                {
                    out.push((link.created_at.timestamp(), v));
                }
            } else if let Some(g) = self.any_user_share(id).await
                && let Some(v) = self.render_user_share(&g).await
            {
                out.push((g.granted_at, v));
            }
        }
        out
    }

    /// The caller no longer wants what was shared with them. A share with
    /// them ends; one with a group they are in is only out of their tree.
    async fn give_up(&self, m: &Mount) -> Result<(), AppError> {
        if m.group_name.is_some() {
            return share_mounts::hide(&self.state, &self.session, m)
                .await
                .map(|_| ());
        }
        let me = self.session.user.id;
        let resource = if m.is_folder {
            Resource::Folder(m.resource_id)
        } else {
            Resource::File(m.resource_id)
        };
        self.state
            .authorization
            .clear_role(Subject::User(me), resource)
            .await?;
        tracing::info!(
            target: "audit",
            event = "role_grant.given_up",
            caller_id = %me,
            grant_id = %m.grant_id,
            granter_id = %m.granted_by,
            resource_type = resource.type_str(),
            resource_id = %resource.id(),
            "🗑️ recipient gave up a share",
        );
        Ok(())
    }

    async fn render_user_share(&self, g: &UserShare) -> Option<Value> {
        let item = self.item_by(g.is_folder, &g.item_id.to_string()).await?;
        Some(self.render_user(g, &item).await)
    }
}

/// `POST shares` with `shareType=1`: a role grant for the group
/// `shareWith` (its name) through upstream's grant handler, which decides
/// whether the caller may share with it.
async fn create_group_share(
    ctx: &Ctx,
    auth: AuthUser,
    uri: &Uri,
    p: &HashMap<String, String>,
    item_id: &str,
    item: &Item,
) -> Response {
    let invalid = || ocs_error(uri, StatusCode::NOT_FOUND, "Please specify a valid group");
    let Some(with) = p
        .get("shareWith")
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
    else {
        return invalid();
    };
    let Some(group) = ctx.group_named(with).await else {
        return invalid();
    };
    let to = super::share_rules::To::Group(with);
    if let Err(message) = super::share_rules::may_share(&ctx.state, ctx.session.user.id, to).await {
        return ocs_error(uri, StatusCode::FORBIDDEN, message);
    }
    grant_share(
        ctx,
        auth,
        uri,
        p,
        item_id,
        item,
        SubjectInputDto::Group { id: group },
    )
    .await
}

/// `POST shares` with `shareType=0`: a role grant for the user `shareWith`
/// through upstream's grant handler.
async fn create_user_share(
    ctx: &Ctx,
    auth: AuthUser,
    uri: &Uri,
    p: &HashMap<String, String>,
    item_id: &str,
    item: &Item,
) -> Response {
    let Some(with) = p
        .get("shareWith")
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
    else {
        return ocs_error(uri, StatusCode::NOT_FOUND, "Please specify a valid user");
    };
    let Some(pool) = ctx.state.db_pool.as_deref() else {
        return ocs_error(uri, StatusCode::NOT_FOUND, "Please specify a valid user");
    };
    let Some(auth_svc) = ctx.state.auth_service.as_ref() else {
        return ocs_error(uri, StatusCode::NOT_FOUND, "Please specify a valid user");
    };
    // Upstream usernames are lowercase; Nextcloud uids are matched
    // case-insensitively. Upstream's lookup applies its visibility rules
    // and audit line, and answers "not found" for anyone the caller may not
    // see.
    let recipient = match auth_svc
        .auth_application_service
        .get_user_profile_by_username_with_perms(
            ctx.session.user.id,
            &with.to_ascii_lowercase(),
            ctx.state.core.config.features.expose_system_users,
            pool,
        )
        .await
        .ok()
        .and_then(|u| Uuid::parse_str(&u.id).ok())
    {
        Some(id) => id,
        None => return ocs_error(uri, StatusCode::NOT_FOUND, "Please specify a valid user"),
    };
    if recipient == ctx.session.user.id {
        return ocs_error(uri, StatusCode::BAD_REQUEST, "You cannot share to yourself");
    }
    let to = super::share_rules::To::User(recipient);
    if let Err(message) = super::share_rules::may_share(&ctx.state, ctx.session.user.id, to).await {
        return ocs_error(uri, StatusCode::FORBIDDEN, message);
    }
    grant_share(
        ctx,
        auth,
        uri,
        p,
        item_id,
        item,
        SubjectInputDto::User { id: recipient },
    )
    .await
}

/// The grant behind a user or group share, with `permissions` and
/// `expireDate` from the request.
async fn grant_share(
    ctx: &Ctx,
    auth: AuthUser,
    uri: &Uri,
    p: &HashMap<String, String>,
    item_id: &str,
    item: &Item,
    subject: SubjectInputDto,
) -> Response {
    let bits = p.get("permissions").map_or("31", String::as_str);
    let bits = match grant_rights::asked(bits, !item.is_file, true) {
        Ok(bits) => bits,
        Err(why) => return ocs_error(uri, StatusCode::FORBIDDEN, why),
    };
    let expires_at = match new_expiry(&ctx.state, Expiry::Internal, p.get("expireDate")).await {
        Ok(t) => t,
        Err((status, message)) => return ocs_error(uri, status, &message),
    };
    let attributes = match share_attributes::parse(p.get("attributes")) {
        Ok(a) => a,
        Err(message) => return ocs_error(uri, StatusCode::BAD_REQUEST, message),
    };
    let Ok(resource_id) = Uuid::parse_str(item_id) else {
        return ocs_error(
            uri,
            StatusCode::NOT_FOUND,
            "Wrong path, file/folder does not exist",
        );
    };
    let resource = if item.is_file {
        Resource::File(resource_id)
    } else {
        Resource::Folder(resource_id)
    };
    let to = match &subject {
        SubjectInputDto::User { id } => Some(Subject::User(*id)),
        SubjectInputDto::Group { id } => Some(Subject::Group(*id)),
        _ => None,
    };
    if item.owner.is_some() && item.owner == to.and_then(|s| s.user_id()) {
        return ocs_error(
            uri,
            StatusCode::FORBIDDEN,
            "Cannot share with the share owner",
        );
    }
    // Nextcloud answers with the share that is there and leaves it as it is.
    // Only for whoever may share the item at all, which the grant handler
    // says to everyone else.
    if let Some(to) = to
        && let Some(id) = ctx.made_by_others(to, resource).await
        && (ctx.owns(resource).await || item.held & 16 != 0)
        && let Some(g) = ctx.any_user_share(id).await
    {
        return ocs(uri, StatusCode::OK, "", ctx.render_user(&g, item).await);
    }
    if let Err(refused) = ctx.may_give(uri, resource, item, bits).await {
        return refused;
    }
    let dto = CreateGrantDto {
        subject,
        resource: ResourceDto {
            kind: if item.is_file {
                ResourceTypeDto::File
            } else {
                ResourceTypeDto::Folder
            },
            id: resource_id,
        },
        role: role_for(bits),
        expires_at,
    };
    let resp = grant_handler::create_grant(State(ctx.state.clone()), auth, Json(dto))
        .await
        .into_response();
    let (status, body) = json_of(resp).await;
    if !status.is_success() {
        return ocs_refusal(uri, status, &body);
    }
    let Some(id) = body
        .pointer("/grants/0/id")
        .and_then(Value::as_str)
        .and_then(|s| Uuid::parse_str(s).ok())
    else {
        return ocs_error(uri, StatusCode::INTERNAL_SERVER_ERROR, "share not created");
    };
    let engine = &ctx.state.authorization;
    if let Err(e) = grant_rights::change(engine, id, bits).await {
        return ocs_from(uri, e.into());
    }
    let pool = engine.pool();
    if let Err(e) = reshare::allow(pool, id, bits & 16 != 0).await {
        return ocs_from(uri, e.into());
    }
    let inherited = share_attributes::view_only(pool, ctx.session.user.id, resource).await;
    if let Some(a) = share_attributes::settle(attributes, inherited)
        && let Err(e) = share_attributes::save(pool, id, &a).await
    {
        return ocs_from(uri, e.into());
    }
    if let Some(refused) = keep_note(ctx, uri, p, id).await {
        return refused;
    }
    match ctx.user_share(id).await {
        Some(g) => ocs(uri, StatusCode::OK, "", ctx.render_user(&g, item).await),
        None => ocs_error(
            uri,
            StatusCode::INTERNAL_SERVER_ERROR,
            "share not found after creation",
        ),
    }
}

/// `PUT shares/{id}` on a user share: `permissions` and `expireDate`
/// through upstream's role reconciliation.
async fn update_user_share(
    ctx: &Ctx,
    auth: AuthUser,
    uri: &Uri,
    p: &HashMap<String, String>,
    g: UserShare,
) -> Response {
    let expires_at = match p.get("expireDate").filter(|s| !s.is_empty()) {
        Some(s) => match parse_expire(s) {
            Some(t) => Some(t),
            None => {
                return ocs_error(
                    uri,
                    StatusCode::BAD_REQUEST,
                    "Invalid date. Format must be YYYY-MM-DD",
                );
            }
        },
        None => g.expires_at,
    };
    let attributes = match share_attributes::parse(p.get("attributes")) {
        Ok(a) => a,
        Err(message) => return ocs_error(uri, StatusCode::BAD_REQUEST, message),
    };
    let asked = match p
        .get("permissions")
        .map(|s| grant_rights::asked(s, g.is_folder, false))
    {
        Some(Err(why)) => return ocs_error(uri, StatusCode::FORBIDDEN, why),
        Some(Ok(bits)) => Some(bits),
        None => None,
    };
    if let Some(bits) = asked
        && let Some(item) = ctx.item_by(g.is_folder, &g.item_id.to_string()).await
        && let Err(refused) = ctx.may_give(uri, g.resource(), &item, bits).await
    {
        return refused;
    }
    let role = role_for(asked.unwrap_or_else(|| g.bits()));
    let unknown = || {
        ocs_error(
            uri,
            StatusCode::NOT_FOUND,
            "Wrong share ID, share does not exist",
        )
    };
    let Some(recipient) = recipient_of(ctx, g.id).await else {
        return unknown();
    };
    if g.by == ctx.session.user.id {
        let dto = UpdateGrantRoleDto {
            subject: recipient,
            resource: ResourceDto {
                kind: if g.is_folder {
                    ResourceTypeDto::Folder
                } else {
                    ResourceTypeDto::File
                },
                id: g.item_id,
            },
            role,
            expires_at,
        };
        let resp = grant_handler::set_role(State(ctx.state.clone()), auth, Json(dto))
            .await
            .into_response();
        let (status, body) = json_of(resp).await;
        if !status.is_success() {
            return ocs_refusal(uri, status, &body);
        }
    } else {
        // Someone passed on what is the caller's (`user_share` has checked
        // that). It stays theirs, which upstream's handler would change.
        let (subject, role) = (Subject::from(recipient), Role::from(role));
        if let Err(e) = ctx
            .state
            .authorization
            .set_role(g.by, subject, role, g.resource(), expires_at)
            .await
        {
            return ocs_from(uri, e.into());
        }
        tracing::info!(
            target: "audit",
            event = "nc_reshare.changed_by_owner",
            caller_id = %ctx.session.user.id,
            granted_by = %g.by,
            subject_id = %subject.id(),
            resource_type = g.resource().type_str(),
            resource_id = %g.item_id,
            role = role.as_str(),
            "🔁 owner changed a share that a recipient made",
        );
    }
    let pool = ctx.state.authorization.pool();
    if let Some(bits) = asked {
        let engine = &ctx.state.authorization;
        if let Err(e) = grant_rights::change(engine, g.id, bits).await {
            return ocs_from(uri, e.into());
        }
        if let Err(e) = reshare::allow(pool, g.id, bits & 16 != 0).await {
            return ocs_from(uri, e.into());
        }
    }
    // What its maker received view-only stays so (`share_attributes`).
    if attributes.is_some() {
        let inherited = share_attributes::view_only(pool, g.by, g.resource()).await;
        if let Some(a) = share_attributes::settle(attributes, inherited)
            && let Err(e) = share_attributes::save(pool, g.id, &a).await
        {
            return ocs_from(uri, e.into());
        }
    }
    if let Some(refused) = keep_note(ctx, uri, p, g.id).await {
        return refused;
    }
    match ctx.user_share(g.id).await {
        Some(g) => match ctx.render_user_share(&g).await {
            Some(v) => ocs(uri, StatusCode::OK, "", v),
            None => unknown(),
        },
        None => unknown(),
    }
}

/// Keep the `note` of the request, if it has one, with the share `id`, which
/// the caller has just been let make or change.
async fn keep_note(
    ctx: &Ctx,
    uri: &Uri,
    p: &HashMap<String, String>,
    id: Uuid,
) -> Option<Response> {
    let e = share_notes::write(ctx.state.authorization.pool(), id, p.get("note")?)
        .await
        .err()?;
    let e = AppError::internal_error(format!("share note: {e}"));
    Some(ocs_from(uri, e))
}

async fn recipient_of(ctx: &Ctx, id: Uuid) -> Option<SubjectDto> {
    match ctx
        .state
        .authorization
        .find_grant_full_by_id(id)
        .await
        .ok()??
    {
        (Subject::User(u), _, _) => Some(SubjectDto {
            kind: SubjectTypeDto::User,
            id: u,
        }),
        (Subject::Group(g), _, _) => Some(SubjectDto {
            kind: SubjectTypeDto::Group,
            id: g,
        }),
        _ => None,
    }
}

/// The share a client names, by its number or its UUID.
async fn share_id(state: &AppState, uri: &Uri, id: &str) -> Result<Uuid, Response> {
    let found = match state.db_pool.as_deref() {
        Some(pool) => super::share_numbers::resolve(pool, id).await,
        None => Uuid::parse_str(id).ok(),
    };
    found.ok_or_else(|| {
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
/// `shared_with_me=true` lists shares from others, at the targets they are
/// mounted at in the caller's tree (`share_mounts`); `path` narrows to one.
async fn list(
    State(state): State<Arc<AppState>>,
    session: SharedNcSession,
    uri: Uri,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let ctx = Ctx::new(state, session).await;
    if flag(&q, "shared_with_me") {
        let mounts = match ctx.mounts().await {
            Ok(m) => m,
            Err(e) => return ocs_from(&uri, e),
        };
        let want = q.get("path").map(|p| format!("/{}", p.trim_matches('/')));
        let mut out = Vec::new();
        for m in mounts
            .iter()
            .filter(|m| want.as_ref().is_none_or(|w| *w == m.target))
        {
            if let Some(v) = ctx.render_incoming(m).await {
                out.push(v);
            }
        }
        return ocs(&uri, StatusCode::OK, "", Value::Array(out));
    }
    let links = match ctx.all_links().await {
        Ok(l) => l,
        Err(e) => return ocs_from(&uri, e),
    };
    let want_path = q.get("path").map(|p| format!("/{}", p.trim_matches('/')));
    let subfiles = flag(&q, "subfiles");
    let with_reshares = want_path.is_some() && flag(&q, "reshares");
    let mut out = Vec::new();
    if let Some(p) = &want_path {
        match ctx.resolve(p).await {
            Ok((id, _)) if flag(&q, "reshares") => {
                if let Ok(id) = Uuid::parse_str(&id) {
                    out = ctx.by_others(id, subfiles).await;
                }
            }
            Ok(_) => {}
            // The root of a share from another server is not an item here,
            // but what the caller reshared of it is listed at its path.
            Err(_)
                if federated_reshare::mount_root(&ctx.state, ctx.session.user.id, p)
                    .await
                    .is_some() => {}
            Err(e) => return ocs_from(&uri, e),
        }
    }
    let ids: Vec<Uuid> = links
        .iter()
        .filter_map(|s| Uuid::parse_str(&s.id).ok())
        .collect();
    let metas = load_meta(&ctx.state, &ids).await;
    let sent = Recipients::load(&ctx.state, &ids).await;
    let rights = ctx.rights(&ids).await;
    let wanted = |item: &Item| match &want_path {
        None => true,
        Some(p) if subfiles => {
            let parent = item.path.rsplit_once('/').map_or("", |(d, _)| d);
            let parent = if parent.is_empty() { "/" } else { parent };
            parent == p.as_str()
        }
        Some(p) => item.path == *p,
    };
    for share in &links {
        let Some(item) = ctx.item_of(share).await else {
            continue;
        };
        if !wanted(&item) {
            continue;
        }
        let id = Uuid::parse_str(&share.id).ok();
        // What another server asked for in its user's name is that user's
        // share: the reference lists it only among the reshares of a path.
        if !with_reshares && id.is_some_and(|id| sent.reshared(id)) {
            continue;
        }
        let meta = id
            .and_then(|id| metas.get(&id).cloned())
            .unwrap_or_default();
        let bits = id.and_then(|id| rights.get(&id).copied());
        let bits = bits.unwrap_or(link_rights::READ_ONLY);
        let mut v = ctx.render(share, &item, &meta, bits).await;
        sent.mark(&mut v, id);
        out.push((share.created_at.timestamp(), v));
    }
    let users = match ctx.all_user_shares().await {
        Ok(u) => u,
        Err(e) => return ocs_from(&uri, e),
    };
    for g in &users {
        let Some(item) = ctx.item_by(g.is_folder, &g.item_id.to_string()).await else {
            continue;
        };
        if wanted(&item) {
            out.push((g.granted_at, ctx.render_user(g, &item).await));
        }
    }
    // Shares the caller made of what other servers share with them.
    for r in federated_reshare::mine(&ctx.state, ctx.session.user.id).await {
        if want_path
            .as_deref()
            .is_none_or(|p| federated_reshare::at(&r, p, subfiles))
        {
            let v = federated_reshare::render(&r, &ctx.uid, &ctx.display_name);
            out.push((v["stime"].as_i64().unwrap_or_default(), v));
        }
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
    auth: AuthUser,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if body.len() > MAX_BODY {
        return ocs_error(&uri, StatusCode::BAD_REQUEST, "request too large");
    }
    let p = params(&uri, &headers, &body);
    let ctx = Ctx::new(state, session).await;
    let Some(path) = p.get("path") else {
        return ocs_error(
            &uri,
            StatusCode::NOT_FOUND,
            "Please specify a file or folder path",
        );
    };
    if path.trim_matches('/').is_empty() {
        return ocs_error(
            &uri,
            StatusCode::FORBIDDEN,
            "You cannot share your home folder.",
        );
    }
    let share_type: i64 = p
        .get("shareType")
        .and_then(|s| s.parse().ok())
        .unwrap_or(-1);
    if ![
        SHARE_TYPE_LINK,
        SHARE_TYPE_USER,
        SHARE_TYPE_GROUP,
        share_mail::SHARE_TYPE_MAIL,
        outgoing::SHARE_TYPE_REMOTE,
    ]
    .contains(&share_type)
    {
        return ocs_error(
            &uri,
            StatusCode::BAD_REQUEST,
            "Only user, group, link and mail shares are supported on this server",
        );
    }
    if let Err(message) = super::share_rules::may_share(
        &ctx.state,
        ctx.session.user.id,
        super::share_rules::To::Anyone,
    )
    .await
    {
        return ocs_error(&uri, StatusCode::FORBIDDEN, message);
    }
    if share_type == outgoing::SHARE_TYPE_REMOTE
        && let Some(m) = federated_reshare::mount_root(&ctx.state, ctx.session.user.id, path).await
    {
        return reshare_remotely(&ctx, &uri, &p, &m).await;
    }
    if let Some(sent) = unreadable_attributes(&p) {
        return refuse_attributes(&uri, sent);
    }
    let (item_id, item) = match ctx.resolve(path).await {
        Ok(r) => r,
        Err(e) => return ocs_from(&uri, e),
    };
    if share_type == SHARE_TYPE_USER {
        return create_user_share(&ctx, auth, &uri, &p, &item_id, &item).await;
    }
    if share_type == SHARE_TYPE_GROUP {
        return create_group_share(&ctx, auth, &uri, &p, &item_id, &item).await;
    }
    let remote = share_type == outgoing::SHARE_TYPE_REMOTE;
    if remote && let Err(r) = may_share_remotely(&ctx, &uri, &p, Some(&item_id)).await {
        return r;
    }
    let bits = match link_rights::asked(&p, !item.is_file) {
        Ok(Some(b)) => b,
        // A federated share grants everything unless told otherwise, as on
        // Nextcloud (31 on a folder, 19 on a file).
        Ok(None) if remote && item.is_file => link_rights::READ_ONLY | link_rights::UPDATE,
        Ok(None) if remote => {
            link_rights::READ_ONLY | link_rights::UPDATE | link_rights::CREATE | link_rights::DELETE
        }
        Ok(None) => link_rights::READ_ONLY,
        Err(e) => return ocs_error(&uri, StatusCode::BAD_REQUEST, e),
    };
    let Some(resource) = resource_of(!item.is_file, &item_id) else {
        return ocs_error(
            &uri,
            StatusCode::NOT_FOUND,
            "Wrong path, file/folder does not exist",
        );
    };
    if let Err(refused) = ctx.may_give(&uri, resource, &item, bits).await {
        return refused;
    }
    let me = ctx.session.user.id;
    let engine = &ctx.state.authorization;
    if let Err(e) = link_rights::require(engine, me, resource, bits).await {
        return ocs_from(&uri, e.into());
    }
    // A share by mail is a link that remembers its recipient.
    let mail = if share_type == share_mail::SHARE_TYPE_MAIL {
        let to = p.get("shareWith").map(|s| s.trim()).unwrap_or_default();
        // Whom a file request goes to is told afterwards.
        let request = p.get("attributes").and_then(|a| asks_for_files(a)) == Some(true);
        if to.is_empty() && !request {
            return ocs_error(
                &uri,
                StatusCode::FORBIDDEN,
                "Share recipient should not be empty",
            );
        }
        let Some(sent) = share_mail::Sent::read(to, p.get("attributes")) else {
            return ocs_error(
                &uri,
                StatusCode::NOT_FOUND,
                "Please specify a valid email address",
            );
        };
        if !to.is_empty()
            && share_mail::already_sent(&ctx.state, ctx.session.user.id, &item_id, to).await
        {
            return ocs_error(&uri, StatusCode::FORBIDDEN, "Failed to create share.");
        }
        Some(sent)
    } else {
        None
    };
    let kind = if remote { Expiry::Remote } else { Expiry::Link };
    let expires_at = match new_expiry(&ctx.state, kind, p.get("expireDate")).await {
        Ok(t) => t,
        Err((status, message)) => return ocs_error(&uri, status, &message),
    };
    // Links and shares by mail, as Nextcloud enforces it.
    if !remote
        && p.get("password").is_none_or(|s| s.is_empty())
        && super::app_config::flag(&ctx.state, "core", "shareapi_enforce_links_password", false)
            .await
    {
        return ocs_error(
            &uri,
            StatusCode::FORBIDDEN,
            "Passwords are enforced for link and mail shares",
        );
    }
    let dto = CreateShareDto {
        item_id,
        item_name: Some(item.name.clone()),
        item_type: if item.is_file { "file" } else { "folder" }.into(),
        password: p.get("password").filter(|s| !s.is_empty()).cloned(),
        expires_at,
        max_downloads: None,
    };
    let attributes = match share_attributes::parse(p.get("attributes")) {
        Ok(a) => a,
        Err(message) => return ocs_error(&uri, StatusCode::BAD_REQUEST, message),
    };
    let pool = engine.pool();
    let inherited = share_attributes::view_only(pool, me, resource).await;
    let share = match new_link(&ctx.state, me, resource, dto, bits).await {
        Ok(s) => s,
        Err(e) => return ocs_from(&uri, e),
    };
    let mut meta = Meta::default();
    // A link of something view-only hides its download, as on Nextcloud.
    let hide = inherited && !meta.hide_download;
    if (apply_meta(&mut meta, &p) || hide)
        && let Ok(id) = Uuid::parse_str(&share.id)
    {
        meta.hide_download |= inherited;
        if let Err(e) = save_meta(&ctx.state, id, &meta).await {
            return ocs_from(&uri, e);
        }
    }
    if let Some(a) = share_attributes::settle(attributes, inherited)
        && let Ok(id) = Uuid::parse_str(&share.id)
        && let Err(e) = share_attributes::save(pool, id, &a).await
    {
        return ocs_from(&uri, e.into());
    }
    let mut out = ctx.render(&share, &item, &meta, bits).await;
    if remote {
        let to = p.get("shareWith").map(|s| s.trim()).unwrap_or_default();
        if let Err(r) = offer_remotely(&ctx, &uri, &share, &item, to).await {
            return r;
        }
        outgoing::mark(
            &mut out,
            &outgoing::Remote {
                share_with: to.to_owned(),
                shared_by: None,
            },
        );
    }
    if let Some(to) = &mail {
        if let Err(r) = send_by_mail(&ctx, &uri, &share, &item, &meta, to, &p).await {
            return r;
        }
        share_mail::mark(&mut out, to);
    }
    ocs(&uri, StatusCode::OK, "", out)
}

/// A user's Nextcloud uid and display name, as shares show them.
pub(crate) async fn person(
    pool: Option<&sqlx::PgPool>,
    user_id: Uuid,
    username: Option<String>,
) -> (String, String) {
    let username = match username {
        Some(u) => u,
        None => match pool {
            Some(p) => {
                sqlx::query_scalar::<_, String>("SELECT username FROM auth.users WHERE id = $1")
                    .bind(user_id)
                    .fetch_optional(p)
                    .await
                    .ok()
                    .flatten()
                    .unwrap_or_default()
            }
            None => String::new(),
        },
    };
    let uid = super::nc_uid::resolve(pool, user_id, &Arc::from(username.as_str()))
        .await
        .to_string();
    let display = super::nc_profile::display_name(pool, user_id, &uid)
        .await
        .to_string();
    (uid, display)
}

/// A new link of `me`'s on `resource` granting `bits`: what the OCS API
/// makes, and what another server's request to reshare one makes
/// (`federation::reshare`). A link whose rights cannot be set is withdrawn
/// again: as it is, it could show what it must not.
pub(crate) async fn new_link(
    state: &AppState,
    me: Uuid,
    resource: Resource,
    dto: CreateShareDto,
    bits: i64,
) -> Result<ShareDto, AppError> {
    let svc = state
        .applications
        .share_service
        .as_ref()
        .ok_or_else(|| AppError::not_found("sharing is disabled"))?;
    let share = svc.create_shared_link(me, dto).await?;
    if bits != link_rights::READ_ONLY {
        let set = match Uuid::parse_str(&share.id) {
            Ok(id) => link_rights::change(&state.authorization, me, id, resource, bits).await,
            Err(_) => Err(DomainError::internal_error("Share", "link id")),
        };
        if let Err(e) = set {
            if let Ok(id) = Uuid::parse_str(&share.id)
                && let Err(e) = svc.delete_shared_link(id, me).await
            {
                tracing::error!(target: "oxicloud::inplace", error = %e, share_id = %id,
                    "could not withdraw a link whose rights were not set");
            }
            return Err(e.into());
        }
    }
    Ok(share)
}

/// The checks before a share with another server, with the reference's
/// answers.
async fn may_share_remotely(
    ctx: &Ctx,
    uri: &Uri,
    p: &HashMap<String, String>,
    item_id: Option<&str>,
) -> Result<(), Response> {
    let Some(to) = p.get("shareWith") else {
        return Err(ocs_error(
            uri,
            StatusCode::NOT_FOUND,
            "Please specify a valid federated account ID",
        ));
    };
    if outgoing::recipient(to).is_none() {
        return Err(ocs_error(uri, StatusCode::FORBIDDEN, "Invalid cloud id"));
    }
    if !super::federation::outgoing() {
        tracing::info!(
            target: "audit",
            event = "federation.share_rejected",
            reason = "outgoing_disabled",
            caller_id = %ctx.session.user.id,
            "👮🏻‍♂️ federated share refused: sharing with other servers is switched off",
        );
        return Err(ocs_error(
            uri,
            StatusCode::FORBIDDEN,
            "Failed to create share.",
        ));
    }
    if let Some(item_id) = item_id
        && outgoing::already_shared(&ctx.state, ctx.session.user.id, item_id, to).await
    {
        return Err(ocs_error(
            uri,
            StatusCode::FORBIDDEN,
            "Failed to create share.",
        ));
    }
    Ok(())
}

/// Share a share received from another server on with an account on a
/// third: its owner's server makes the share (`federation::reshare`).
async fn reshare_remotely(
    ctx: &Ctx,
    uri: &Uri,
    p: &HashMap<String, String>,
    m: &federated_reshare::Received,
) -> Response {
    if let Err(r) = may_share_remotely(ctx, uri, p, None).await {
        return r;
    }
    let asked = match link_rights::asked(p, true) {
        Ok(b) => b,
        Err(e) => return ocs_error(uri, StatusCode::BAD_REQUEST, e),
    };
    let to = p.get("shareWith").map(|s| s.trim()).unwrap_or_default();
    match federated_reshare::request(&ctx.state, ctx.session.user.id, m, to, asked).await {
        Ok(r) => ocs(
            uri,
            StatusCode::OK,
            "",
            federated_reshare::render(&r, &ctx.uid, &ctx.display_name),
        ),
        Err(federated_reshare::Refused(status, message)) => ocs_error(uri, status, &message),
    }
}

/// Offer a new link to the recipient's server. Like Nextcloud, a share the
/// other server did not take is withdrawn again.
async fn offer_remotely(
    ctx: &Ctx,
    uri: &Uri,
    share: &ShareDto,
    item: &Item,
    to: &str,
) -> Result<(), Response> {
    let failed = || ocs_error(uri, StatusCode::FORBIDDEN, "Failed to create share.");
    let id = Uuid::parse_str(&share.id).map_err(|_| failed())?;
    let (owner_uid, owner_name) = match item.owner {
        Some(o) => ctx.person(o, None).await,
        None => (ctx.uid.to_string(), ctx.display_name.to_string()),
    };
    let offer = outgoing::Offer {
        share_id: id,
        token: &share.token,
        name: &item.name,
        owner_uid: &owner_uid,
        owner_name: &owner_name,
        sender_uid: &ctx.uid,
        sender_name: &ctx.display_name,
        sender_cloud: None,
    };
    match outgoing::offer(&ctx.state, &offer, to).await {
        Ok(_) => Ok(()),
        Err(e) => {
            tracing::warn!(target: "oxicloud::nc", "federated share to {to} not delivered: {e}");
            if let Ok(svc) = ctx.shares()
                && let Err(e) = svc.delete_shared_link(id, ctx.session.user.id).await
            {
                tracing::warn!(target: "oxicloud::inplace", error = %e, "could not withdraw undelivered federated share");
            }
            Err(failed())
        }
    }
}

/// Whom links that were sent somewhere went to: by mail, or to another
/// server. Either makes a rendered link look like the reference's share
/// of that type.
struct Recipients {
    mails: HashMap<Uuid, share_mail::Sent>,
    remotes: HashMap<Uuid, outgoing::Remote>,
}

impl Recipients {
    async fn load(state: &AppState, ids: &[Uuid]) -> Self {
        Self {
            mails: share_mail::load(state, ids).await,
            remotes: outgoing::load(state, ids).await,
        }
    }

    /// Whether the link `id` is a reshare another server asked for.
    fn reshared(&self, id: Uuid) -> bool {
        self.remotes.get(&id).is_some_and(|r| r.shared_by.is_some())
    }

    fn mark(&self, v: &mut Value, id: Option<Uuid>) {
        let Some(id) = id else { return };
        if let Some(to) = self.mails.get(&id) {
            share_mail::mark(v, to);
        } else if let Some(to) = self.remotes.get(&id) {
            outgoing::mark(v, to);
        }
    }
}

/// Record and mail a new share by mail. Like Nextcloud, a share whose mail
/// fails is withdrawn again, so nobody holds a link that never arrived.
async fn send_by_mail(
    ctx: &Ctx,
    uri: &Uri,
    share: &ShareDto,
    item: &Item,
    meta: &Meta,
    to: &share_mail::Sent,
    p: &HashMap<String, String>,
) -> Result<(), Response> {
    let id = Uuid::parse_str(&share.id).map_err(|_| {
        ocs_error(
            uri,
            StatusCode::INTERNAL_SERVER_ERROR,
            "Failed to create share.",
        )
    })?;
    let mut mails = Vec::new();
    // Clients that send later say so.
    if p.get("sendMail").is_none_or(|v| v != "false" && v != "0") {
        mails.push(share_mail::Mail::Link);
        if let Some(password) = p.get("password").filter(|s| !s.is_empty()) {
            mails.push(share_mail::Mail::Password(password));
        }
    }
    let sent = match share_mail::save(&ctx.state, id, to).await {
        Ok(()) => ctx.mail(share, item, meta, to, &mails).await.is_ok(),
        Err(_) => false,
    };
    if sent {
        return Ok(());
    }
    if let Ok(svc) = ctx.shares()
        && let Err(e) = svc.delete_shared_link(id, ctx.session.user.id).await
    {
        tracing::warn!(target: "oxicloud::inplace", error = %e, "could not withdraw unsent share by mail");
    }
    Err(ocs_error(
        uri,
        StatusCode::FORBIDDEN,
        "Failed to send share by email.",
    ))
}

/// `GET shares/{id}` — a list of one, as Nextcloud answers.
/// Shares waiting for the caller's consent. A share is in the recipient's
/// tree at once here, as with Nextcloud's default setting.
async fn pending(uri: Uri) -> Response {
    ocs(&uri, StatusCode::OK, "", json!([]))
}

/// What Nextcloud puts before the id of a share it lists as deleted.
use super::share_numbers::DELETED_PREFIX;

/// The shares the caller took out of their tree.
async fn deleted(
    State(state): State<Arc<AppState>>,
    session: SharedNcSession,
    uri: Uri,
) -> Response {
    let ctx = Ctx::new(state, session).await;
    let hidden = match share_mounts::hidden(&ctx.state, ctx.session.user.id).await {
        Ok(h) => h,
        Err(e) => return ocs_from(&uri, e),
    };
    let mut out = Vec::new();
    for m in &hidden {
        if let Some(mut v) = ctx.render_incoming(m).await {
            v["id"] = format!("{DELETED_PREFIX}{}", m.grant_id).into();
            v["permissions"] = 0.into();
            out.push(v);
        }
    }
    ocs(&uri, StatusCode::OK, "", Value::Array(out))
}

/// Put one of them back.
async fn restore(
    State(state): State<Arc<AppState>>,
    session: SharedNcSession,
    uri: Uri,
    Path(id): Path<String>,
) -> Response {
    let me = session.user.id;
    let id = share_id(&state, &uri, id.strip_prefix(DELETED_PREFIX).unwrap_or(&id)).await;
    let hidden = match share_mounts::hidden(&state, me).await {
        Ok(h) => h,
        Err(e) => return ocs_from(&uri, e),
    };
    let Some(m) = id
        .ok()
        .and_then(|id| hidden.iter().find(|m| m.grant_id == id))
    else {
        return ocs_error(&uri, StatusCode::NOT_FOUND, "Share not found");
    };
    match share_mounts::restore(&state, me, m).await {
        Ok(()) => ocs(&uri, StatusCode::OK, "", json!([])),
        Err(e) => ocs_from(&uri, e),
    }
}

async fn fetch(
    State(state): State<Arc<AppState>>,
    session: SharedNcSession,
    uri: Uri,
    Path(id): Path<String>,
) -> Response {
    let id = match share_id(&state, &uri, &id).await {
        Ok(id) => id,
        Err(r) => return r,
    };
    let ctx = Ctx::new(state, session).await;
    let maker = ctx.maker(id).await;
    let share = match ctx.shares() {
        Ok(s) => s.get_shared_link(id, maker).await.map_err(AppError::from),
        Err(e) => Err(e),
    };
    match share {
        Ok(share) => match ctx.render_one(&share).await {
            Ok(v) => ocs(&uri, StatusCode::OK, "", json!([v])),
            Err(e) => ocs_from(&uri, e),
        },
        Err(e) => match ctx.user_share(id).await {
            Some(g) => match ctx.render_user_share(&g).await {
                Some(v) => ocs(&uri, StatusCode::OK, "", json!([v])),
                None => ocs_from(&uri, e),
            },
            None if let Some(r) =
                federated_reshare::find(&ctx.state, ctx.session.user.id, id).await =>
            {
                let v = federated_reshare::render(&r, &ctx.uid, &ctx.display_name);
                ocs(&uri, StatusCode::OK, "", json!([v]))
            }
            None if let Some((by, _)) = ctx.reshared_item(id).await => {
                let link = match ctx.shares() {
                    Ok(svc) => svc.get_shared_link(id, by).await.ok(),
                    Err(_) => None,
                };
                let v = match link {
                    Some(link) => ctx.render_one(&link).await.ok(),
                    None => match ctx.any_user_share(id).await {
                        Some(g) => ctx.render_user_share(&g).await,
                        None => None,
                    },
                };
                match v {
                    Some(v) => ocs(&uri, StatusCode::OK, "", json!([v])),
                    None => ocs_from(&uri, e),
                }
            }
            // What someone shares with the caller.
            None => {
                let m = ctx.mounts().await.ok();
                match m.and_then(|m| m.iter().find(|m| m.grant_id == id)) {
                    Some(m) => match ctx.render_incoming(m).await {
                        Some(v) => ocs(&uri, StatusCode::OK, "", json!([v])),
                        None => ocs_from(&uri, e),
                    },
                    None => ocs_from(&uri, e),
                }
            }
        },
    }
}

/// `PUT shares/{id}` — `password` (empty removes it), `expireDate`,
/// `label`, `note`, `hideDownload`.
async fn update(
    State(state): State<Arc<AppState>>,
    session: SharedNcSession,
    auth: AuthUser,
    uri: Uri,
    headers: HeaderMap,
    Path(id): Path<String>,
    body: Bytes,
) -> Response {
    if body.len() > MAX_BODY {
        return ocs_error(&uri, StatusCode::BAD_REQUEST, "request too large");
    }
    let id = match share_id(&state, &uri, &id).await {
        Ok(id) => id,
        Err(r) => return r,
    };
    let p = params(&uri, &headers, &body);
    if let Some(sent) = unreadable_attributes(&p) {
        return refuse_attributes(&uri, sent);
    }
    let ctx = Ctx::new(state, session).await;
    let maker = ctx.maker(id).await;
    let svc = match ctx.shares() {
        Ok(s) => s,
        Err(e) => return ocs_from(&uri, e),
    };
    // Ownership first, so a stranger's id is "does not exist" before any
    // metadata is touched.
    if let Err(e) = svc.get_shared_link(id, maker).await {
        return match ctx.user_share(id).await {
            Some(g) => update_user_share(&ctx, auth, &uri, &p, g).await,
            None if ctx
                .mounts()
                .await
                .is_ok_and(|m| m.iter().any(|m| m.grant_id == id))
                || ctx.reshared_item(id).await.is_some() =>
            {
                tracing::info!(
                    target: "audit",
                    event = "nc_share.rejected",
                    reason = "edit_others_share",
                    caller_id = %ctx.session.user.id,
                    share_id = %id,
                    "👮🏻‍♂️ a recipient may not edit someone else's share",
                );
                ocs_error(
                    &uri,
                    StatusCode::FORBIDDEN,
                    "You are not allowed to edit incoming shares",
                )
            }
            None => ocs_from(&uri, e.into()),
        };
    }
    let Some((_, resource)) = ctx.link_of(id).await else {
        return ocs_error(
            &uri,
            StatusCode::NOT_FOUND,
            "Wrong share ID, share does not exist",
        );
    };
    let bits = match link_rights::asked(&p, matches!(resource, Resource::Folder(_))) {
        Ok(b) => b,
        Err(e) => return ocs_error(&uri, StatusCode::BAD_REQUEST, e),
    };
    let engine = &ctx.state.authorization;
    let bits = match bits {
        Some(b) => b,
        None => match link_rights::of(engine.pool(), id).await {
            Ok(b) => b,
            Err(e) => return ocs_from(&uri, e.into()),
        },
    };
    // Also when the rights stay: who lost them does not look after the link.
    if let Err(e) = link_rights::change(engine, ctx.session.user.id, id, resource, bits).await {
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
    // Removing the password of a link while passwords are enforced.
    if p.get("password").is_some_and(|s| s.is_empty())
        && super::app_config::flag(&ctx.state, "core", "shareapi_enforce_links_password", false)
            .await
    {
        return ocs_error(&uri, StatusCode::BAD_REQUEST, "Failed to update share.");
    }
    let share = if p.contains_key("password") || expires_at.is_some() {
        let dto = UpdateShareDto {
            password: p.get("password").cloned(),
            expires_at,
            max_downloads: None,
        };
        match svc.update_shared_link(id, maker, dto).await {
            Ok(s) => s,
            Err(e) => return ocs_from(&uri, e.into()),
        }
    } else {
        match svc.get_shared_link(id, maker).await {
            Ok(s) => s,
            Err(e) => return ocs_from(&uri, e.into()),
        }
    };
    let mut meta = load_meta(&ctx.state, &[id])
        .await
        .remove(&id)
        .unwrap_or_default();
    let note_before = meta.note.clone();
    let attributes = match share_attributes::parse(p.get("attributes")) {
        Ok(a) => a,
        Err(message) => return ocs_error(&uri, StatusCode::BAD_REQUEST, message),
    };
    // A link of something its maker received view-only keeps its
    // download hidden, as on Nextcloud.
    let inherited = share_attributes::view_only(engine.pool(), maker, resource).await;
    let changed = apply_meta(&mut meta, &p);
    let hidden_again = inherited && !meta.hide_download;
    meta.hide_download |= inherited;
    if (changed || hidden_again)
        && let Err(e) = save_meta(&ctx.state, id, &meta).await
    {
        return ocs_from(&uri, e);
    }
    if attributes.is_some()
        && let Some(a) = share_attributes::settle(attributes, inherited)
        && let Err(e) = share_attributes::save(engine.pool(), id, &a).await
    {
        return ocs_from(&uri, e.into());
    }
    match ctx.item_of(&share).await {
        Some(item) => {
            let mut v = ctx.render(&share, &item, &meta, bits).await;
            if let Some(mut to) = share_mail::load(&ctx.state, &[id]).await.remove(&id) {
                if p.contains_key("attributes") {
                    let Some(sent) = share_mail::Sent::read(&to.email, p.get("attributes")) else {
                        return ocs_error(
                            &uri,
                            StatusCode::NOT_FOUND,
                            "Please specify a valid email address",
                        );
                    };
                    if let Err(e) = share_mail::save(&ctx.state, id, &sent).await {
                        return ocs_from(&uri, e);
                    }
                    to = sent;
                }
                let mut mails = Vec::new();
                if let Some(password) = p.get("password").filter(|s| !s.is_empty()) {
                    mails.push(share_mail::Mail::Password(password));
                }
                if !meta.note.is_empty() && meta.note != note_before {
                    mails.push(share_mail::Mail::Note);
                }
                // The change stands without its mail; `send-email` repeats it.
                let _ = ctx.mail(&share, &item, &meta, &to, &mails).await;
                share_mail::mark(&mut v, &to);
            } else if let Some(to) = outgoing::load(&ctx.state, &[id]).await.get(&id) {
                // Nextcloud tells the other server nothing of a change.
                outgoing::mark(&mut v, to);
            }
            ocs(&uri, StatusCode::OK, "", v)
        }
        None => ocs_error(
            &uri,
            StatusCode::NOT_FOUND,
            "Wrong share ID, share does not exist",
        ),
    }
}

/// `POST shares/{id}/send-email`: the mail with the link once more, and the
/// password when the client still has it.
async fn send_email(
    State(state): State<Arc<AppState>>,
    session: SharedNcSession,
    uri: Uri,
    headers: HeaderMap,
    Path(id): Path<String>,
    body: Bytes,
) -> Response {
    let id = match share_id(&state, &uri, &id).await {
        Ok(id) => id,
        Err(r) => return r,
    };
    let p = params(&uri, &headers, &body);
    let ctx = Ctx::new(state, session).await;
    let maker = ctx.maker(id).await;
    let unknown = || {
        ocs_error(
            &uri,
            StatusCode::NOT_FOUND,
            "Wrong share ID, share does not exist",
        )
    };
    let share = match ctx.shares() {
        Ok(svc) => svc.get_shared_link(id, maker).await,
        Err(e) => return ocs_from(&uri, e),
    };
    let Ok(share) = share else {
        return unknown();
    };
    let Some(item) = ctx.item_of(&share).await else {
        return unknown();
    };
    let sent = share_mail::load(&ctx.state, &[id]).await.remove(&id);
    // A link has nobody to write to; Nextcloud answers OK all the same.
    let Some(to) = sent else {
        return ocs(&uri, StatusCode::OK, "", json!([]));
    };
    let meta = load_meta(&ctx.state, &[id])
        .await
        .remove(&id)
        .unwrap_or_default();
    let mut mails = vec![share_mail::Mail::Link];
    if let Some(password) = p.get("password").filter(|s| !s.is_empty()) {
        mails.push(share_mail::Mail::Password(password));
    }
    match ctx.mail(&share, &item, &meta, &to, &mails).await {
        Ok(()) => ocs(&uri, StatusCode::OK, "", json!([])),
        Err(()) => ocs_error(
            &uri,
            StatusCode::INTERNAL_SERVER_ERROR,
            "Failed to send share by email.",
        ),
    }
}

/// `DELETE shares/{id}`.
async fn remove(
    State(state): State<Arc<AppState>>,
    session: SharedNcSession,
    auth: AuthUser,
    uri: Uri,
    Path(id): Path<String>,
) -> Response {
    let id = match share_id(&state, &uri, &id).await {
        Ok(id) => id,
        Err(r) => return r,
    };
    let ctx = Ctx::new(state, session).await;
    let maker = ctx.maker(id).await;
    let svc = match ctx.shares() {
        Ok(s) => s,
        Err(e) => return ocs_from(&uri, e),
    };
    if svc.get_shared_link(id, maker).await.is_err() {
        // Not a link of the caller's: a user share they made, revoked by
        // upstream's grant handler (which authorizes and audits it).
        if ctx.user_share(id).await.is_none() {
            let got = match ctx.mounts().await {
                Ok(m) => m.iter().find(|m| m.grant_id == id),
                Err(e) => return ocs_from(&uri, e),
            };
            if let Some(m) = got {
                return match ctx.give_up(m).await {
                    Ok(()) => ocs(&uri, StatusCode::OK, "", json!([])),
                    Err(e) => ocs_from(&uri, e),
                };
            }
            if let Some(r) = federated_reshare::find(&ctx.state, ctx.session.user.id, id).await {
                return match federated_reshare::withdraw(&ctx.state, &r).await {
                    Ok(()) => ocs(&uri, StatusCode::OK, "", json!([])),
                    Err(e) => ocs_from(&uri, AppError::internal_error(e.to_string())),
                };
            }
            if let Some((by, resource)) = ctx.reshared_item(id).await {
                tracing::info!(
                    target: "audit",
                    event = "nc_share.rejected",
                    reason = "delete_others_share",
                    caller_id = %ctx.session.user.id,
                    share_id = %id,
                    granter_id = %by,
                    resource_type = resource.type_str(),
                    resource_id = %resource.id(),
                    "👮🏻‍♂️ a resharer may not delete someone else's share",
                );
                return ocs_error(&uri, StatusCode::FORBIDDEN, "Could not delete share");
            }
            return ocs_error(
                &uri,
                StatusCode::NOT_FOUND,
                "Wrong share ID, share does not exist",
            );
        }
        let resp =
            grant_handler::revoke_grant(State(ctx.state.clone()), auth, Path(id.to_string()))
                .await
                .into_response();
        let (status, body) = json_of(resp).await;
        return if status.is_success() {
            ocs(&uri, StatusCode::OK, "", json!([]))
        } else {
            ocs_refusal(&uri, status, &body)
        };
    }
    let remote = outgoing::before_removal(&ctx.state, id).await;
    let resharer = federated_reshare::before_removal(&ctx.state, id).await;
    match svc.delete_shared_link(id, maker).await {
        // The metadata row goes with the share (foreign key cascade).
        Ok(()) => {
            if let Some(r) = remote {
                outgoing::removed(&ctx.state, &r).await;
            }
            if let Some(r) = resharer {
                federated_reshare::revoked(&ctx.state, r).await;
            }
            ocs(&uri, StatusCode::OK, "", json!([]))
        }
        Err(e) => ocs_from(&uri, e.into()),
    }
}

/// Scopes for an app password carried over from Nextcloud, or minted by
/// the layer for a Nextcloud client: the app password default plus
/// `sharing:rw`, because on Nextcloud every app password with file access
/// can create shares and links (decision nc-app-password-sharing.md).
/// Upstream's default for a hand-made app password stays `sharing:ro`.
pub fn nextcloud_app_password_scopes() -> crate::application::ports::scope_ports::ScopeSet {
    use crate::application::ports::scope_ports::{Access, CredentialKind, Scope};
    CredentialKind::AppPassword
        .default_scopes()
        .with(Scope::Sharing, Access::ReadWrite)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Regression it would catch: app passwords were clamped to
    /// `sharing:ro`, so a Nextcloud client's share dialog could not create
    /// a share or link (403), unlike on Nextcloud. Pairings ask for `:rw`
    /// and the ceiling lets them; a hand-made app password still defaults
    /// to `:ro` (decision nc-app-password-sharing.md).
    #[test]
    fn nextcloud_pairings_may_create_shares() {
        use crate::application::ports::scope_ports::{Access, CredentialKind, Scope};
        use crate::application::services::nextcloud_client_profile::suggested_scopes;
        let ap = CredentialKind::AppPassword;
        assert!(ap.ceiling().allows(Scope::Sharing, Access::ReadWrite));
        assert!(
            !ap.default_scopes()
                .allows(Scope::Sharing, Access::ReadWrite)
        );
        for ua in [
            "Mozilla/5.0 (Linux) mirall/3.15.0 (Nextcloud, ubuntu-6.8 ClientArchitecture: x86_64)",
            "Mozilla/5.0 (Android) Nextcloud-android/30.0.0",
        ] {
            let granted = ap
                .effective(Some(&suggested_scopes(Some(ua)).to_wire()))
                .unwrap();
            assert!(granted.allows(Scope::Sharing, Access::ReadWrite), "{ua}");
        }
        let carried = nextcloud_app_password_scopes();
        assert!(carried.allows(Scope::Sharing, Access::ReadWrite));
        assert!(ap.effective(Some(&carried.to_wire())).is_ok());
        // Security and admin stay out of reach.
        assert!(!ap.ceiling().allows(Scope::Security, Access::ReadOnly));
        assert!(!ap.ceiling().allows(Scope::Admin, Access::ReadOnly));
    }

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
    /// that day, and `expiration` echoes the same day back with its last
    /// second, as Nextcloud 35 shows it (00:00:00 was a mismatch the share
    /// sheets displayed).
    #[test]
    fn expire_date_round_trips_as_the_last_valid_day() {
        let t = parse_expire("2030-01-31").unwrap();
        assert_eq!(t.to_rfc3339(), "2030-02-01T00:00:00+00:00");
        assert_eq!(format_expire(t), "2030-01-31 23:59:59");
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
