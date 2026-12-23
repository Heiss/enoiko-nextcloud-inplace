//! Nextcloud's activity stream (decision `nc-activity.md`).
//!
//! `/ocs/v2.php/apps/activity/api/v2/activity[/{filter}]`, which the
//! desktop client's activity tab, the phones and the web sidebar read.
//! Layer schema step 14 queues what happened from triggers on the file
//! tables; [`drain`] turns the queue into one row per user who sees the
//! item, with the path in that user's tree; the handlers render the rows
//! the way Nextcloud 35.0.4 does, measured.
//!
//! Changes to files and folders (created, changed, renamed, moved,
//! deleted, restored) reach the owner and everyone the item is shared
//! with, each with the path in their own tree; shares made and taken back
//! reach the sharer and the user they were for.

use std::collections::HashMap;
use std::sync::Arc;

use axum::{
    Router,
    extract::{Path, Query, State},
    http::{HeaderMap, HeaderValue, StatusCode, Uri},
    middleware,
    response::{IntoResponse, Response},
    routing::get,
};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

use super::language::{self, Language};
use super::shares::{ocs, ocs_error};
use crate::application::ports::scope_ports::{Access, Condition, Op, Scope};
use crate::application::services::scope_table::{PolicyRegistry, Site};
use crate::common::di::AppState;
use crate::interfaces::middleware::auth::AuthUser;
use crate::interfaces::nextcloud::basic_auth_middleware::basic_auth_middleware;

const STREAM: &str = "/ocs/v2.php/apps/activity/api/v2/activity";
const FILTERED: &str = "/ocs/v2.php/apps/activity/api/v2/activity/{filter}";
const FILTERS: &str = "/ocs/v2.php/apps/activity/api/v2/activity/filters";

const POLICIES: [(&str, &str); 3] = [("GET", STREAM), ("GET", FILTERED), ("GET", FILTERS)];

/// Nextcloud's default page and its ceiling.
const DEFAULT_LIMIT: i64 = 50;
const MAX_LIMIT: i64 = 500;

/// How many queued events one pass of [`drain`] takes.
const BATCH: i64 = 500;

/// Nextcloud's default `activity_expire_days`.
pub const KEEP_DAYS: i32 = 365;

/// `inplace.nc_activity.kind`. The triggers of layer schema steps 14 and 19
/// write the first nine; the others so far only come with an import from Nextcloud.
pub mod kind {
    pub const CREATED: &str = "created";
    pub const CHANGED: &str = "changed";
    pub const RENAMED: &str = "renamed";
    pub const MOVED: &str = "moved";
    pub const DELETED: &str = "deleted";
    pub const RESTORED: &str = "restored";
    pub const SHARED: &str = "shared";
    pub const UNSHARED: &str = "unshared";
    pub const COMMENTED: &str = "commented";
    /// A recipient removed the share from their own files.
    pub const LEFT: &str = "left";
    /// Uploaded by a visitor of a public link.
    pub const PUBLIC_CREATED: &str = "public_created";
    /// Downloaded over a public link.
    pub const DOWNLOADED: &str = "downloaded";
    pub const FAVORITED: &str = "favorited";
    pub const UNFAVORITED: &str = "unfavorited";
}

pub fn routes(state: Arc<AppState>) -> Router<Arc<AppState>> {
    Router::new()
        .route(STREAM, get(stream))
        .route(FILTERS, get(filters))
        .route(FILTERED, get(filtered))
        .route_layer(middleware::from_fn_with_state(
            state.clone(),
            crate::interfaces::middleware::policy::policy_gate_layer,
        ))
        .layer(middleware::from_fn_with_state(state, basic_auth_middleware))
}

/// Reading what happened to one's files is reading files.
pub fn declare_policies(reg: &mut PolicyRegistry) {
    for (method, path) in POLICIES {
        reg.declare(
            Site::Exact(Op::Rest(method, path)),
            vec![Condition::scope(Scope::Files, Access::ReadOnly)],
        );
    }
}

pub fn non_spec_ops() -> Vec<Op> {
    POLICIES.iter().map(|(m, p)| Op::Rest(m, p)).collect()
}

/// The capability block, advertised now that the stream answers.
pub fn capability() -> Value {
    json!({ "apiv2": ["filters", "filters-api", "previews", "rich-strings"] })
}

// ───────────────────────────── fan-out ─────────────────────────────

