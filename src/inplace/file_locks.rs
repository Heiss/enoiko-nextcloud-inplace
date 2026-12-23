//! Nextcloud's `files_lock`: a person locks a file, and nobody else may
//! change it until they unlock it (decision `nc-files-lock.md`).
//!
//! Measured on the 35.0.4 reference (files_lock 35.0.1):
//!
//! * `LOCK` with `X-User-Lock: 1` answers 200 with a `d:prop` of the
//!   `nc:lock*` properties; locking again as the owner is 200 too.
//!   `UNLOCK` with the header answers the emptied properties; unlocking
//!   a file that is not locked is 412.
//! * Someone else's `PUT`, `DELETE`, `MOVE`, `LOCK` or `UNLOCK` on the
//!   locked file is 423 with Sabre's `Locked` error. The owner writes as
//!   usual.
//! * PROPFIND answers `nc:lock` (`1` or empty), `nc:lock-owner`,
//!   `-displayname`, `-type` (0, a user), `-time`, `-timeout` (0: none)
//!   and `-token` (`files_lock/<uuid>`).
//! * `PUT`/`DELETE /ocs/v2.php/apps/files_lock/lock/{fileId}` do the same
//!   over OCS.
//! * Capability: `files.locking = "1.0"`, `files.api-feature-lock-type`.
//!
//! The lock is a row of `inplace.nc_file_locks` (layer schema step 15).
//! Checks run on the Nextcloud surface only.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};

use axum::{
    Router,
    body::Body,
    extract::{Path, Request, State},
    http::{HeaderValue, StatusCode, Uri, header},
    middleware,
    response::{IntoResponse, Response},
    routing::put,
};
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

use super::dav::xml::escape;
use super::multistatus::{find_bytes, map_response_batches};
use super::shares::{ocs, ocs_error};
use crate::application::ports::scope_ports::{Access, Condition, Op, Scope};
use crate::application::services::scope_table::{PolicyRegistry, Site};
use crate::common::di::AppState;
use crate::infrastructure::services::path_resolver_service::ResolvedResource;
use crate::interfaces::errors::AppError;
use crate::interfaces::middleware::auth::AuthUser;
use crate::interfaces::nextcloud::basic_auth_middleware::basic_auth_middleware;
use crate::interfaces::nextcloud::session::NcSession;
use crate::interfaces::nextcloud::webdav_handler::{
    extract_nc_subpath_from_dest, nc_resolve_or_fallback, nc_to_internal_path,
};

const LOCK: &str = "/ocs/v2.php/apps/files_lock/lock/{file_id}";
const POLICIES: [(&str, &str); 2] = [("PUT", LOCK), ("DELETE", LOCK)];

pub fn routes(state: Arc<AppState>) -> Router<Arc<AppState>> {
    Router::new()
        .route(LOCK, put(ocs_lock).delete(ocs_unlock))
        .route_layer(middleware::from_fn_with_state(
            state.clone(),
            crate::interfaces::middleware::policy::policy_gate_layer,
        ))
        .layer(middleware::from_fn_with_state(state, basic_auth_middleware))
}

/// Locking a file is writing it.
pub fn declare_policies(reg: &mut PolicyRegistry) {
    for (method, path) in POLICIES {
        reg.declare(
            Site::Exact(Op::Rest(method, path)),
            vec![Condition::scope(Scope::Files, Access::ReadWrite)],
        );
    }
}

pub fn non_spec_ops() -> Vec<Op> {
    POLICIES.iter().map(|(m, p)| Op::Rest(m, p)).collect()
}

/// The keys added to the `files` capability block.
pub fn extend_files_capability(files: &mut serde_json::Map<String, Value>) {
    files.insert("locking".into(), json!("1.0"));
    files.insert("api-feature-lock-type".into(), json!(true));
}

// ───────────────────────────── store ─────────────────────────────

#[derive(Clone, Debug, sqlx::FromRow)]
pub struct Lock {
    pub file_id: Uuid,
    pub owner: Uuid,
    pub owner_uid: String,
    pub token: String,
    pub created: i64,
}

