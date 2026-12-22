//! Nextcloud's notifications API over Enoiko's own notifications.
//!
//! `/ocs/v2.php/apps/notifications/api/v2/notifications`, which the desktop
//! client and the phones poll. Upstream answered an empty list whatever was
//! in the bell. The unread ones are listed here, and dismissing one on a
//! phone marks it as read, so the bell and the clients agree. Shapes are
//! those of Nextcloud 35.0.4, measured.
//!
//! A kind this module has no words for is left out rather than shown as an
//! empty line.

use std::collections::HashMap;
use std::sync::Arc;

use axum::{
    Router,
    body::Bytes,
    extract::{Path, State},
    http::{HeaderMap, HeaderValue, StatusCode, Uri, header},
    middleware,
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

use super::reminders;
use super::shares::{ocs, ocs_error};
use crate::application::ports::scope_ports::{Condition, Op};
use crate::application::services::scope_table::{PolicyRegistry, Site};
use crate::common::di::AppState;
use crate::domain::entities::notification::{Notification, SharegrantedPayload, kind};
use crate::domain::repositories::notification_repository::NotificationListFilter;
use crate::interfaces::middleware::auth::AuthUser;
use crate::interfaces::nextcloud::basic_auth_middleware::basic_auth_middleware;

const LIST: &str = "/ocs/v2.php/apps/notifications/api/v2/notifications";
const ONE: &str = "/ocs/v2.php/apps/notifications/api/v2/notifications/{id}";
const EXISTS: &str = "/ocs/v2.php/apps/notifications/api/v2/notifications/exists";

/// Beside upstream's `GET` on the list, whose route is upstream's
/// (`interfaces/nextcloud/routes.rs` points it at [`list`]).
const POLICIES: [(&str, &str); 4] = [
    ("DELETE", LIST),
    ("GET", ONE),
    ("DELETE", ONE),
    ("POST", EXISTS),
];

pub fn routes(state: Arc<AppState>) -> Router<Arc<AppState>> {
    Router::new()
        .route(LIST, axum::routing::delete(dismiss_all))
        .route(EXISTS, post(exist))
        .route(ONE, get(fetch).delete(dismiss))
        .route_layer(middleware::from_fn_with_state(
            state.clone(),
            crate::interfaces::middleware::policy::policy_gate_layer,
        ))
        .layer(middleware::from_fn_with_state(state, basic_auth_middleware))
}

/// Scopeless like the list (`nc-notifications-for-app-passwords.md`).
pub fn declare_policies(reg: &mut PolicyRegistry) {
    for (method, path) in POLICIES {
        reg.declare(
            Site::Exact(Op::Rest(method, path)),
            vec![Condition::scopeless()],
        );
    }
}

pub fn non_spec_ops() -> Vec<Op> {
    POLICIES.iter().map(|(m, p)| Op::Rest(m, p)).collect()
}

fn failed(uri: &Uri, e: &dyn std::fmt::Display) -> Response {
    tracing::error!(target: "oxicloud::inplace", error = %e, "notifications failed");
    ocs_error(uri, StatusCode::INTERNAL_SERVER_ERROR, "")
}

/// The caller's unread notifications that can be shown, with their numbers.
async fn unread(state: &AppState, user: &AuthUser) -> Result<Vec<(i64, Value)>, String> {
    let (Some(pool), Some(service)) = (state.db_pool.as_deref(), &state.notification_service)
    else {
        return Ok(Vec::new());
    };
    let filter = NotificationListFilter {
        unread_only: true,
        ..Default::default()
    };
    let rows = service
        .list_for_user(user.id, filter)
        .await
        .map_err(|e| e.to_string())?;
    let base = state.core.config.base_url();
    let mut shown = Vec::new();
    for row in rows {
        if let Some(words) = words(pool, &base, &row).await {
            shown.push((row, words));
        }
    }
    let ids: Vec<Uuid> = shown.iter().map(|(row, _)| row.id).collect();
    let numbers = numbers(pool, &ids).await.map_err(|e| e.to_string())?;
    let uid = super::nc_uid::resolve(Some(pool), user.id, &user.username).await;
    Ok(shown
        .into_iter()
        .filter_map(|(row, words)| {
            let id = *numbers.get(&row.id)?;
            Some((id, words.render(id, &uid, &row)))
        })
        .collect())
}

/// The numbers Nextcloud clients know notifications by. Clients poll, so
/// nothing is written once every notification has one.
async fn numbers(pool: &PgPool, ids: &[Uuid]) -> Result<HashMap<Uuid, i64>, sqlx::Error> {
    const SQL: &str = "SELECT notification_id, id FROM inplace.nc_notification_ids
                        WHERE notification_id = ANY($1)";
    let known: Vec<(Uuid, i64)> = sqlx::query_as(SQL).bind(ids).fetch_all(pool).await?;
    if known.len() == ids.len() {
        return Ok(known.into_iter().collect());
    }
    // Oldest first, so that a newer notification has a higher number.
    sqlx::query(
        "INSERT INTO inplace.nc_notification_ids (notification_id)
         SELECT id FROM notif.notifications WHERE id = ANY($1) ORDER BY created_at
         ON CONFLICT DO NOTHING",
    )
    .bind(ids)
    .execute(pool)
    .await?;
    let all: Vec<(Uuid, i64)> = sqlx::query_as(SQL).bind(ids).fetch_all(pool).await?;
    Ok(all.into_iter().collect())
}

struct Words {
    app: &'static str,
    object_type: &'static str,
    object_id: String,
    /// With `{name}` for each of `params`.
    subject: &'static str,
    params: Vec<(&'static str, Value)>,
    link: String,
    action: Option<&'static str>,
}

fn param<'a>(v: &'a Value, key: &str) -> &'a str {
    v.get(key).and_then(Value::as_str).unwrap_or_default()
}