/// Move up to [`BATCH`] queued events into the streams of the users who
/// see them, in one transaction: an event leaves the queue only together
/// with its rows. Returns how many events were taken.
pub async fn drain(pool: &PgPool) -> Result<u64, sqlx::Error> {
    let mut tx = pool.begin().await?;
    let taken: i64 = sqlx::query_scalar(
        "WITH RECURSIVE taken AS (
             DELETE FROM inplace.nc_activity_queue
              WHERE id IN (SELECT id FROM inplace.nc_activity_queue
                            ORDER BY id LIMIT $1 FOR UPDATE SKIP LOCKED)
             RETURNING *
         ),
         -- A client moves an item and gives it a new name in one request;
         -- upstream does one after the other. Nextcloud has one entry.
         pair AS (
             SELECT m.id AS moved, r.id AS renamed, r.name
               FROM taken m, LATERAL (
                    SELECT n.* FROM taken n
                     WHERE n.object_id = m.object_id AND n.id > m.id
                     ORDER BY n.id LIMIT 1) r
              WHERE m.kind = 'moved' AND r.kind = 'renamed' AND r.old_name = m.name
                AND r.actor IS NOT DISTINCT FROM m.actor
                AND r.at - m.at < interval '1 second'
         ), q AS (
             -- An actor deleted since the change is shown as nobody, as the
             -- table's ON DELETE SET NULL does for older entries; one such
             -- row used to fail the whole batch, and every retry with it.
             SELECT t.id, t.object_kind, t.object_id, t.kind, au.id AS actor, t.drive_id,
                    coalesce(p.name, t.name) AS name, t.dir, t.old_name, t.old_dir,
                    t.dest_folder, t.parent, t.subject_type, t.subject_id, t.comment_id, t.at
               FROM taken t LEFT JOIN pair p ON p.moved = t.id
               LEFT JOIN auth.users au ON au.id = t.actor
              WHERE t.id NOT IN (SELECT renamed FROM pair)
         ), placed AS (
             SELECT q.*, d.default_for_user AS owner,
                    concat_ws('/', nullif(q.dir, ''), q.name) AS p
               FROM q JOIN storage.drives d ON d.id = q.drive_id
               JOIN auth.users du ON du.id = d.default_for_user
              WHERE d.default_for_user IS NOT NULL AND q.dir IS NOT NULL AND q.name IS NOT NULL
         ),
         -- Every grant on the item or a folder above it that existed when
         -- the change happened: the worker runs later.
         anc AS (
             SELECT pl.id AS qid, replace(l, '_', '-')::uuid AS folder_id
               FROM placed pl
               JOIN storage.folders pf ON pf.id = pl.parent,
                    LATERAL unnest(string_to_array(ltree2text(pf.lpath), '.')) l
              WHERE pl.kind NOT IN ('shared', 'unshared')
         ), hit AS (
             SELECT a.qid, g.resource_type::text AS resource_type, g.resource_id,
                    g.subject_type::text AS subject_type, g.subject_id
               FROM anc a JOIN storage.role_grants g
                 ON g.resource_type::text = 'folder' AND g.resource_id = a.folder_id
              WHERE g.role::text <> 'owner' AND (g.expires_at IS NULL OR g.expires_at > now())
                AND g.granted_at <= (SELECT at FROM placed WHERE id = a.qid)
             UNION ALL
             SELECT pl.id, g.resource_type::text, g.resource_id, g.subject_type::text, g.subject_id
               FROM placed pl JOIN storage.role_grants g
                 ON g.resource_type::text = pl.object_kind AND g.resource_id = pl.object_id
              WHERE pl.kind NOT IN ('shared', 'unshared') AND g.granted_at <= pl.at
                AND g.role::text <> 'owner' AND (g.expires_at IS NULL OR g.expires_at > now())
         ), grp(qid, resource_type, resource_id, group_id) AS (
             SELECT qid, resource_type, resource_id, subject_id FROM hit
              WHERE subject_type = 'group'
             UNION
             SELECT grp.qid, grp.resource_type, grp.resource_id, sgm.member_group_id
               FROM grp JOIN auth.subject_group_members sgm
                 ON sgm.group_id = grp.group_id AND sgm.member_group_id IS NOT NULL
         ), reach AS (
             SELECT qid, resource_type, resource_id, subject_id AS user_id FROM hit
              WHERE subject_type = 'user'
             UNION
             SELECT g.qid, g.resource_type, g.resource_id, sgm.member_user_id
               FROM grp g JOIN auth.subject_group_members sgm
                 ON sgm.group_id = g.group_id AND sgm.member_user_id IS NOT NULL
         ),
         -- One mount per recipient and item: the deepest share wins.
         mount AS (
             SELECT DISTINCT ON (r.qid, r.user_id)
                    r.qid, r.user_id, r.resource_id,
                    coalesce(ltrim(t.target, '/'), coalesce(rfo.name, rfi.name)) AS name,
                    concat_ws('/',
                        nullif(inplace.nc_folder_rel(coalesce(rfo.parent_id, rfi.folder_id),
                                                     d.root_folder_id), ''),
                        coalesce(rfo.name, rfi.name)) AS rp
               FROM reach r
               JOIN placed pl ON pl.id = r.qid
               JOIN storage.drives d ON d.id = pl.drive_id
               LEFT JOIN storage.folders rfo ON r.resource_type = 'folder' AND rfo.id = r.resource_id
               LEFT JOIN storage.files rfi ON r.resource_type = 'file' AND rfi.id = r.resource_id
               LEFT JOIN inplace.nc_share_targets t
                      ON t.recipient_id = r.user_id AND t.resource_type = r.resource_type
                     AND t.resource_id = r.resource_id
              WHERE r.user_id <> pl.owner
                AND NOT (t.recipient_id IS NOT NULL AND t.target IS NULL)
              ORDER BY r.qid, r.user_id, r.resource_type = 'file' DESC,
                       nlevel(rfo.lpath) DESC NULLS LAST
         ), owners AS (
             INSERT INTO inplace.nc_activity
                 (affected_user, actor, kind, object_kind, object_id, path, old_path,
                  dest_folder, dest_path, subject_type, subject_id, comment_id, at)
             SELECT owner, actor, kind, object_kind, object_id, p,
                    CASE kind
                      WHEN 'renamed' THEN concat_ws('/', nullif(dir, ''), old_name)
                      WHEN 'moved' THEN concat_ws('/', nullif(old_dir, ''), old_name)
                    END,
                    -- Renamed on the way: Nextcloud names the item itself.
                    CASE WHEN old_name = name THEN dest_folder END,
                    CASE WHEN kind = 'moved' AND old_name = name THEN dir END,
                    subject_type, subject_id, comment_id, at
               FROM placed
              ORDER BY id
             RETURNING 1
         ), recipients AS (
             INSERT INTO inplace.nc_activity
                 (affected_user, actor, kind, object_kind, object_id, path, old_path,
                  dest_folder, dest_path, comment_id, at)
             SELECT m.user_id, pl.actor, pl.kind, pl.object_kind, pl.object_id,
                    inplace.nc_mounted(pl.p, m.rp, m.name),
                    CASE pl.kind
                      WHEN 'renamed' THEN inplace.nc_mounted(
                          concat_ws('/', nullif(pl.dir, ''), pl.old_name), m.rp, m.name)
                      WHEN 'moved' THEN inplace.nc_mounted(
                          concat_ws('/', nullif(pl.old_dir, ''), pl.old_name), m.rp, m.name)
                    END,
                    CASE WHEN pl.old_name = pl.name THEN pl.dest_folder END,
                    CASE WHEN pl.kind = 'moved' AND pl.old_name = pl.name THEN inplace.nc_mounted(pl.dir, m.rp, m.name) END,
                    pl.comment_id, pl.at
               FROM mount m JOIN placed pl ON pl.id = m.qid
              WHERE inplace.nc_mounted(pl.p, m.rp, m.name) IS NOT NULL
              ORDER BY pl.id
             RETURNING 1
         ), shared_with AS (
             -- A share also lands in the stream of the user it was made for
             -- (not of a group's members: measured).
             INSERT INTO inplace.nc_activity
                 (affected_user, actor, kind, object_kind, object_id, path,
                  subject_type, subject_id, at)
             SELECT pl.subject_id, pl.actor, pl.kind, pl.object_kind, pl.object_id,
                    coalesce(ltrim(t.target, '/'), pl.name), pl.subject_type, pl.subject_id, pl.at
               FROM placed pl
               JOIN auth.users u ON u.id = pl.subject_id
               LEFT JOIN inplace.nc_share_targets t
                      ON t.recipient_id = pl.subject_id AND t.resource_type = pl.object_kind
                     AND t.resource_id = pl.object_id
              WHERE pl.kind IN ('shared', 'unshared') AND pl.subject_type = 'user'
              ORDER BY pl.id
             RETURNING 1
         )
         SELECT count(*) FROM taken",
    )
    .bind(BATCH)
    .fetch_one(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(taken as u64)
}

/// Drop rows older than Nextcloud keeps them.
pub async fn expire(pool: &PgPool) -> Result<u64, sqlx::Error> {
    sqlx::query("DELETE FROM inplace.nc_activity WHERE at < now() - make_interval(days => $1)")
        .bind(KEEP_DAYS)
        .execute(pool)
        .await
        .map(|r| r.rows_affected())
}

// ───────────────────────────── reading ─────────────────────────────

#[derive(Debug, Default, Deserialize)]
pub struct StreamQuery {
    since: Option<i64>,
    limit: Option<i64>,
    sort: Option<String>,
    object_type: Option<String>,
    object_id: Option<i64>,
}

/// The filters Nextcloud lists, with the subset of the stream each keeps.
/// `None` keeps nothing yet: the filter exists, its events are a later
/// step, and an empty page beats a 404 that a client reads as an error.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Filter {
    All,
    SelfOnly,
    ByOthers,
    Files,
    FilesSharing,
    Comments,
    Nothing,
}