/// Whether any lock exists, cached for a short while: every write on the
/// Nextcloud surface asks, and most instances hold none. A lock taken
/// here sets it at once; one taken on another instance is seen within
/// [`NEGATIVE_TTL_SECS`].
static ANY: AtomicBool = AtomicBool::new(false);
static CHECKED_AT: AtomicI64 = AtomicI64::new(i64::MIN);
const NEGATIVE_TTL_SECS: i64 = 30;

async fn any(pool: &PgPool) -> bool {
    if ANY.load(Ordering::Relaxed) {
        return true;
    }
    let now = chrono::Utc::now().timestamp();
    if still_fresh(now, CHECKED_AT.load(Ordering::Relaxed)) {
        return false;
    }
    let found: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM inplace.nc_file_locks)")
        .fetch_one(pool)
        .await
        // Unknown: look. A missed lock is a lost edit; a lookup is cheap.
        .unwrap_or(true);
    ANY.store(found, Ordering::Relaxed);
    CHECKED_AT.store(now, Ordering::Relaxed);
    found
}

/// Whether a "no locks" answer from `checked` still holds at `now`. The
/// first check starts from `i64::MIN`, which must not overflow.
fn still_fresh(now: i64, checked: i64) -> bool {
    now.saturating_sub(checked) < NEGATIVE_TTL_SECS
}

const SELECT: &str = "SELECT l.file_id, l.owner, coalesce(n.nc_uid, u.username) AS owner_uid,
                             l.token, extract(epoch FROM l.created_at)::bigint AS created
                        FROM inplace.nc_file_locks l
                        JOIN auth.users u ON u.id = l.owner
                        LEFT JOIN inplace.nc_uids n ON n.user_id = l.owner";

async fn lock_of(pool: &PgPool, file: Uuid) -> Result<Option<Lock>, sqlx::Error> {
    sqlx::query_as::<_, Lock>(&format!("{SELECT} WHERE l.file_id = $1"))
        .bind(file)
        .fetch_optional(pool)
        .await
}

/// Lock `file` for `owner`. Someone else's lock stays and is returned as
/// `Err(lock)`; the owner's own is kept (locking again is not an error).
async fn take(pool: &PgPool, file: Uuid, owner: Uuid) -> Result<Result<Lock, Lock>, sqlx::Error> {
    let token = format!("files_lock/{}", Uuid::new_v4());
    sqlx::query(
        "INSERT INTO inplace.nc_file_locks (file_id, owner, token) VALUES ($1, $2, $3)
         ON CONFLICT (file_id) DO NOTHING",
    )
    .bind(file)
    .bind(owner)
    .bind(&token)
    .execute(pool)
    .await?;
    ANY.store(true, Ordering::Relaxed);
    let lock = lock_of(pool, file).await?.ok_or(sqlx::Error::RowNotFound)?;
    Ok(if lock.owner == owner {
        Ok(lock)
    } else {
        Err(lock)
    })
}

/// Take over a lock Nextcloud held, for the importer. A file that is locked
/// here already stays with whoever locked it.
pub(in crate::inplace) async fn adopt(
    pool: &PgPool,
    file: Uuid,
    owner: Uuid,
    token: &str,
    created: i64,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO inplace.nc_file_locks (file_id, owner, token, created_at)
         VALUES ($1, $2, $3, to_timestamp($4::float8)) ON CONFLICT DO NOTHING",
    )
    .bind(file)
    .bind(owner)
    .bind(token)
    .bind(created as f64)
    .execute(pool)
    .await?;
    Ok(())
}

enum Released {
    Done,
    NotLocked,
    Foreign,
}

async fn release(pool: &PgPool, file: Uuid, owner: Uuid) -> Result<Released, sqlx::Error> {
    let Some(lock) = lock_of(pool, file).await? else {
        return Ok(Released::NotLocked);
    };
    if lock.owner != owner {
        return Ok(Released::Foreign);
    }
    sqlx::query("DELETE FROM inplace.nc_file_locks WHERE file_id = $1 AND owner = $2")
        .bind(file)
        .bind(owner)
        .execute(pool)
        .await?;
    Ok(Released::Done)
}

// ───────────────────────────── WebDAV ─────────────────────────────

