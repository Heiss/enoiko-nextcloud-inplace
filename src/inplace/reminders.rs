//! File reminders: `/ocs/v{1,2}.php/apps/files_reminders/api/v1/{fileId}`.
//!
//! An account sets a date on a file or folder it can read, and gets a
//! notification then: in Enoiko's bell, and in the Nextcloud clients, which
//! read the same notifications (`super::notifications`). Answers are those of
//! Nextcloud 35.0.4, measured; `inplace/tests/nc-compat/test_reminders.py`
//! passes against both.
//!
//! Decision: `inplace/docs/decisions/nc-file-reminders.md`.

use std::sync::Arc;

use axum::{
    Router,
    body::Bytes,
    extract::{Path, State},
    http::{HeaderMap, StatusCode, Uri},
    middleware,
    response::Response,
    routing::get,
};
use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

use super::dav::systemtags::{Object, find_object};
use super::shares::{ocs, ocs_error, params};
use crate::application::ports::scope_ports::{Access, Condition, Op, Scope};
use crate::application::services::scope_table::{PolicyRegistry, Site};
use crate::common::di::AppState;
use crate::domain::entities::notification::NewNotification;
use crate::interfaces::middleware::auth::AuthUser;
use crate::interfaces::nextcloud::basic_auth_middleware::basic_auth_middleware;

/// `kind` of the notification a due reminder becomes.
pub const KIND: &str = "file_reminder";

const V1: &str = "/ocs/v1.php/apps/files_reminders/api/v1/{id}";
const V2: &str = "/ocs/v2.php/apps/files_reminders/api/v1/{id}";

/// Setting one's own reminder changes nothing about the file, so reading
/// files is enough, as in Nextcloud, where a read-only share can have one.
const POLICIES: [(&str, &str); 6] = [
    ("GET", V1),
    ("PUT", V1),
    ("DELETE", V1),
    ("GET", V2),
    ("PUT", V2),
    ("DELETE", V2),
];

pub fn routes(state: Arc<AppState>) -> Router<Arc<AppState>> {
    Router::new()
        .route(V1, get(fetch).put(set).delete(remove))
        .route(V2, get(fetch).put(set).delete(remove))
        .route_layer(middleware::from_fn_with_state(
            state.clone(),
            crate::interfaces::middleware::policy::policy_gate_layer,
        ))
        .layer(middleware::from_fn_with_state(state, basic_auth_middleware))
}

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

fn failed(uri: &Uri, e: &dyn std::fmt::Display) -> Response {
    tracing::error!(target: "oxicloud::inplace", error = %e, "file reminder failed");
    ocs_error(uri, StatusCode::INTERNAL_SERVER_ERROR, "")
}

/// Nextcloud's date form: `2099-01-02T01:04:05+00:00`.
pub(super) fn atom(t: DateTime<Utc>) -> String {
    t.format("%Y-%m-%dT%H:%M:%S+00:00").to_string()
}

async fn fetch(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    uri: Uri,
    Path(id): Path<i64>,
) -> Response {
    let Some(pool) = state.db_pool.as_deref() else {
        return ocs_error(&uri, StatusCode::NOT_IMPLEMENTED, "");
    };
    // An unknown file answers like one without a reminder, as in Nextcloud.
    match due_date(pool, user.id, id).await {
        Ok(due) => ocs(
            &uri,
            StatusCode::OK,
            "",
            json!({ "dueDate": due.map(atom) }),
        ),
        Err(e) => failed(&uri, &e),
    }
}

pub(super) async fn due_date(
    pool: &PgPool,
    user: Uuid,
    nc_id: i64,
) -> Result<Option<DateTime<Utc>>, sqlx::Error> {
    sqlx::query_scalar("SELECT due_at FROM inplace.nc_reminders WHERE user_id = $1 AND nc_id = $2")
        .bind(user)
        .bind(nc_id)
        .fetch_optional(pool)
        .await
}

/// The caller's due dates on these nodes, for `nc:reminder-due-date`.
pub(super) async fn due_dates(
    pool: &PgPool,
    user: Uuid,
    nc_ids: &[i64],
) -> Result<std::collections::HashMap<i64, DateTime<Utc>>, sqlx::Error> {
    let rows: Vec<(i64, DateTime<Utc>)> = sqlx::query_as(
        "SELECT nc_id, due_at FROM inplace.nc_reminders WHERE user_id = $1 AND nc_id = ANY($2)",
    )
    .bind(user)
    .bind(nc_ids)
    .fetch_all(pool)
    .await?;
    Ok(rows.into_iter().collect())
}

async fn set(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    uri: Uri,
    Path(id): Path<i64>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let Some(pool) = state.db_pool.as_deref() else {
        return ocs_error(&uri, StatusCode::NOT_IMPLEMENTED, "");
    };
    let Some(due) = params(&uri, &headers, &body)
        .get("dueDate")
        .and_then(|d| DateTime::parse_from_rfc3339(d.trim()).ok())
        .map(|d| d.with_timezone(&Utc))
        .filter(|d| *d > Utc::now())
    else {
        return ocs_error(&uri, StatusCode::BAD_REQUEST, "");
    };
    let object = match find_object(&state, pool, user.id, id).await {
        Ok(Some(o)) => o,
        Ok(None) => return ocs_error(&uri, StatusCode::NOT_FOUND, ""),
        Err(e) => return failed(&uri, &e.message),
    };
    match save(pool, user.id, id, object, due).await {
        Ok(true) => ocs(&uri, StatusCode::CREATED, "", json!([])),
        Ok(false) => ocs(&uri, StatusCode::OK, "", json!([])),
        Err(e) => failed(&uri, &e),
    }
}