const FILTER_LIST: [(&str, &str, i64, &str); 13] = [
    ("all", "All activities", 0, "core/img/actions/activity.svg"),
    ("focused", "Focused", 1, "core/img/actions/star.svg"),
    ("self", "By you", 1, "core/img/actions/user.svg"),
    ("by", "By others", 2, "core/img/actions/group.svg"),
    ("circles", "Teams", 10, "core/img/apps/circles.svg"),
    (
        "files_favorites",
        "Favorites",
        10,
        "core/img/actions/star-dark.svg",
    ),
    ("files", "File changes", 30, "core/img/places/files.svg"),
    ("security", "Security", 30, "core/img/actions/password.svg"),
    (
        "files_sharing",
        "File shares",
        31,
        "core/img/actions/share.svg",
    ),
    ("calendar", "Calendar", 40, "core/img/places/calendar.svg"),
    (
        "calendar_todo",
        "Tasks",
        40,
        "core/img/actions/checkmark.svg",
    ),
    ("comments", "Comments", 40, "core/img/actions/comment.svg"),
    ("contacts", "Contacts", 40, "core/img/places/contacts.svg"),
];

fn filter_of(name: &str) -> Option<Filter> {
    Some(match name {
        // `filter` is the object view (`object_type` + `object_id`).
        "all" | "focused" | "filter" => Filter::All,
        "self" => Filter::SelfOnly,
        "by" => Filter::ByOthers,
        "files" => Filter::Files,
        "files_sharing" => Filter::FilesSharing,
        "comments" => Filter::Comments,
        _ if FILTER_LIST.iter().any(|(id, ..)| *id == name) => Filter::Nothing,
        _ => return None,
    })
}

async fn filters(
    State(state): State<Arc<AppState>>,
    Language(language): Language,
    uri: Uri,
) -> Response {
    let base = state.core.config.base_url();
    let list: Vec<Value> = FILTER_LIST
        .iter()
        .map(|(id, name, priority, icon)| {
            let name = language::phrase(language, name);
            json!({ "id": id, "name": name, "icon": format!("{base}/{icon}"), "priority": priority })
        })
        .collect();
    ocs(&uri, StatusCode::OK, "", Value::Array(list))
}

async fn stream(
    state: State<Arc<AppState>>,
    user: AuthUser,
    language: Language,
    uri: Uri,
    q: Query<StreamQuery>,
) -> Response {
    page(state, user, language, uri, Filter::All, q).await
}

async fn filtered(
    state: State<Arc<AppState>>,
    user: AuthUser,
    language: Language,
    uri: Uri,
    Path(name): Path<String>,
    q: Query<StreamQuery>,
) -> Response {
    match filter_of(&name) {
        Some(f) => page(state, user, language, uri, f, q).await,
        None => ocs_error(&uri, StatusCode::NOT_FOUND, "Invalid filter"),
    }
}

#[derive(sqlx::FromRow)]
struct Row {
    activity_id: i64,
    actor: Option<Uuid>,
    actor_name: Option<String>,
    kind: String,
    object_kind: String,
    object_id: Uuid,
    path: String,
    old_path: Option<String>,
    dest_folder: Option<Uuid>,
    dest_path: Option<String>,
    subject_type: Option<String>,
    subject_id: Option<Uuid>,
    subject_name: Option<String>,
    /// The comment's text; `None` once it is deleted.
    comment: Option<String>,
    at: chrono::DateTime<chrono::Utc>,
}