async fn words(pool: &PgPool, base: &str, n: &Notification) -> Option<Words> {
    match n.kind.as_str() {
        reminders::KIND => {
            let nc_id = n.payload.get("nc_id").and_then(Value::as_i64)?;
            Some(Words {
                app: "files_reminders",
                object_type: "reminder",
                object_id: n.payload.get("reminder_id")?.to_string(),
                subject: "Reminder for {name}",
                params: vec![(
                    "name",
                    json!({
                        "type": "highlight",
                        "id": nc_id.to_string(),
                        "name": param(&n.payload, "resource_name"),
                    }),
                )],
                link: format!("{base}{}", path_of(&n.payload)),
                action: Some("View file"),
            })
        }
        kind::SHARE_GRANTED => {
            let p: SharegrantedPayload = serde_json::from_value(n.payload.clone()).ok()?;
            let who: Option<String> =
                sqlx::query_scalar("SELECT username FROM auth.users WHERE id = $1")
                    .bind(p.granter_id)
                    .fetch_optional(pool)
                    .await
                    .ok()?;
            let who = who.unwrap_or_default();
            let shown = super::nc_profile::display_name_for(&who).to_string();
            Some(Words {
                app: "files_sharing",
                object_type: "local_share",
                object_id: p.resource_id.to_string(),
                subject: "{user} shared {share} with you",
                params: vec![
                    ("user", json!({ "type": "user", "id": who, "name": shown })),
                    (
                        "share",
                        json!({
                            "type": "highlight",
                            "id": p.resource_id,
                            "name": p.resource_name.unwrap_or(p.resource_type),
                        }),
                    ),
                ],
                link: format!("{base}/shared-with-me"),
                action: None,
            })
        }
        _ => None,
    }
}

/// Where Enoiko shows the file: its folder, with the file opened.
fn path_of(payload: &Value) -> String {
    let id = param(payload, "resource_id");
    let folder = param(payload, "navigate_folder_id");
    match (param(payload, "resource_type"), folder) {
        ("file", "") => format!("/shared-with-me?file={id}"),
        ("file", folder) => format!("/files/{folder}?file={id}"),
        _ => format!("/files/{id}"),
    }
}

impl Words {
    fn render(&self, id: i64, uid: &str, n: &Notification) -> Value {
        let mut subject = self.subject.to_owned();
        for (key, p) in &self.params {
            subject = subject.replace(&format!("{{{key}}}"), param(p, "name"));
        }
        let params: serde_json::Map<String, Value> = self
            .params
            .iter()
            .map(|(k, v)| ((*k).to_owned(), v.clone()))
            .collect();
        let actions: Vec<Value> = self
            .action
            .iter()
            .map(|label| json!({ "label": label, "link": self.link, "type": "WEB", "primary": true }))
            .collect();
        json!({
            "notification_id": id,
            "app": self.app,
            "user": uid,
            "datetime": n.created_at.format("%Y-%m-%dT%H:%M:%S+00:00").to_string(),
            "object_type": self.object_type,
            "object_id": self.object_id,
            "subject": subject,
            "message": "",
            "link": self.link,
            "subjectRich": self.subject,
            "subjectRichParameters": params,
            "messageRich": "",
            "messageRichParameters": [],
            "icon": "",
            "shouldNotify": true,
            "actions": actions,
        })
    }
}

