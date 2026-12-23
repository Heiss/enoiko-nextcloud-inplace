//! `/ocs/v{1,2}.php/apps/files_sharing/api/v1/remote_shares`: the shares
//! other servers made with the caller, pending or accepted, and accepting,
//! declining or leaving them (federation step 2, decision
//! `nc-federation.md`). Shapes and messages are the reference's.

use std::sync::Arc;

use axum::{
    Router,
    extract::{Path, State},
    http::{StatusCode, Uri},
    middleware,
    response::Response,
    routing::{get, post},
};
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

use super::incoming;
use crate::application::ports::scope_ports::{Access, Condition, Op, Scope};
use crate::application::services::scope_table::{PolicyRegistry, Site};
use crate::common::di::AppState;
use crate::inplace::shares::{ocs, ocs_error};
use crate::interfaces::middleware::auth::AuthUser;
use crate::interfaces::nextcloud::basic_auth_middleware::basic_auth_middleware;

const V1_LIST: &str = "/ocs/v1.php/apps/files_sharing/api/v1/remote_shares";
const V2_LIST: &str = "/ocs/v2.php/apps/files_sharing/api/v1/remote_shares";
const V1_PENDING: &str = "/ocs/v1.php/apps/files_sharing/api/v1/remote_shares/pending";
const V2_PENDING: &str = "/ocs/v2.php/apps/files_sharing/api/v1/remote_shares/pending";
const V1_PENDING_ONE: &str = "/ocs/v1.php/apps/files_sharing/api/v1/remote_shares/pending/{id}";
const V2_PENDING_ONE: &str = "/ocs/v2.php/apps/files_sharing/api/v1/remote_shares/pending/{id}";
const V1_ONE: &str = "/ocs/v1.php/apps/files_sharing/api/v1/remote_shares/{id}";
const V2_ONE: &str = "/ocs/v2.php/apps/files_sharing/api/v1/remote_shares/{id}";

/// Listing is reading one's shares; answering one changes them.
const POLICIES: [(&str, &str, Access); 12] = [
    ("GET", V1_LIST, Access::ReadOnly),
    ("GET", V2_LIST, Access::ReadOnly),
    ("GET", V1_PENDING, Access::ReadOnly),
    ("GET", V2_PENDING, Access::ReadOnly),
    ("POST", V1_PENDING_ONE, Access::ReadWrite),
    ("POST", V2_PENDING_ONE, Access::ReadWrite),
    ("DELETE", V1_PENDING_ONE, Access::ReadWrite),
    ("DELETE", V2_PENDING_ONE, Access::ReadWrite),
    ("GET", V1_ONE, Access::ReadOnly),
    ("GET", V2_ONE, Access::ReadOnly),
    ("DELETE", V1_ONE, Access::ReadWrite),
    ("DELETE", V2_ONE, Access::ReadWrite),
];

pub fn routes(state: Arc<AppState>) -> Router<Arc<AppState>> {
    let mut r = Router::new();
    for path in [V1_LIST, V2_LIST] {
        r = r.route(path, get(accepted));
    }
    for path in [V1_PENDING, V2_PENDING] {
        r = r.route(path, get(pending));
    }
    for path in [V1_PENDING_ONE, V2_PENDING_ONE] {
        r = r.route(path, post(accept).delete(decline));
    }
    for path in [V1_ONE, V2_ONE] {
        r = r.route(path, get(one).delete(leave));
    }
    r.route_layer(middleware::from_fn_with_state(
        state.clone(),
        crate::interfaces::middleware::policy::policy_gate_layer,
    ))
    .layer(middleware::from_fn_with_state(state, basic_auth_middleware))
}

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

#[derive(sqlx::FromRow)]
struct Row {
    id: i64,
    remote: String,
    endpoint: String,
    remote_id: String,
    secret: String,
    name: String,
    owner_name: String,
    mountpoint: Option<String>,
    accepted: bool,
    file_id: Option<i64>,
    mimetype: Option<String>,
    permissions: Option<i32>,
    mtime: Option<i64>,
    item_type: Option<String>,
    item_size: Option<i64>,
}