/// Also the importer's. `true` when there was none before.
pub(super) async fn save(
    pool: &PgPool,
    user: Uuid,
    nc_id: i64,
    object: Object,
    due: DateTime<Utc>,
) -> Result<bool, sqlx::Error> {
    let (file, folder) = object.columns();
    sqlx::query_scalar(
        "INSERT INTO inplace.nc_reminders (user_id, nc_id, file_id, folder_id, due_at)
         VALUES ($1, $2, $3, $4, $5)
         ON CONFLICT (user_id, nc_id) DO UPDATE SET due_at = EXCLUDED.due_at
         RETURNING xmax = 0",
    )
    .bind(user)
    .bind(nc_id)
    .bind(file)
    .bind(folder)
    .bind(due)
    .fetch_one(pool)
    .await
}

async fn remove(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    uri: Uri,
    Path(id): Path<i64>,
) -> Response {
    let Some(pool) = state.db_pool.as_deref() else {
        return ocs_error(&uri, StatusCode::NOT_IMPLEMENTED, "");
    };
    match delete(pool, user.id, id).await {
        Ok(true) => ocs(&uri, StatusCode::OK, "", json!([])),
        Ok(_) => ocs_error(&uri, StatusCode::NOT_FOUND, ""),
        Err(e) => failed(&uri, &e),
    }
}

/// `true` when there was one.
pub(super) async fn delete(pool: &PgPool, user: Uuid, nc_id: i64) -> Result<bool, sqlx::Error> {
    sqlx::query("DELETE FROM inplace.nc_reminders WHERE user_id = $1 AND nc_id = $2")
        .bind(user)
        .bind(nc_id)
        .execute(pool)
        .await
        .map(|r| r.rows_affected() > 0)
}

// ───────────────────────────── when they are due ───────────────────

#[derive(sqlx::FromRow)]
struct Due {
    id: i64,
    user_id: Uuid,
    nc_id: i64,
}

/// Turn every due reminder into a notification. Returns how many.
///
/// The row is locked while its notification is written and deleted after
/// that: two servers on one database do not send it twice, and a crash in
/// between sends it again rather than never.
pub(super) async fn send_due(state: &AppState, pool: &PgPool) -> Result<usize, sqlx::Error> {
    let mut sent = 0;
    loop {
        let mut tx = pool.begin().await?;
        let Some(due) = sqlx::query_as::<_, Due>(
            "SELECT id, user_id, nc_id FROM inplace.nc_reminders
              WHERE due_at <= now() ORDER BY due_at LIMIT 1 FOR UPDATE SKIP LOCKED",
        )
        .fetch_optional(&mut *tx)
        .await?
        else {
            return Ok(sent);
        };
        // Nothing for a file the account lost access to, or put in the trash:
        // its name is none of their business, or no longer of interest.
        let payload = match payload(state, pool, &due).await {
            Ok(p) => p,
            Err(e) => {
                tracing::warn!(target: "oxicloud::inplace", error = %e,
                    "reminder not sent; trying again");
                return Ok(sent);
            }
        };
        if let Some(payload) = payload {
            let Some(service) = state.notification_service.as_ref() else {
                return Ok(sent);
            };
            let new = NewNotification {
                user_id: due.user_id,
                kind: KIND.into(),
                payload,
            };
            if let Err(e) = service.create(new).await {
                tracing::warn!(target: "oxicloud::inplace", error = %e,
                    "reminder not sent; trying again");
                return Ok(sent);
            }
            sent += 1;
        }
        sqlx::query("DELETE FROM inplace.nc_reminders WHERE id = $1")
            .bind(due.id)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
    }
}

/// What the notification needs to name the file and lead to it; nothing when
/// the account cannot see the file any more.
async fn payload(state: &AppState, pool: &PgPool, due: &Due) -> Result<Option<Value>, String> {
    let Some(object) = find_object(state, pool, due.user_id, due.nc_id)
        .await
        .map_err(|e| e.message)?
    else {
        return Ok(None);
    };
    let (sql, kind, id) = match object {
        Object::File(id) => (
            "SELECT name, folder_id FROM storage.files WHERE id = $1 AND NOT is_trashed",
            "file",
            id,
        ),
        Object::Folder(id) => (
            "SELECT name, id FROM storage.folders WHERE id = $1 AND NOT is_trashed",
            "folder",
            id,
        ),
    };
    let found: Option<(String, Option<Uuid>)> = sqlx::query_as(sql)
        .bind(id)
        .fetch_optional(pool)
        .await
        .map_err(|e| e.to_string())?;
    Ok(found.map(|(name, folder)| {
        json!({
            "reminder_id": due.id,
            "nc_id": due.nc_id,
            "resource_type": kind,
            "resource_id": id,
            "resource_name": name,
            "navigate_folder_id": folder,
        })
    }))
}