/// Seam: `GET` on the list.
pub async fn list(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let rows = match unread(&state, &user).await {
        Ok(r) => r,
        Err(e) => return failed(&uri, &e),
    };
    // Clients poll with the ETag they got and expect 304 for "no news".
    let ids: Vec<String> = rows.iter().map(|(id, _)| id.to_string()).collect();
    let etag = format!("\"{}\"", blake3::hash(ids.join(",").as_bytes()).to_hex());
    let known = headers
        .get(header::IF_NONE_MATCH)
        .is_some_and(|v| v.as_bytes() == etag.as_bytes());
    let mut r = if known {
        StatusCode::NOT_MODIFIED.into_response()
    } else {
        let rows: Vec<Value> = rows.into_iter().map(|(_, v)| v).collect();
        ocs(&uri, StatusCode::OK, "", Value::Array(rows))
    };
    if let Ok(v) = HeaderValue::from_str(&etag) {
        r.headers_mut().insert(header::ETAG, v);
    }
    r
}

async fn fetch(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    uri: Uri,
    Path(id): Path<i64>,
) -> Response {
    match unread(&state, &user).await {
        Ok(rows) => match rows.into_iter().find(|(n, _)| *n == id) {
            Some((_, v)) => ocs(&uri, StatusCode::OK, "", v),
            None => ocs(&uri, StatusCode::NOT_FOUND, "", Value::Null),
        },
        Err(e) => failed(&uri, &e),
    }
}

/// Which of the given numbers are still there.
async fn exist(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    uri: Uri,
    body: Bytes,
) -> Response {
    let asked: Vec<i64> = serde_json::from_slice::<Value>(&body)
        .ok()
        .and_then(|v| serde_json::from_value(v.get("ids")?.clone()).ok())
        .unwrap_or_default();
    match unread(&state, &user).await {
        Ok(rows) => {
            let there: Vec<i64> = rows
                .iter()
                .map(|(id, _)| *id)
                .filter(|id| asked.contains(id))
                .collect();
            ocs(&uri, StatusCode::OK, "", json!(there))
        }
        Err(e) => failed(&uri, &e),
    }
}

/// 200 whether or not there was one, as in Nextcloud.
async fn dismiss(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    uri: Uri,
    Path(id): Path<i64>,
) -> Response {
    let (Some(pool), Some(service)) = (state.db_pool.as_deref(), &state.notification_service)
    else {
        return ocs(&uri, StatusCode::OK, "", json!([]));
    };
    let row: Result<Option<Uuid>, _> =
        sqlx::query_scalar("SELECT notification_id FROM inplace.nc_notification_ids WHERE id = $1")
            .bind(id)
            .fetch_optional(pool)
            .await;
    match row {
        // `mark_read` touches only the caller's own rows.
        Ok(Some(n)) => match service.mark_read(n, user.id).await {
            Ok(_) => ocs(&uri, StatusCode::OK, "", json!([])),
            Err(e) => failed(&uri, &e),
        },
        Ok(None) => ocs(&uri, StatusCode::OK, "", json!([])),
        Err(e) => failed(&uri, &e),
    }
}

async fn dismiss_all(State(state): State<Arc<AppState>>, user: AuthUser, uri: Uri) -> Response {
    if let Some(service) = &state.notification_service
        && let Err(e) = service.mark_all_read(user.id).await
    {
        return failed(&uri, &e);
    }
    ocs(&uri, StatusCode::OK, "", json!([]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_reminder_reads_like_nextclouds() {
        let n = Notification {
            id: Uuid::nil(),
            user_id: Uuid::nil(),
            kind: reminders::KIND.into(),
            payload: json!({}),
            created_at: "2026-12-22T06:04:04.5Z".parse().unwrap(),
            read_at: None,
        };
        let words = Words {
            app: "files_reminders",
            object_type: "reminder",
            object_id: "3".into(),
            subject: "Reminder for {name}",
            params: vec![(
                "name",
                json!({"type": "highlight", "id": "96", "name": "rem.txt"}),
            )],
            link: "https://x/files/1".into(),
            action: Some("View file"),
        };
        let v = words.render(4, "bob", &n);
        assert_eq!(v["subject"], "Reminder for rem.txt");
        assert_eq!(v["subjectRich"], "Reminder for {name}");
        assert_eq!(v["subjectRichParameters"]["name"]["id"], "96");
        assert_eq!(v["datetime"], "2026-12-22T06:04:04+00:00");
        assert_eq!(v["actions"][0]["type"], "WEB");
    }

    #[test]
    fn files_open_in_their_folder() {
        let p = |v: Value| path_of(&v);
        assert_eq!(
            p(json!({"resource_type": "file", "resource_id": "f", "navigate_folder_id": "d"})),
            "/files/d?file=f"
        );
        assert_eq!(
            p(json!({"resource_type": "folder", "resource_id": "d"})),
            "/files/d"
        );
    }
}