const COLUMNS: &str = "id, remote, endpoint, remote_id, secret, name, owner_name, mountpoint, \
     accepted, file_id, mimetype, permissions, mtime, item_type, item_size";

impl Row {
    fn server(&self) -> incoming::Server<'_> {
        incoming::Server {
            remote: &self.remote,
            endpoint: &self.endpoint,
        }
    }

    /// The reference's shape: `owner` is the display name it was sent,
    /// the file fields stay null until the share is mounted (read from
    /// the sender when it is accepted, `mount::row_facts`).
    fn json(&self, uid: &str) -> Value {
        let mountpoint = match (&self.mountpoint, self.accepted) {
            (Some(m), true) => m.clone(),
            _ => format!("{{{{TemporaryMountPointName#/{}}}}}", self.name),
        };
        json!({
            "id": self.id.to_string(),
            "parent": null,
            "share_type": 0,
            "remote": self.remote,
            "remote_id": self.remote_id,
            "refresh_token": self.secret,
            "name": format!("/{}", self.name),
            "owner": self.owner_name,
            "user": uid,
            "mountpoint": mountpoint,
            "accepted": i32::from(self.accepted),
            "file_id": self.file_id,
            "mimetype": self.mimetype,
            "permissions": self.permissions,
            "mtime": self.mtime,
            "type": self.item_type,
            "item_size": self.item_size,
        })
    }
}

macro_rules! pool_or_500 {
    ($state:expr, $uri:expr) => {
        match $state.db_pool.as_deref() {
            Some(p) => p,
            None => return ocs_error(&$uri, StatusCode::INTERNAL_SERVER_ERROR, ""),
        }
    };
}

async fn uid(pool: &PgPool, user: &AuthUser) -> Arc<str> {
    crate::inplace::nc_uid::resolve(Some(pool), user.id, &user.username).await
}

async fn rows(pool: &PgPool, user: Uuid, accepted: bool) -> Result<Vec<Row>, sqlx::Error> {
    sqlx::query_as(&format!(
        "SELECT {COLUMNS} FROM inplace.nc_remote_shares
          WHERE user_id = $1 AND accepted = $2 ORDER BY id"
    ))
    .bind(user)
    .bind(accepted)
    .fetch_all(pool)
    .await
}

async fn row(pool: &PgPool, user: Uuid, id: i64) -> Result<Option<Row>, sqlx::Error> {
    sqlx::query_as(&format!(
        "SELECT {COLUMNS} FROM inplace.nc_remote_shares WHERE user_id = $1 AND id = $2"
    ))
    .bind(user)
    .bind(id)
    .fetch_optional(pool)
    .await
}

fn failed(uri: &Uri, e: &dyn std::fmt::Display) -> Response {
    tracing::error!(target: "oxicloud::nc", "remote shares: {e}");
    ocs_error(uri, StatusCode::INTERNAL_SERVER_ERROR, "")
}

async fn list(state: Arc<AppState>, user: AuthUser, uri: Uri, accepted: bool) -> Response {
    let pool = pool_or_500!(state, uri);
    let uid = uid(pool, &user).await;
    match rows(pool, user.id, accepted).await {
        Ok(rows) => ocs(
            &uri,
            StatusCode::OK,
            "OK",
            Value::Array(rows.iter().map(|r| r.json(&uid)).collect()),
        ),
        Err(e) => failed(&uri, &e),
    }
}

async fn accepted(State(state): State<Arc<AppState>>, user: AuthUser, uri: Uri) -> Response {
    list(state, user, uri, true).await
}

async fn pending(State(state): State<Arc<AppState>>, user: AuthUser, uri: Uri) -> Response {
    list(state, user, uri, false).await
}