/// Which page of the stream to give, with Nextcloud's meaning of `since`:
/// older than it going down, newer than it going up.
#[derive(Debug, PartialEq, Eq)]
struct Window {
    since: i64,
    limit: i64,
    asc: bool,
}

impl Window {
    fn of(q: &StreamQuery) -> Self {
        Self {
            since: q.since.unwrap_or(0).max(0),
            limit: q.limit.unwrap_or(DEFAULT_LIMIT).clamp(1, MAX_LIMIT),
            asc: q.sort.as_deref() == Some("asc"),
        }
    }
}

async fn page(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    language: Language,
    uri: Uri,
    filter: Filter,
    Query(q): Query<StreamQuery>,
) -> Response {
    let Some(pool) = state.db_pool.as_deref() else {
        return not_modified();
    };
    if filter == Filter::Nothing {
        return not_modified();
    }
    let window = Window::of(&q);
    let object = match object_filter(&state, &q).await {
        Ok(o) => o,
        Err(()) => return not_modified(),
    };
    let mut rows = match fetch(pool, user.id, filter, object, &window).await {
        Ok(r) => r,
        Err(e) => {
            tracing::error!(target: "oxicloud::inplace", error = %e, "activity stream failed");
            return ocs_error(&uri, StatusCode::INTERNAL_SERVER_ERROR, "");
        }
    };
    // Measured: the first row picked is the "first known" one, but only a
    // page without `since` says so; `sort=asc` picks the next rows upwards
    // and still lists them newest first.
    let Some(first) = rows.first().map(|r| r.activity_id) else {
        return not_modified();
    };
    if window.asc {
        rows.reverse();
    }
    let last = rows.last().map_or(first, |r| r.activity_id);
    let base = state.core.config.base_url();
    let data = rendered(&state, pool, user.id, &user.username, language, &rows).await;

    let mut resp = ocs(&uri, StatusCode::OK, "", Value::Array(data));
    let h: &mut HeaderMap = resp.headers_mut();
    let mut headers = vec![
        ("X-Activity-Last-Given", last.to_string()),
        ("Link", next_link(&base, uri.path(), &window, last)),
    ];
    if window.since == 0 {
        headers.push(("X-Activity-First-Known", first.to_string()));
    }
    for (name, value) in headers {
        if let Ok(v) = HeaderValue::from_str(&value) {
            h.insert(name, v);
        }
    }
    resp
}

/// `rows` as the activity API renders them for account `user_id`.
async fn rendered(
    state: &AppState,
    pool: &PgPool,
    user_id: Uuid,
    username: &Arc<str>,
    language: Language,
    rows: &[Row],
) -> Vec<Value> {
    let base = state.core.config.base_url();
    let me = super::nc_uid::resolve(Some(pool), user_id, username).await;
    let ids = nc_ids(state, rows).await;
    // The renderer reads display names from the cache, which otherwise only
    // knows the accounts that signed in lately.
    let people: HashMap<Uuid, &str> = rows
        .iter()
        .flat_map(|r| {
            let with = r.subject_type.as_deref() == Some("user");
            [
                r.actor.zip(r.actor_name.as_deref()),
                r.subject_id.filter(|_| with).zip(r.subject_name.as_deref()),
            ]
        })
        .flatten()
        .collect();
    for (id, uid) in people {
        super::nc_profile::warm(Some(pool), id, uid).await;
    }
    rows.iter()
        .map(|r| render(&base, &me, user_id, language, r, &ids))
        .collect()
}

/// The newest activities by others for account `user_id`, older than
/// `since` when it is set, rendered as the activity API does (the
/// dashboard widget, which reads Nextcloud's "by" filter).
pub(super) async fn recent(
    state: &AppState,
    user_id: Uuid,
    username: &Arc<str>,
    language: Language,
    since: i64,
    limit: i64,
) -> Vec<Value> {
    let Some(pool) = state.db_pool.as_deref() else {
        return Vec::new();
    };
    let window = Window {
        since: since.max(0),
        limit: limit.clamp(1, MAX_LIMIT),
        asc: false,
    };
    match fetch(pool, user_id, Filter::ByOthers, None, &window).await {
        Ok(rows) => rendered(state, pool, user_id, username, language, &rows).await,
        Err(e) => {
            tracing::error!(target: "oxicloud::inplace", error = %e, "activity widget failed");
            Vec::new()
        }
    }
}

fn not_modified() -> Response {
    StatusCode::NOT_MODIFIED.into_response()
}

fn next_link(base: &str, path: &str, w: &Window, last: i64) -> String {
    let sort = if w.asc { "asc" } else { "desc" };
    format!(
        "<{base}{path}?since={last}&limit={}&sort={sort}&format=json>; rel=\"next\"",
        w.limit
    )
}

/// `object_type=files&object_id=<Nextcloud id>`: the UUID it stands for.
/// An object the caller names but that does not resolve has no activity.
async fn object_filter(state: &AppState, q: &StreamQuery) -> Result<Option<Uuid>, ()> {
    let (Some(kind), Some(id)) = (q.object_type.as_deref(), q.object_id) else {
        return Ok(None);
    };
    if kind != "files" {
        return Err(());
    }
    let pool = state.db_pool.as_deref().ok_or(())?;
    sqlx::query_scalar("SELECT object_id FROM storage.nextcloud_object_ids WHERE id = $1")
        .bind(id)
        .fetch_optional(pool)
        .await
        .map_err(|_| ())?
        .ok_or(())
        .map(Some)
}

/// Whose stream, which filter, which object.
const SCOPE: &str = "a.affected_user = $1
     AND ($2 = 'all'
          OR ($2 = 'files' AND a.kind IN
              ('created', 'changed', 'renamed', 'moved', 'deleted', 'restored'))
          OR ($2 = 'comments' AND a.kind = 'commented')
          OR ($2 = 'files_sharing' AND a.kind IN ('shared', 'unshared', 'left')
              AND a.subject_type IS DISTINCT FROM 'mail')
          OR ($2 = 'self' AND a.actor = $1)
          OR ($2 = 'by' AND a.actor IS DISTINCT FROM $1))
     AND ($3::uuid IS NULL OR a.object_id = $3 OR a.dest_folder = $3)";