/// Whether a LOCK or UNLOCK is a user lock (`X-User-Lock: 1`).
pub fn is_user_lock(req: &Request<Body>) -> bool {
    req.headers()
        .get("x-user-lock")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.trim() == "1")
}

async fn file_at(state: &Arc<AppState>, session: &NcSession, subpath: &str) -> Option<Uuid> {
    let chroot = session.require_chroot().ok()?;
    let internal = nc_to_internal_path(chroot, subpath).ok()?;
    match nc_resolve_or_fallback(state, &internal, chroot.drive_id).await? {
        ResolvedResource::File(f) => Uuid::parse_str(&f.id).ok(),
        ResolvedResource::Folder(_) => None,
    }
}

/// What a request would write, taken from it before anything is awaited
/// (a request cannot be held across an `.await`).
pub struct Intent {
    targets: Vec<String>,
}

/// The paths a write would change, or `None` for a request that writes
/// nothing a user lock guards.
pub fn intent(req: &Request<Body>, session: &NcSession, subpath: &str) -> Option<Intent> {
    let method = req.method().as_str();
    let user_lock = matches!(method, "LOCK" | "UNLOCK") && is_user_lock(req);
    if !(user_lock || matches!(method, "PUT" | "PATCH" | "DELETE" | "MOVE" | "COPY")) {
        return None;
    }
    let mut targets = Vec::new();
    if method != "COPY" {
        targets.push(subpath.to_owned());
    }
    if matches!(method, "MOVE" | "COPY")
        && let Some(dest) = req
            .headers()
            .get("destination")
            .and_then(|v| v.to_str().ok())
            .and_then(|d| extract_nc_subpath_from_dest(d, &session.raw_username))
    {
        targets.push(dest);
    }
    Some(Intent { targets })
}

/// The answer to a write by someone other than the lock's owner: 423 with
/// Sabre's `Locked` body. Runs before upstream's dispatch.
pub async fn refusal(
    state: &Arc<AppState>,
    session: &NcSession,
    intent: Intent,
) -> Result<Option<Response<Body>>, AppError> {
    let Some(pool) = state.db_pool.as_deref() else {
        return Ok(None);
    };
    if !any(pool).await {
        return Ok(None);
    }
    for t in intent.targets {
        let Some(file) = file_at(state, session, &t).await else {
            continue;
        };
        let lock = lock_of(pool, file).await.map_err(db)?;
        if let Some(l) = lock
            && l.owner != session.user.id
        {
            tracing::info!(
                target: "audit",
                event = "files_lock.write_refused",
                reason = "locked_by_other",
                caller_id = %session.user.id,
                owner_id = %l.owner,
                file_id = %file,
                "👮🏻‍♂️ write refused: the file is locked by someone else",
            );
            return Ok(Some(locked(&session.raw_username, &t)));
        }
    }
    Ok(None)
}

fn locked(uid: &str, subpath: &str) -> Response<Body> {
    let href = format!("files/{uid}/{}", subpath.trim_start_matches('/'));
    let body = format!(
        "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n\
         <d:error xmlns:d=\"DAV:\" xmlns:s=\"http://sabredav.org/ns\">\n  \
         <s:exception>Sabre\\DAV\\Exception\\Locked</s:exception>\n  <s:message/>\n  \
         <d:lock-token-submitted>\n    <d:href>{}</d:href>\n  </d:lock-token-submitted>\n\
         </d:error>\n",
        escape(&href)
    );
    xml(StatusCode::LOCKED, body)
}

fn xml(status: StatusCode, body: String) -> Response<Body> {
    let mut r = (status, body).into_response();
    r.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/xml; charset=utf-8"),
    );
    r
}

fn db(e: sqlx::Error) -> AppError {
    AppError::internal_error(format!("file lock: {e}"))
}