async fn one(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    uri: Uri,
    Path(id): Path<String>,
) -> Response {
    let pool = pool_or_500!(state, uri);
    let found = match id.parse::<i64>() {
        Ok(id) => row(pool, user.id, id).await,
        Err(_) => Ok(None),
    };
    match found {
        Ok(Some(r)) if r.accepted => {
            let uid = uid(pool, &user).await;
            ocs(&uri, StatusCode::OK, "OK", r.json(&uid))
        }
        Ok(_) => ocs_error(&uri, StatusCode::NOT_FOUND, "share does not exist"),
        Err(e) => failed(&uri, &e),
    }
}

/// The caller's pending share `id`, or the reference's 404.
async fn pending_row(pool: &PgPool, user: Uuid, id: &str) -> Result<Option<Row>, sqlx::Error> {
    let Ok(id) = id.parse::<i64>() else {
        return Ok(None);
    };
    Ok(row(pool, user, id).await?.filter(|r| !r.accepted))
}

const WRONG_ID: &str = "Wrong share ID, share does not exist.";

fn base(state: &AppState) -> String {
    state
        .core
        .config
        .base_url()
        .trim_end_matches('/')
        .to_owned()
}

/// A mount point for `name` among the caller's accepted shares, as
/// Nextcloud makes one unique: `name`, then `name (2)`, ….
async fn free_mountpoint(pool: &PgPool, user: Uuid, name: &str) -> Result<String, sqlx::Error> {
    let taken: Vec<String> = sqlx::query_scalar(
        "SELECT mountpoint FROM inplace.nc_remote_shares
          WHERE user_id = $1 AND accepted AND mountpoint IS NOT NULL",
    )
    .bind(user)
    .fetch_all(pool)
    .await?;
    let mut candidate = format!("/{name}");
    let mut n = 2;
    while taken.contains(&candidate) {
        candidate = format!("/{name} ({n})");
        n += 1;
    }
    Ok(candidate)
}

async fn accept(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    uri: Uri,
    Path(id): Path<String>,
) -> Response {
    let pool = pool_or_500!(state, uri);
    let r = match pending_row(pool, user.id, &id).await {
        Ok(Some(r)) => r,
        Ok(None) => return ocs_error(&uri, StatusCode::NOT_FOUND, WRONG_ID),
        Err(e) => return failed(&uri, &e),
    };
    let mountpoint = match free_mountpoint(pool, user.id, &r.name).await {
        Ok(m) => m,
        Err(e) => return failed(&uri, &e),
    };
    let done = sqlx::query(
        "UPDATE inplace.nc_remote_shares SET accepted = true, mountpoint = $3
          WHERE id = $1 AND user_id = $2 AND NOT accepted",
    )
    .bind(r.id)
    .bind(user.id)
    .bind(&mountpoint)
    .execute(pool)
    .await;
    if let Err(e) = done {
        return failed(&uri, &e);
    }
    let _ = sqlx::query(
        "DELETE FROM notif.notifications
          WHERE user_id = $1 AND kind = $2 AND (payload->>'remote_share_id')::bigint = $3",
    )
    .bind(user.id)
    .bind(incoming::KIND)
    .bind(r.id)
    .execute(pool)
    .await;
    incoming::notify(
        pool,
        &base(&state),
        r.server(),
        "SHARE_ACCEPTED",
        &r.remote_id,
        &r.secret,
        "Recipient accept the share",
    )
    .await;
    // Mounting reads the root at the sender, as the reference does; an
    // unreachable sender leaves the facts null and the mount empty.
    let m = super::mount::Mount {
        id: r.id,
        remote: r.remote.clone(),
        secret: r.secret.clone(),
        mountpoint: mountpoint.trim_start_matches('/').to_owned(),
        owner_name: r.owner_name.clone(),
    };
    if let Some((file_id, mime, perms, mtime, kind, size)) =
        super::mount::row_facts(&state, &m).await
    {
        let _ = sqlx::query(
            "UPDATE inplace.nc_remote_shares
                SET file_id = $2, mimetype = $3, permissions = $4, mtime = $5,
                    item_type = $6, item_size = $7
              WHERE id = $1",
        )
        .bind(r.id)
        .bind(file_id)
        .bind(mime)
        .bind(perms as i32)
        .bind(mtime)
        .bind(kind)
        .bind(size)
        .execute(pool)
        .await;
    }
    ocs(&uri, StatusCode::OK, "OK", json!([]))
}