fn filter_key(f: Filter) -> &'static str {
    match f {
        Filter::All | Filter::Nothing => "all",
        Filter::SelfOnly => "self",
        Filter::ByOthers => "by",
        Filter::Files => "files",
        Filter::FilesSharing => "files_sharing",
        Filter::Comments => "comments",
    }
}

async fn fetch(
    pool: &PgPool,
    me: Uuid,
    filter: Filter,
    object: Option<Uuid>,
    w: &Window,
) -> Result<Vec<Row>, sqlx::Error> {
    let (cmp, order) = if w.asc { (">", "ASC") } else { ("<", "DESC") };
    let since = if w.since == 0 {
        String::new()
    } else {
        format!("AND a.activity_id {cmp} $4")
    };
    let sql = format!(
        "SELECT a.activity_id, a.actor, coalesce(nu.nc_uid, u.username, a.actor_name) AS actor_name, a.kind, a.object_kind,
                a.object_id, a.path, a.old_path, a.dest_folder, a.dest_path,
                a.subject_type, a.subject_id,
                coalesce(ns.nc_uid, su.username, sg.name::text, a.subject_name) AS subject_name,
                c.message AS comment, a.at
           FROM inplace.nc_activity a
           LEFT JOIN inplace.nc_comments c ON c.id = a.comment_id
           LEFT JOIN auth.users u ON u.id = a.actor
           LEFT JOIN inplace.nc_uids nu ON nu.user_id = a.actor
           LEFT JOIN inplace.nc_uids ns ON a.subject_type = 'user' AND ns.user_id = a.subject_id
           LEFT JOIN auth.users su ON a.subject_type = 'user' AND su.id = a.subject_id
           LEFT JOIN auth.subject_groups sg ON a.subject_type = 'group' AND sg.id = a.subject_id
          WHERE {SCOPE} {since}
          ORDER BY a.activity_id {order}
          LIMIT $5"
    );
    sqlx::query_as::<_, Row>(&sql)
        .bind(me)
        .bind(filter_key(filter))
        .bind(object)
        .bind(w.since)
        .bind(w.limit)
        .fetch_all(pool)
        .await
}

/// Nextcloud ids of every object and destination folder on the page.
async fn nc_ids(state: &AppState, rows: &[Row]) -> HashMap<Uuid, i64> {
    let Some(nc) = state.nextcloud.as_ref() else {
        return HashMap::new();
    };
    let (mut files, mut folders) = (Vec::new(), Vec::new());
    for r in rows {
        let id = r.object_id.to_string();
        if r.object_kind == "file" {
            files.push(id);
        } else {
            folders.push(id);
        }
        if let Some(d) = r.dest_folder {
            folders.push(d.to_string());
        }
    }
    let mut out = nc
        .file_ids
        .get_or_create_file_ids(&files.iter().map(String::as_str).collect::<Vec<_>>())
        .await
        .unwrap_or_default();
    out.extend(
        nc.file_ids
            .get_or_create_folder_ids(&folders.iter().map(String::as_str).collect::<Vec<_>>())
            .await
            .unwrap_or_default(),
    );
    out
}

fn file_param(base: &str, id: Option<i64>, path: &str) -> Value {
    let id = id.map(|i| i.to_string()).unwrap_or_default();
    let name = path.rsplit('/').next().unwrap_or(path);
    json!({ "type": "file", "id": id, "name": name, "path": path, "link": format!("{base}/f/{id}") })
}

fn parent_dir(path: &str) -> &str {
    path.rsplit_once('/').map(|(d, _)| d).unwrap_or("")
}

/// Where an entry leads: the files page at `dir`, encoded like Nextcloud's.
fn folder_link(base: &str, dir: &str) -> String {
    let dir: Vec<_> = dir.split('/').map(urlencoding::encode).collect();
    format!("{base}/apps/files/?dir=/{}", dir.join("/"))
}