/// `LOCK`/`UNLOCK` with `X-User-Lock: 1` (seam in `files::forward_lock`).
/// Someone else's lock was refused by [`refusal`] already.
pub async fn user_lock(
    state: &Arc<AppState>,
    lock: bool,
    session: &NcSession,
    subpath: &str,
) -> Result<Response<Body>, AppError> {
    let pool = state
        .db_pool
        .as_deref()
        .ok_or_else(|| AppError::internal_error("no database"))?;
    let Some(file) = file_at(state, session, subpath).await else {
        return Ok(StatusCode::NOT_FOUND.into_response());
    };
    // A lock keeps others from writing, so it takes the right to write.
    if lock && !may_write(state, session.user.id, file).await {
        return Err(AppError::forbidden(
            "File can only be locked with update permissions.",
        ));
    }
    let etag = etag_of(state, session, subpath).await;
    if lock {
        return Ok(match take(pool, file, session.user.id).await.map_err(db)? {
            Ok(l) => xml(StatusCode::OK, props_answer(&etag, Some(&l))),
            Err(_) => locked(&session.raw_username, subpath),
        });
    }
    Ok(
        match release(pool, file, session.user.id).await.map_err(db)? {
            Released::Done => xml(StatusCode::OK, props_answer(&etag, None)),
            Released::NotLocked => xml(StatusCode::PRECONDITION_FAILED, props_answer(&etag, None)),
            Released::Foreign => locked(&session.raw_username, subpath),
        },
    )
}

async fn etag_of(state: &Arc<AppState>, session: &NcSession, subpath: &str) -> String {
    let Ok(chroot) = session.require_chroot() else {
        return String::new();
    };
    let Ok(internal) = nc_to_internal_path(chroot, subpath) else {
        return String::new();
    };
    match nc_resolve_or_fallback(state, &internal, chroot.drive_id).await {
        Some(ResolvedResource::File(f)) => f.etag.clone(),
        _ => String::new(),
    }
}

/// The `nc:lock*` properties, filled or empty.
fn lock_props(lock: Option<&Lock>) -> String {
    match lock {
        Some(l) => {
            let shown = super::nc_profile::display_name_for(&l.owner_uid);
            format!(
                "<nc:lock>1</nc:lock><nc:lock-owner-type>0</nc:lock-owner-type>\
                 <nc:lock-owner>{}</nc:lock-owner>\
                 <nc:lock-owner-displayname>{}</nc:lock-owner-displayname>\
                 <nc:lock-owner-editor/><nc:lock-time>{}</nc:lock-time>\
                 <nc:lock-timeout>0</nc:lock-timeout><nc:lock-token>{}</nc:lock-token>",
                escape(&l.owner_uid),
                escape(&shown),
                l.created,
                escape(&l.token)
            )
        }
        None => "<nc:lock></nc:lock><nc:lock-owner-type/><nc:lock-owner/>\
                 <nc:lock-owner-displayname/><nc:lock-owner-editor/><nc:lock-time/>\
                 <nc:lock-timeout/><nc:lock-token/>"
            .to_owned(),
    }
}

fn props_answer(etag: &str, lock: Option<&Lock>) -> String {
    format!(
        "<?xml version=\"1.0\"?>\n<d:prop xmlns:d=\"DAV:\" xmlns:s=\"http://sabredav.org/ns\" \
         xmlns:oc=\"http://owncloud.org/ns\" xmlns:nc=\"http://nextcloud.org/ns\">\
         <d:getetag>{}</d:getetag>{}</d:prop>\n",
        escape(etag),
        lock_props(lock)
    )
}

// ─────────────────────────── PROPFIND ───────────────────────────

/// Add the `nc:lock*` properties to every file response of a 207 that
/// asked for them, keyed by `oc:fileid` (one query per page).
pub fn decorate(state: &AppState, r: Response<Body>) -> Response<Body> {
    let Some(pool) = state.db_pool.clone() else {
        return r;
    };
    if r.status() != StatusCode::MULTI_STATUS {
        return r;
    }
    map_response_batches(r, move |blocks| {
        let pool = pool.clone();
        async move { decorate_blocks(&pool, blocks).await }
    })
}