/// Leave an accepted share by deleting its mount point over WebDAV, as
/// `DELETE remote_shares/{id}` does.
pub(super) async fn leave_mount(
    state: &AppState,
    pool: &PgPool,
    user: Uuid,
    id: i64,
) -> Result<(), sqlx::Error> {
    match row(pool, user, id).await? {
        Some(r) if r.accepted => drop_and_tell(state, pool, user, &r).await,
        _ => Ok(()),
    }
}

/// Drop a share and tell its sender, as declining and leaving both do.
async fn drop_and_tell(
    state: &AppState,
    pool: &PgPool,
    user: Uuid,
    r: &Row,
) -> Result<(), sqlx::Error> {
    incoming::forget(pool, r.id, user).await?;
    incoming::notify(
        pool,
        &base(state),
        r.server(),
        "SHARE_DECLINED",
        &r.remote_id,
        &r.secret,
        "Recipient declined the share",
    )
    .await;
    Ok(())
}

async fn decline(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    uri: Uri,
    Path(id): Path<String>,
) -> Response {
    let pool = pool_or_500!(state, uri);
    let r = match pending_row(pool, user.id, &id).await {
        Ok(Some(r)) => r,
        Ok(None) => return ocs_error(&uri, StatusCode::NOT_FOUND, WRONG_ID),
        Err(e) => return failed(&uri, &e),
    };
    match drop_and_tell(&state, pool, user.id, &r).await {
        Ok(()) => ocs(&uri, StatusCode::OK, "OK", json!([])),
        Err(e) => failed(&uri, &e),
    }
}

async fn leave(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    uri: Uri,
    Path(id): Path<String>,
) -> Response {
    let pool = pool_or_500!(state, uri);
    let found = match id.parse::<i64>() {
        Ok(id) => row(pool, user.id, id).await,
        Err(_) => Ok(None),
    };
    let r = match found {
        Ok(Some(r)) if r.accepted => r,
        Ok(_) => {
            return ocs_error(
                &uri,
                StatusCode::NOT_FOUND,
                "Wrong share ID, share does not exist",
            );
        }
        Err(e) => return failed(&uri, &e),
    };
    match drop_and_tell(&state, pool, user.id, &r).await {
        Ok(()) => ocs(&uri, StatusCode::OK, "OK", json!([])),
        Err(e) => failed(&uri, &e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn r(accepted: bool) -> Row {
        Row {
            id: 7,
            remote: "http://peer.example/".into(),
            endpoint: "http://peer.example/ocm".into(),
            remote_id: "80".into(),
            secret: "s".into(),
            name: "acc-me".into(),
            owner_name: "Carol".into(),
            mountpoint: accepted.then(|| "/acc-me".into()),
            accepted,
            file_id: None,
            mimetype: None,
            permissions: None,
            mtime: None,
            item_type: None,
            item_size: None,
        }
    }

    #[test]
    fn pending_and_accepted_look_like_nextcloud() {
        let p = r(false).json("Alice");
        assert_eq!(p["id"], "7");
        assert_eq!(p["name"], "/acc-me");
        assert_eq!(p["mountpoint"], "{{TemporaryMountPointName#/acc-me}}");
        assert_eq!(p["accepted"], 0);
        assert!(p["file_id"].is_null());
        let a = r(true).json("Alice");
        assert_eq!(a["mountpoint"], "/acc-me");
        assert_eq!(a["accepted"], 1);
        assert_eq!(a["owner"], "Carol");
    }
}