/// One entry, as Nextcloud renders it for the user reading the stream.
fn render(
    base: &str,
    me: &str,
    my_id: Uuid,
    language: Language,
    r: &Row,
    ids: &HashMap<Uuid, i64>,
) -> Value {
    if matches!(r.kind.as_str(), kind::SHARED | kind::UNSHARED | kind::LEFT) {
        return render_share(base, me, my_id, language, r, ids);
    }
    if r.kind == kind::COMMENTED {
        return render_comment(base, me, my_id, language, r, ids);
    }
    let mine = r.actor == Some(my_id);
    let object = ids.get(&r.object_id).copied();
    let file = file_param(base, object, &r.path);
    let (ty, icon, verb) = match r.kind.as_str() {
        "created" => ("file_created", "apps/files/img/add-color.svg", "created"),
        "deleted" => ("file_deleted", "apps/files/img/delete-color.svg", "deleted"),
        "restored" => ("file_restored", "core/img/actions/history.svg", "restored"),
        "renamed" => ("file_changed", "apps/files/img/change.svg", "renamed"),
        "moved" => ("file_changed", "apps/files/img/change.svg", "moved"),
        kind::PUBLIC_CREATED => ("public_links_upload", "apps/files/img/add-color.svg", ""),
        kind::DOWNLOADED => ("public_links", "core/img/actions/download.svg", ""),
        kind::FAVORITED => ("favorite", "core/img/actions/starred.svg", ""),
        kind::UNFAVORITED => ("unfavorite", "core/img/actions/star.svg", ""),
        _ => ("file_changed", "apps/files/img/change.svg", "changed"),
    };
    let mut params = serde_json::Map::new();
    let tail = match r.kind.as_str() {
        "renamed" | "moved" => {
            let old = r.old_path.as_deref().unwrap_or(&r.path);
            params.insert("oldfile".into(), file_param(base, object, old));
            // Without a folder it was renamed on the way: measured, Nextcloud
            // then names the item itself.
            let new = if let (kind::MOVED, Some(dest)) = (r.kind.as_str(), &r.dest_path) {
                let dest_id = r.dest_folder.and_then(|d| ids.get(&d).copied());
                file_param(base, dest_id, dest)
            } else {
                file
            };
            params.insert("newfile".into(), new);
            "{oldfile} to {newfile}"
        }
        _ => {
            params.insert("file".into(), file);
            "{file}"
        }
    };
    let who = if mine {
        "You".to_owned()
    } else if verb.is_empty() {
        String::new()
    } else {
        let uid = r.actor_name.clone().unwrap_or_default();
        params.insert("user".into(), user_param(&uid));
        "{user}".to_owned()
    };
    let rich = match r.kind.as_str() {
        kind::PUBLIC_CREATED => "{file} was created in a public folder".to_owned(),
        kind::DOWNLOADED => "{file} downloaded via public link".to_owned(),
        kind::FAVORITED => "You added {file} to your favorites".to_owned(),
        kind::UNFAVORITED => "You removed {file} from your favorites".to_owned(),
        _ => format!("{who} {verb} {tail}"),
    };
    let rich = language::phrase(language.0, &rich);
    let plain = plain_subject(rich, &params);
    let actor_uid = if mine {
        me.to_owned()
    } else {
        r.actor_name.clone().unwrap_or_default()
    };
    let dir = match (r.kind.as_str(), &r.dest_path) {
        (kind::MOVED, Some(dest)) => dest,
        _ => parent_dir(&r.path),
    };
    let link = match r.kind.as_str() {
        kind::DOWNLOADED | kind::FAVORITED | kind::UNFAVORITED => String::new(),
        _ => folder_link(base, dir),
    };
    let object_id = object.unwrap_or_default();
    json!({
        "activity_id": r.activity_id,
        "app": if r.kind == kind::DOWNLOADED { "files_sharing" } else { "files" },
        "type": ty,
        "user": actor_uid,
        "subject": plain,
        "subject_rich": [rich, Value::Object(params)],
        "message": "",
        "message_rich": ["", []],
        "object_type": "files",
        "object_id": object_id,
        "object_name": format!("/{}", r.path),
        "objects": { object_id.to_string(): format!("/{}", r.path) },
        "link": link,
        "icon": format!("{base}/{icon}"),
        "datetime": r.at.to_rfc3339_opts(chrono::SecondsFormat::Secs, false),
    })
}

fn user_param(uid: &str) -> Value {
    let shown = super::nc_profile::display_name_for(uid).to_string();
    json!({ "type": "user", "id": uid, "name": shown })
}

/// A share made or taken back, for the sharer or for the user it was for.
fn render_share(
    base: &str,
    me: &str,
    my_id: Uuid,
    language: Language,
    r: &Row,
    ids: &HashMap<Uuid, i64>,
) -> Value {
    let object = ids.get(&r.object_id).copied();
    let mut params = serde_json::Map::new();
    params.insert("file".into(), file_param(base, object, &r.path));
    let subject = r.subject_name.clone().unwrap_or_default();
    let shared = r.kind == "shared";
    let for_me = r.subject_type.as_deref() == Some("user") && r.subject_id == Some(my_id);
    let actor = r.actor_name.clone().unwrap_or_default();
    let mine = !for_me && r.actor == Some(my_id);
    let mail = r.subject_type.as_deref() == Some("mail");
    let rich = if r.kind == kind::LEFT {
        "You removed yourself from {file}".to_owned()
    } else if for_me {
        if shared {
            "{actor} shared {file} with you".to_owned()
        } else {
            "{actor} removed you from the share named {file}".to_owned()
        }
    } else {
        // Someone passing a share on also shows in its owner's stream.
        let who = if mine { "You" } else { "{actor}" };
        let what = match (r.subject_type.as_deref(), shared) {
            (Some("user"), s) => {
                params.insert("user".into(), user_param(&subject));
                if s {
                    "shared {file} with {user}"
                } else {
                    "removed {user} from {file}"
                }
            }
            (Some("group"), s) => {
                params.insert(
                    "group".into(),
                    json!({ "type": "user-group", "id": subject, "name": subject }),
                );
                if s {
                    "shared {file} with group {group}"
                } else {
                    "removed group {group} from {file}"
                }
            }
            (Some("mail"), s) => {
                params.insert(
                    "email".into(),
                    json!({ "type": "email", "id": subject, "name": subject }),
                );
                if s {
                    "shared {file} with {email} by mail"
                } else {
                    "unshared {file} from {email} by mail"
                }
            }
            (_, true) => "shared {file} as public link",
            (_, false) => "removed public link for {file}",
        };
        format!("{who} {what}")
    };
    let rich = language::phrase(language.0, &rich);
    if !mine || r.kind == kind::LEFT {
        params.insert("actor".into(), user_param(&actor));
    }
    let dir = if r.object_kind == "folder" {
        r.path.as_str()
    } else {
        parent_dir(&r.path)
    };
    let object_id = object.unwrap_or_default();
    json!({
        "activity_id": r.activity_id,
        "app": if mail { "sharebymail" } else { "files_sharing" },
        "type": "shared",
        "user": if mine { me.to_owned() } else { actor },
        "subject": plain_subject(rich, &params),
        "subject_rich": [rich, Value::Object(params)],
        "message": "",
        "message_rich": ["", []],
        "object_type": "files",
        "object_id": object_id,
        "object_name": format!("/{}", r.path),
        "objects": { object_id.to_string(): format!("/{}", r.path) },
        "link": if mail { String::new() } else { folder_link(base, dir) },
        "icon": format!("{base}/core/img/actions/share.svg"),
        "datetime": r.at.to_rfc3339_opts(chrono::SecondsFormat::Secs, false),
    })
}