async fn decorate_blocks(pool: &PgPool, blocks: Vec<Vec<u8>>) -> Vec<Vec<u8>> {
    let ids: Vec<Option<i64>> = blocks
        .iter()
        .map(|b| super::dav::tag_props::file_id(b))
        .collect();
    let wanted: Vec<i64> = ids.iter().flatten().copied().collect();
    let locks: Vec<(i64, Lock)> = if wanted.is_empty() || !any(pool).await {
        Vec::new()
    } else {
        let sql = format!(
            "SELECT o.id AS nc_id, x.* FROM storage.nextcloud_object_ids o
               JOIN ({SELECT}) x ON x.file_id = o.object_id
              WHERE o.object_type = 'file' AND o.id = ANY($1)"
        );
        match sqlx::query_as::<_, NcLock>(&sql)
            .bind(&wanted)
            .fetch_all(pool)
            .await
        {
            Ok(rows) => rows.into_iter().map(|r| (r.nc_id, r.lock)).collect(),
            Err(e) => {
                tracing::warn!(target: "oxicloud::nc", "nc:lock lookup failed: {e}");
                Vec::new()
            }
        }
    };
    blocks
        .into_iter()
        .zip(ids)
        .map(|(b, id)| {
            let Some(id) = id else { return b };
            if !is_file_block(&b) {
                return b;
            }
            let lock = locks.iter().find(|(n, _)| *n == id).map(|(_, l)| l);
            insert(b, &lock_props(lock))
        })
        .collect()
}

#[derive(sqlx::FromRow)]
struct NcLock {
    nc_id: i64,
    #[sqlx(flatten)]
    lock: Lock,
}

/// A folder's response has `<d:collection/>` in its resource type.
fn is_file_block(block: &[u8]) -> bool {
    find_bytes(block, b"<d:collection/>").is_none()
}

/// Put the properties before the first `</d:prop>`, dropping the empty
/// `nc:lock` upstream always writes, so the answer names it once.
fn insert(mut block: Vec<u8>, props: &str) -> Vec<u8> {
    for empty in [&b"<nc:lock></nc:lock>"[..], &b"<nc:lock/>"[..]] {
        while let Some(i) = find_bytes(&block, empty) {
            block.drain(i..i + empty.len());
        }
    }
    let Some(at) = find_bytes(&block, b"</d:prop>") else {
        return block;
    };
    let mut out = Vec::with_capacity(block.len() + props.len());
    out.extend_from_slice(&block[..at]);
    out.extend_from_slice(props.as_bytes());
    out.extend_from_slice(&block[at..]);
    out
}

// ───────────────────────────── OCS ─────────────────────────────

async fn file_by_nc_id(pool: &PgPool, id: i64) -> Option<Uuid> {
    sqlx::query_scalar(
        "SELECT object_id FROM storage.nextcloud_object_ids WHERE id = $1 AND object_type = 'file'",
    )
    .bind(id)
    .fetch_optional(pool)
    .await
    .ok()
    .flatten()
}

/// The caller may change the file (Grant in the service layer).
async fn may_write(state: &AppState, caller: Uuid, file: Uuid) -> bool {
    use crate::application::ports::authorization_ports::AuthorizationEngine;
    use crate::domain::services::authorization::{Permission, Resource, Subject};
    state
        .authorization
        .require(
            Subject::User(caller),
            Permission::Update,
            Resource::File(file),
        )
        .await
        .is_ok()
}

fn ocs_lock_data(l: &Lock, nc_id: i64) -> Value {
    json!({
        "id": 0, "uri": "", "userId": l.owner_uid,
        "displayName": super::nc_profile::display_name_for(&l.owner_uid).to_string(),
        "fileId": nc_id, "token": l.token, "eta": -1, "creation": l.created, "type": 0,
    })
}

async fn ocs_lock(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    uri: Uri,
    Path(nc_id): Path<i64>,
) -> Response {
    let Some(pool) = state.db_pool.as_deref() else {
        return ocs_error(&uri, StatusCode::INTERNAL_SERVER_ERROR, "");
    };
    let Some(file) = file_by_nc_id(pool, nc_id).await else {
        return ocs_error(&uri, StatusCode::NOT_FOUND, "File not found");
    };
    if !may_write(&state, user.id, file).await {
        return ocs_error(&uri, StatusCode::NOT_FOUND, "File not found");
    }
    match take(pool, file, user.id).await {
        Ok(Ok(l)) => ocs(&uri, StatusCode::OK, "", ocs_lock_data(&l, nc_id)),
        Ok(Err(_)) => ocs_error(&uri, StatusCode::LOCKED, "File is locked"),
        Err(e) => {
            tracing::error!(target: "oxicloud::inplace", error = %e, "file lock failed");
            ocs_error(&uri, StatusCode::INTERNAL_SERVER_ERROR, "")
        }
    }
}