/// A comment, as the comments app renders it (measured on 35.0.4): no
/// `@` before the author in the plain subject, the text as the message,
/// and no object name or link.
fn render_comment(
    base: &str,
    me: &str,
    my_id: Uuid,
    language: Language,
    r: &Row,
    ids: &HashMap<Uuid, i64>,
) -> Value {
    let object = ids.get(&r.object_id).copied();
    let mut params = serde_json::Map::new();
    params.insert("file".into(), file_param(base, object, &r.path));
    // The plain subject has a translation of its own, not always the same.
    let say = |english| language::phrase(language.0, english);
    let (rich, plain, uid) = if r.actor == Some(my_id) {
        let plain = say("You commented on {path}").to_owned();
        (say("You commented on {file}"), plain, me.to_owned())
    } else {
        let uid = r.actor_name.clone().unwrap_or_default();
        let shown = super::nc_profile::display_name_for(&uid).to_string();
        params.insert("author".into(), user_param(&uid));
        let plain = say("{name} commented on {path}").replace("{name}", &shown);
        (say("{author} commented on {file}"), plain, uid)
    };
    let plain = plain.replace("{path}", &r.path);
    let object_id = object.unwrap_or_default();
    let message = r.comment.clone().unwrap_or_default();
    json!({
        "activity_id": r.activity_id,
        "app": "comments",
        "type": "comments",
        "user": uid,
        "subject": plain,
        "subject_rich": [rich, Value::Object(params)],
        "message": message,
        "message_rich": [message, []],
        "object_type": "files",
        "object_id": object_id,
        "object_name": "",
        "objects": { object_id.to_string(): "" },
        "link": "",
        "icon": format!("{base}/core/img/actions/comment.svg"),
        "datetime": r.at.to_rfc3339_opts(chrono::SecondsFormat::Secs, false),
    })
}