async fn ocs_unlock(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    uri: Uri,
    Path(nc_id): Path<i64>,
) -> Response {
    let Some(pool) = state.db_pool.as_deref() else {
        return ocs_error(&uri, StatusCode::INTERNAL_SERVER_ERROR, "");
    };
    let Some(file) = file_by_nc_id(pool, nc_id).await else {
        return ocs_error(&uri, StatusCode::NOT_FOUND, "File not found");
    };
    if !may_write(&state, user.id, file).await {
        return ocs_error(&uri, StatusCode::NOT_FOUND, "File not found");
    }
    match release(pool, file, user.id).await {
        Ok(Released::Done) => ocs(&uri, StatusCode::OK, "", json!([])),
        Ok(Released::NotLocked) => {
            ocs_error(&uri, StatusCode::PRECONDITION_FAILED, "File is not locked")
        }
        Ok(Released::Foreign) => ocs_error(&uri, StatusCode::LOCKED, "File is locked"),
        Err(e) => {
            tracing::error!(target: "oxicloud::inplace", error = %e, "file unlock failed");
            ocs_error(&uri, StatusCode::INTERNAL_SERVER_ERROR, "")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lock() -> Lock {
        Lock {
            file_id: Uuid::nil(),
            owner: Uuid::nil(),
            owner_uid: "bob".into(),
            token: "files_lock/x".into(),
            created: 1_797_949_573,
        }
    }

    // Measured: a locked file answers every nc:lock* property, an
    // unlocked one an empty nc:lock; the desktop client keys "read-only"
    // off nc:lock = 1.
    #[test]
    fn props_like_nextcloud() {
        let p = lock_props(Some(&lock()));
        assert!(p.starts_with("<nc:lock>1</nc:lock>"));
        assert!(p.contains("<nc:lock-owner>bob</nc:lock-owner>"));
        assert!(p.contains("<nc:lock-time>1797949573</nc:lock-time>"));
        assert!(p.contains("<nc:lock-token>files_lock/x</nc:lock-token>"));
        assert!(lock_props(None).starts_with("<nc:lock></nc:lock>"));
    }

    // Measured: someone else's write is 423 with Sabre's Locked body
    // naming the path below `files/<uid>/`.
    #[test]
    fn locked_answer_like_nextcloud() {
        let r = locked("Alice", "/lockme.txt");
        assert_eq!(r.status(), StatusCode::LOCKED);
    }

    // Caught before release: the first check subtracted i64::MIN and the
    // worker panicked on the first write after start.
    #[test]
    fn first_check_does_not_overflow() {
        assert!(!still_fresh(1_797_949_573, i64::MIN));
        assert!(still_fresh(100, 90));
        assert!(!still_fresh(200, 90));
    }

    // Caught before release: upstream writes an empty nc:lock of its own,
    // and a client reading the first one saw every locked file unlocked.
    #[test]
    fn upstream_empty_lock_is_replaced() {
        let block = b"<d:prop><nc:lock></nc:lock><oc:size>1</oc:size></d:prop>".to_vec();
        let out = String::from_utf8(insert(block, &lock_props(Some(&lock())))).unwrap();
        assert_eq!(out.matches("<nc:lock>").count(), 1);
        assert!(out.contains("<nc:lock>1</nc:lock>"));
    }

    #[test]
    fn user_lock_header() {
        let req = Request::builder()
            .method("LOCK")
            .header("X-User-Lock", "1")
            .body(Body::empty())
            .unwrap();
        assert!(is_user_lock(&req));
        let req = Request::builder()
            .method("LOCK")
            .body(Body::empty())
            .unwrap();
        assert!(!is_user_lock(&req));
    }
}