/// The rich subject with each parameter written out: a user as
/// `@display name`, a file by its path.
fn plain_subject(rich: &str, params: &serde_json::Map<String, Value>) -> String {
    let mut out = rich.to_owned();
    for (key, p) in params {
        let text = match p.get("type").and_then(Value::as_str) {
            Some("user") => format!("@{}", p.get("name").and_then(Value::as_str).unwrap_or("")),
            Some("user-group" | "email") => p
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned(),
            _ => p
                .get("path")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned(),
        };
        out = out.replace(&format!("{{{key}}}"), &text);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const EN: Language = Language("en");

    fn row(kind: &str, actor: Option<Uuid>) -> Row {
        Row {
            activity_id: 7,
            actor,
            actor_name: Some("Alice".into()),
            kind: kind.into(),
            object_kind: "file".into(),
            object_id: Uuid::nil(),
            path: "docs/b.txt".into(),
            old_path: Some("a.txt".into()),
            dest_folder: Some(Uuid::max()),
            dest_path: Some("docs".into()),
            subject_type: None,
            subject_id: None,
            subject_name: None,
            comment: None,
            at: chrono::DateTime::from_timestamp(1_800_000_000, 0).unwrap(),
        }
    }

    // The stream was English whatever the account's language; the plain
    // subject follows the translated one.
    #[test]
    fn speaks_the_accounts_language() {
        let me = Uuid::from_u128(1);
        let ids = HashMap::from([(Uuid::nil(), 98), (Uuid::max(), 106)]);
        let show = |r: &Row| render("https://x", "bob", me, Language("de"), r, &ids);
        let v = show(&row("moved", Some(me)));
        assert_eq!(v["subject"], "Du hast a.txt nach docs verschoben");
        assert_eq!(
            v["subject_rich"][0],
            "Du hast {oldfile} nach {newfile} verschoben"
        );
        let v = show(&Row {
            comment: Some("created".into()),
            ..row(kind::COMMENTED, Some(me))
        });
        assert_eq!(v["subject"], "Du hast docs/b.txt kommentiert");
        assert_eq!(v["message"], "created");
    }

    // Shapes measured on Nextcloud 35.0.4: a move names the destination
    // folder as {newfile}, and someone else's change carries {user} and
    // reads "@<display name>" in the plain subject.
    #[test]
    fn renders_like_nextcloud() {
        let me = Uuid::from_u128(1);
        let ids = HashMap::from([(Uuid::nil(), 98), (Uuid::max(), 106)]);
        let v = render("https://x", "bob", me, EN, &row("moved", Some(me)), &ids);
        assert_eq!(v["type"], "file_changed");
        assert_eq!(v["subject"], "You moved a.txt to docs");
        assert_eq!(v["subject_rich"][0], "You moved {oldfile} to {newfile}");
        assert_eq!(v["subject_rich"][1]["newfile"]["id"], "106");
        assert_eq!(v["subject_rich"][1]["oldfile"]["path"], "a.txt");
        assert_eq!(v["link"], "https://x/apps/files/?dir=/docs");
        assert_eq!(v["user"], "bob");

        let v = render(
            "https://x",
            "bob",
            me,
            EN,
            &row("created", Some(Uuid::from_u128(2))),
            &ids,
        );
        assert_eq!(v["type"], "file_created");
        assert_eq!(v["subject_rich"][0], "{user} created {file}");
        assert_eq!(v["subject"], "@Alice created docs/b.txt");
        assert_eq!(v["user"], "Alice");
        assert_eq!(v["object_name"], "/docs/b.txt");
        assert_eq!(v["datetime"], "2027-01-15T08:00:00+00:00");
    }

    // Measured: the sharer reads "You shared {file} with {user}", the user
    // it was for reads "{actor} shared {file} with you" with `user` set to
    // the sharer, and a group share names the group without an "@".
    #[test]
    fn renders_shares_like_nextcloud() {
        let (bob, alice) = (Uuid::from_u128(1), Uuid::from_u128(2));
        let mut r = row("shared", Some(bob));
        r.actor_name = Some("bob".into());
        r.object_kind = "folder".into();
        r.path = "shm".into();
        r.subject_type = Some("user".into());
        r.subject_id = Some(alice);
        r.subject_name = Some("Alice".into());
        let ids = HashMap::from([(Uuid::nil(), 98)]);

        let v = render("https://x", "bob", bob, EN, &r, &ids);
        assert_eq!(v["app"], "files_sharing");
        assert_eq!(v["type"], "shared");
        assert_eq!(v["subject_rich"][0], "You shared {file} with {user}");
        assert_eq!(v["subject"], "You shared shm with @Alice");
        assert_eq!(v["link"], "https://x/apps/files/?dir=/shm");

        let v = render("https://x", "Alice", alice, EN, &r, &ids);
        assert_eq!(v["subject_rich"][0], "{actor} shared {file} with you");
        assert_eq!(v["subject"], "@bob shared shm with you");
        assert_eq!(v["user"], "bob");

        r.kind = "unshared".into();
        r.subject_type = Some("group".into());
        r.subject_name = Some("compatg".into());
        let v = render("https://x", "bob", bob, EN, &r, &ids);
        assert_eq!(v["subject"], "You removed group compatg from shm");
        r.subject_type = Some("token".into());
        let v = render("https://x", "bob", bob, EN, &r, &ids);
        assert_eq!(v["subject"], "You removed public link for shm");
    }

    // Measured: a move that also renames names the item, not the folder; and
    // the owner reads who passed their share on, or to which address.
    #[test]
    fn renders_carried_entries_like_nextcloud() {
        let (alice, bob) = (Uuid::from_u128(1), Uuid::from_u128(2));
        let ids = HashMap::from([(Uuid::nil(), 98)]);
        let show = |r: &Row| render("https://x", "Alice", alice, EN, r, &ids);

        let mut r = row("moved", Some(alice));
        (r.dest_folder, r.dest_path) = (None, None);
        let v = show(&r);
        assert_eq!(v["subject"], "You moved a.txt to docs/b.txt");
        assert_eq!(v["subject_rich"][1]["newfile"]["id"], "98");
        assert_eq!(v["link"], "https://x/apps/files/?dir=/docs");
        assert_eq!(
            folder_link("https://x", "a b/c (2)"),
            "https://x/apps/files/?dir=/a%20b/c%20%282%29"
        );

        let v = show(&row(kind::FAVORITED, Some(alice)));
        assert_eq!(v["subject"], "You added docs/b.txt to your favorites");
        assert_eq!((&v["type"], &v["link"]), (&json!("favorite"), &json!("")));

        let mut r = row(kind::PUBLIC_CREATED, None);
        r.actor_name = None;
        let v = show(&r);
        assert_eq!(v["subject"], "docs/b.txt was created in a public folder");
        assert_eq!(v["user"], "");
        assert!(v["subject_rich"][1].get("user").is_none());

        let mut r = row(kind::SHARED, Some(bob));
        r.actor_name = Some("bob".into());
        r.subject_type = Some("mail".into());
        r.subject_name = Some("x@example.org".into());
        let v = show(&r);
        assert_eq!(
            v["subject"],
            "@bob shared docs/b.txt with x@example.org by mail"
        );
        assert_eq!(
            (&v["app"], &v["user"]),
            (&json!("sharebymail"), &json!("bob"))
        );
        r.subject_type = Some("token".into());
        assert_eq!(show(&r)["subject"], "@bob shared docs/b.txt as public link");

        let v = show(&row(kind::LEFT, Some(alice)));
        assert_eq!(v["subject"], "You removed yourself from docs/b.txt");
        assert_eq!(v["subject_rich"][1]["actor"]["id"], "Alice");
    }

    // `since` counts down in the default order and up with sort=asc; a
    // limit outside Nextcloud's range is clamped, not refused.
    // The comments app's shape (35.0.4): the plain subject names the
    // author without `@`, the text is the message, no object name or link;
    // a deleted comment keeps its entry with an empty message.
    #[test]
    fn renders_comments_like_nextcloud() {
        let me = Uuid::from_u128(1);
        let ids = HashMap::from([(Uuid::nil(), 98)]);
        let mut r = row("commented", Some(Uuid::from_u128(2)));
        r.comment = Some("hi".into());
        let v = render("https://x", "bob", me, EN, &r, &ids);
        assert_eq!(v["app"], "comments");
        assert_eq!(v["subject_rich"][0], "{author} commented on {file}");
        assert_eq!(v["subject"], "Alice commented on docs/b.txt");
        assert_eq!(v["message"], "hi");
        assert_eq!(v["object_name"], "");
        assert_eq!(v["link"], "");
        r.actor = Some(me);
        r.comment = None;
        let v = render("https://x", "bob", me, EN, &r, &ids);
        assert_eq!(v["subject"], "You commented on docs/b.txt");
        assert_eq!(v["user"], "bob");
        assert_eq!(v["message"], "");
    }

    #[test]
    fn window_follows_nextcloud() {
        let q = StreamQuery {
            since: Some(91),
            limit: Some(10_000),
            sort: Some("asc".into()),
            ..Default::default()
        };
        assert_eq!(
            Window::of(&q),
            Window {
                since: 91,
                limit: MAX_LIMIT,
                asc: true
            }
        );
        assert_eq!(
            Window::of(&StreamQuery::default()),
            Window {
                since: 0,
                limit: DEFAULT_LIMIT,
                asc: false
            }
        );
    }

    // An unknown filter is 404 on Nextcloud; a known one whose events come
    // later must not be, or a client shows an error tab.
    #[test]
    fn filters_known_and_unknown() {
        assert_eq!(filter_of("files"), Some(Filter::Files));
        assert_eq!(filter_of("files_sharing"), Some(Filter::FilesSharing));
        assert_eq!(filter_of("calendar"), Some(Filter::Nothing));
        assert_eq!(filter_of("bogus"), None);
    }
}
