//! Online status, as Nextcloud's user_status app:
//! `/ocs/v2.php/apps/user_status/api/v1/…`.
//!
//! The desktop client's tray menu and the phones' account screen show and
//! set it, and send a heartbeat while they run. Upstream has none. The
//! layer keeps one row per account in `inplace.nc_user_status` (schema
//! step 18). Measured on the 35.0.4 reference (decision
//! `inplace/docs/decisions/nc-user-status.md`):
//!
//! * `PUT heartbeat` (`online` or `away`) sets an automatic status and
//!   answers it; a status the person chose (do not disturb, invisible,
//!   busy) stays and the answer is 204; anything else is 400.
//! * `PUT user_status/status` sets a chosen status; an unknown type is 400.
//! * `PUT user_status/message/custom` (`statusIcon`, `message` ≤ 80
//!   characters, `clearAt` in the future) and `…/message/predefined`
//!   (`messageId` from the predefined list) set the message;
//!   `DELETE user_status/message` clears it. A message past its `clearAt`
//!   is gone.
//! * Others see `invisible` as `offline`, and an automatic status not
//!   renewed for 15 minutes as `offline`.
//!
//! Scopeless like the notifications (a client's app password must reach
//! it); only internal accounts may look at other people's status.

use std::sync::Arc;

use axum::{
    Router,
    body::Bytes,
    extract::{Path, State},
    http::{HeaderMap, StatusCode, Uri},
    middleware,
    response::{IntoResponse, Response},
    routing::{get, put},
};
use chrono::Utc;
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

use super::language::{self, Language};
use super::shares::{ocs, ocs_error};
use crate::application::ports::scope_ports::{Condition, Op};
use crate::application::services::scope_table::{PolicyRegistry, Site};
use crate::common::di::AppState;
use crate::interfaces::middleware::auth::AuthUser;
use crate::interfaces::nextcloud::basic_auth_middleware::basic_auth_middleware;

const HEARTBEAT: &str = "/ocs/v2.php/apps/user_status/api/v1/heartbeat";
const OWN: &str = "/ocs/v2.php/apps/user_status/api/v1/user_status";
const OWN_STATUS: &str = "/ocs/v2.php/apps/user_status/api/v1/user_status/status";
const OWN_CUSTOM: &str = "/ocs/v2.php/apps/user_status/api/v1/user_status/message/custom";
const OWN_PREDEFINED: &str = "/ocs/v2.php/apps/user_status/api/v1/user_status/message/predefined";
const OWN_MESSAGE: &str = "/ocs/v2.php/apps/user_status/api/v1/user_status/message";
const PREDEFINED: &str = "/ocs/v2.php/apps/user_status/api/v1/predefined_statuses";
const STATUSES: &str = "/ocs/v2.php/apps/user_status/api/v1/statuses";
const STATUS_OF: &str = "/ocs/v2.php/apps/user_status/api/v1/statuses/{uid}";

const POLICIES: [(&str, &str); 9] = [
    ("PUT", HEARTBEAT),
    ("GET", OWN),
    ("PUT", OWN_STATUS),
    ("PUT", OWN_CUSTOM),
    ("PUT", OWN_PREDEFINED),
    ("DELETE", OWN_MESSAGE),
    ("GET", PREDEFINED),
    ("GET", STATUSES),
    ("GET", STATUS_OF),
];

/// The status types a person can choose.
const TYPES: [&str; 6] = ["online", "away", "dnd", "busy", "invisible", "offline"];
/// Nextcloud's `MAXIMUM_MESSAGE_LENGTH`.
const MAX_MESSAGE: usize = 80;
/// After this long without a heartbeat an automatic status reads offline.
const STALE_SECS: i64 = 15 * 60;
const MAX_BODY: usize = 16 * 1024;

pub fn routes(state: Arc<AppState>) -> Router<Arc<AppState>> {
    Router::new()
        .route(HEARTBEAT, put(heartbeat))
        .route(OWN, get(own))
        .route(OWN_STATUS, put(set_status))
        .route(OWN_CUSTOM, put(set_custom))
        .route(OWN_PREDEFINED, put(set_predefined))
        .route(OWN_MESSAGE, axum::routing::delete(clear_message))
        .route(PREDEFINED, get(predefined))
        .route(STATUSES, get(statuses))
        .route(STATUS_OF, get(status_of))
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
            vec![Condition::scopeless()],
        );
    }
}

pub fn non_spec_ops() -> Vec<Op> {
    POLICIES.iter().map(|(m, p)| Op::Rest(m, p)).collect()
}

pub fn capability() -> Value {
    json!({
        "enabled": true,
        // Reverting to a backed-up status (`revert`) is not offered.
        "restore": false,
        "supports_emoji": true,
        "supports_busy": true,
    })
}

/// One predefined message: id, icon, text and when it clears itself.
struct Predefined {
    id: &'static str,
    icon: &'static str,
    message: &'static str,
    clear_at: Option<(&'static str, Value)>,
}

fn predefined_list() -> [Predefined; 6] {
    [
        Predefined {
            id: "meeting",
            icon: "📅",
            message: "In a meeting",
            clear_at: Some(("period", json!(3600))),
        },
        Predefined {
            id: "commuting",
            icon: "🚌",
            message: "Commuting",
            clear_at: Some(("period", json!(1800))),
        },
        Predefined {
            id: "be-right-back",
            icon: "⏳",
            message: "Be right back",
            clear_at: Some(("period", json!(900))),
        },
        Predefined {
            id: "remote-work",
            icon: "🏡",
            message: "Working remotely",
            clear_at: Some(("end-of", json!("day"))),
        },
        Predefined {
            id: "sick-leave",
            icon: "🤒",
            message: "Out sick",
            clear_at: Some(("end-of", json!("day"))),
        },
        Predefined {
            id: "vacationing",
            icon: "🌴",
            message: "Vacationing",
            clear_at: None,
        },
    ]
}

fn find_predefined(id: &str) -> Option<Predefined> {
    predefined_list().into_iter().find(|p| p.id == id)
}

#[derive(sqlx::FromRow, Debug, Clone, PartialEq)]
struct Row {
    user_id: Uuid,
    status: String,
    status_at: i64,
    is_user_defined: bool,
    message: Option<String>,
    message_id: Option<String>,
    icon: Option<String>,
    clear_at: Option<i64>,
}

impl Row {
    fn fresh(user_id: Uuid) -> Self {
        Row {
            user_id,
            status: "offline".into(),
            status_at: Utc::now().timestamp(),
            is_user_defined: false,
            message: None,
            message_id: None,
            icon: None,
            clear_at: None,
        }
    }

    /// The message, unless its time is up.
    fn expire_message(&mut self, now: i64) {
        if self.clear_at.is_some_and(|t| t <= now) {
            self.message = None;
            self.message_id = None;
            self.icon = None;
            self.clear_at = None;
        }
    }

    /// The account's own view.
    fn own(&self, uid: &str) -> Value {
        json!({
            "userId": uid,
            "message": self.message,
            "messageId": self.message_id,
            "messageIsPredefined": self.message_id.is_some(),
            "icon": self.icon,
            "clearAt": self.clear_at,
            "status": self.status,
            "statusIsUserDefined": self.is_user_defined,
        })
    }

    /// The message and its icon, those of a predefined one too.
    fn spelled_out(&self, language: &str) -> (Option<String>, Option<String>) {
        match self.message_id.as_deref().and_then(find_predefined) {
            Some(p) => (
                Some(language::phrase(language, p.message).to_owned()),
                Some(p.icon.to_string()),
            ),
            None => (self.message.clone(), self.icon.clone()),
        }
    }

    /// What others see: a predefined message spelled out, invisible and
    /// a stale automatic status as offline.
    fn public(&self, uid: &str, now: i64, language: &str) -> Value {
        let status = if self.status == "invisible"
            || (!self.is_user_defined && now - self.status_at > STALE_SECS)
        {
            "offline"
        } else {
            self.status.as_str()
        };
        let (message, icon) = self.spelled_out(language);
        json!({
            "userId": uid,
            "message": message,
            "icon": icon,
            "clearAt": self.clear_at,
            "status": status,
        })
    }
}

fn pool(state: &AppState) -> Option<&PgPool> {
    state.db_pool.as_deref()
}

async fn load(pool: &PgPool, user: Uuid) -> Result<Option<Row>, sqlx::Error> {
    let row: Option<Row> = sqlx::query_as(
        "SELECT user_id, status, status_at, is_user_defined, message, message_id, icon, clear_at
           FROM inplace.nc_user_status WHERE user_id = $1",
    )
    .bind(user)
    .fetch_optional(pool)
    .await?;
    Ok(row.map(|mut r| {
        r.expire_message(Utc::now().timestamp());
        r
    }))
}

async fn store(pool: &PgPool, r: &Row) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO inplace.nc_user_status
                (user_id, status, status_at, is_user_defined, message, message_id, icon, clear_at)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8)
         ON CONFLICT (user_id) DO UPDATE SET
            status = EXCLUDED.status, status_at = EXCLUDED.status_at,
            is_user_defined = EXCLUDED.is_user_defined, message = EXCLUDED.message,
            message_id = EXCLUDED.message_id, icon = EXCLUDED.icon,
            clear_at = EXCLUDED.clear_at",
    )
    .bind(r.user_id)
    .bind(&r.status)
    .bind(r.status_at)
    .bind(r.is_user_defined)
    .bind(&r.message)
    .bind(&r.message_id)
    .bind(&r.icon)
    .bind(r.clear_at)
    .execute(pool)
    .await?;
    Ok(())
}

async fn uid_of(pool: &PgPool, user: &AuthUser) -> String {
    super::nc_uid::resolve(Some(pool), user.id, &user.username)
        .await
        .to_string()
}

fn failed(uri: &Uri, e: &dyn std::fmt::Display) -> Response {
    tracing::error!(target: "oxicloud::inplace", error = %e, "user status failed");
    ocs_error(uri, StatusCode::INTERNAL_SERVER_ERROR, "")
}

fn bad(uri: &Uri, message: &str) -> Response {
    ocs_error(uri, StatusCode::BAD_REQUEST, message)
}

/// The caller's row, created on first use.
async fn mine(pool: &PgPool, user: &AuthUser) -> Result<Row, sqlx::Error> {
    Ok(load(pool, user.id)
        .await?
        .unwrap_or_else(|| Row::fresh(user.id)))
}

async fn heartbeat(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let Some(pool) = pool(&state) else {
        return failed(&uri, &"no database");
    };
    let p = super::shares::params(&uri, &headers, &body);
    let status = p.get("status").map(String::as_str).unwrap_or_default();
    if !matches!(status, "online" | "away") {
        return bad(&uri, "");
    }
    let mut row = match mine(pool, &user).await {
        Ok(r) => r,
        Err(e) => return failed(&uri, &e),
    };
    if row.is_user_defined && !matches!(row.status.as_str(), "online" | "away") {
        return StatusCode::NO_CONTENT.into_response();
    }
    if !row.is_user_defined {
        row.status = status.to_string();
    }
    row.status_at = Utc::now().timestamp();
    if let Err(e) = store(pool, &row).await {
        return failed(&uri, &e);
    }
    ocs(
        &uri,
        StatusCode::OK,
        "",
        row.own(&uid_of(pool, &user).await),
    )
}

async fn own(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    Language(language): Language,
    uri: Uri,
) -> Response {
    let Some(pool) = pool(&state) else {
        return failed(&uri, &"no database");
    };
    match load(pool, user.id).await {
        // Measured: reading spells a predefined message out, the answers to
        // changes do not.
        Ok(Some(mut r)) => {
            (r.message, r.icon) = r.spelled_out(language);
            ocs(&uri, StatusCode::OK, "", r.own(&uid_of(pool, &user).await))
        }
        Ok(None) => ocs_error(
            &uri,
            StatusCode::NOT_FOUND,
            "No status for the current user",
        ),
        Err(e) => failed(&uri, &e),
    }
}

async fn set_status(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if body.len() > MAX_BODY {
        return bad(&uri, "request too large");
    }
    let Some(pool) = pool(&state) else {
        return failed(&uri, &"no database");
    };
    let p = super::shares::params(&uri, &headers, &body);
    let kind = p.get("statusType").cloned().unwrap_or_default();
    if !TYPES.contains(&kind.as_str()) {
        return bad(&uri, &format!("Status-type \"{kind}\" is not supported"));
    }
    let mut row = match mine(pool, &user).await {
        Ok(r) => r,
        Err(e) => return failed(&uri, &e),
    };
    row.status = kind;
    row.status_at = Utc::now().timestamp();
    row.is_user_defined = true;
    if let Err(e) = store(pool, &row).await {
        return failed(&uri, &e);
    }
    ocs(
        &uri,
        StatusCode::OK,
        "",
        row.own(&uid_of(pool, &user).await),
    )
}

/// `clearAt`: absent, or a time still to come.
fn clear_at(
    p: &std::collections::HashMap<String, String>,
    now: i64,
) -> Result<Option<i64>, &'static str> {
    match p
        .get("clearAt")
        .map(|s| s.trim())
        .filter(|s| !s.is_empty() && *s != "null")
    {
        None => Ok(None),
        Some(s) => match s.parse::<i64>() {
            Ok(t) if t > now => Ok(Some(t)),
            Ok(_) => Err("ClearAt is in the past"),
            Err(_) => Err("ClearAt is not a valid timestamp"),
        },
    }
}

async fn set_custom(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if body.len() > MAX_BODY {
        return bad(&uri, "request too large");
    }
    let Some(pool) = pool(&state) else {
        return failed(&uri, &"no database");
    };
    let p = super::shares::params(&uri, &headers, &body);
    let message = p.get("message").cloned().unwrap_or_default();
    if message.chars().count() > MAX_MESSAGE {
        return bad(
            &uri,
            "Message is longer than supported length of 80 characters",
        );
    }
    let icon = p.get("statusIcon").filter(|s| !s.is_empty()).cloned();
    if icon.as_ref().is_some_and(|i| i.chars().count() > 8) {
        return bad(&uri, "Status-Icon is longer than one character");
    }
    let clear = match clear_at(&p, Utc::now().timestamp()) {
        Ok(c) => c,
        Err(m) => return bad(&uri, m),
    };
    let mut row = match mine(pool, &user).await {
        Ok(r) => r,
        Err(e) => return failed(&uri, &e),
    };
    row.message = (!message.is_empty()).then_some(message);
    row.message_id = None;
    row.icon = icon;
    row.clear_at = clear;
    if let Err(e) = store(pool, &row).await {
        return failed(&uri, &e);
    }
    ocs(
        &uri,
        StatusCode::OK,
        "",
        row.own(&uid_of(pool, &user).await),
    )
}

async fn set_predefined(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if body.len() > MAX_BODY {
        return bad(&uri, "request too large");
    }
    let Some(pool) = pool(&state) else {
        return failed(&uri, &"no database");
    };
    let p = super::shares::params(&uri, &headers, &body);
    let id = p.get("messageId").cloned().unwrap_or_default();
    if find_predefined(&id).is_none() {
        return bad(&uri, &format!("Message-Id \"{id}\" is not supported"));
    }
    let clear = match clear_at(&p, Utc::now().timestamp()) {
        Ok(c) => c,
        Err(m) => return bad(&uri, m),
    };
    let mut row = match mine(pool, &user).await {
        Ok(r) => r,
        Err(e) => return failed(&uri, &e),
    };
    row.message = None;
    row.message_id = Some(id);
    row.icon = None;
    row.clear_at = clear;
    if let Err(e) = store(pool, &row).await {
        return failed(&uri, &e);
    }
    ocs(
        &uri,
        StatusCode::OK,
        "",
        row.own(&uid_of(pool, &user).await),
    )
}

async fn clear_message(State(state): State<Arc<AppState>>, user: AuthUser, uri: Uri) -> Response {
    let Some(pool) = pool(&state) else {
        return failed(&uri, &"no database");
    };
    let r = sqlx::query(
        "UPDATE inplace.nc_user_status
            SET message = NULL, message_id = NULL, icon = NULL, clear_at = NULL
          WHERE user_id = $1",
    )
    .bind(user.id)
    .execute(pool)
    .await;
    match r {
        Ok(_) => ocs(&uri, StatusCode::OK, "", json!([])),
        Err(e) => failed(&uri, &e),
    }
}

async fn predefined(Language(language): Language, uri: Uri) -> Response {
    let list: Vec<Value> = predefined_list()
        .iter()
        .map(|p| {
            json!({
                "id": p.id,
                "icon": p.icon,
                "message": language::phrase(language, p.message),
                "clearAt": p.clear_at.as_ref().map(|(t, v)| json!({ "type": t, "time": v })),
            })
        })
        .collect();
    ocs(&uri, StatusCode::OK, "", Value::Array(list))
}

/// Whether the caller may see other people's status: internal accounts
/// only, so a guest learns nothing about who else is here.
fn may_look(user: &AuthUser) -> bool {
    user.kind.is_internal()
}

#[derive(sqlx::FromRow)]
struct Listed {
    uid: String,
    #[sqlx(flatten)]
    row: Row,
}

const LISTED: &str = "SELECT coalesce(n.nc_uid, u.username) AS uid, s.user_id, s.status,
        s.status_at, s.is_user_defined, s.message, s.message_id, s.icon, s.clear_at,
        s.message_at
   FROM inplace.nc_user_status s
   JOIN auth.users u ON u.id = s.user_id
   LEFT JOIN inplace.nc_uids n ON n.user_id = s.user_id
  WHERE u.active AND u.is_external = FALSE";

/// What the people picker says of `accounts`: only those that ever had a
/// status.
pub(super) async fn beside(
    pool: &PgPool,
    accounts: &[Uuid],
    language: &str,
) -> std::collections::HashMap<Uuid, Value> {
    let rows: Result<Vec<Listed>, sqlx::Error> =
        sqlx::query_as(&format!("{LISTED} AND s.user_id = ANY($1)"))
            .bind(accounts)
            .fetch_all(pool)
            .await;
    let now = Utc::now().timestamp();
    rows.unwrap_or_else(|e| {
        tracing::warn!(target: "oxicloud::inplace", error = %e, "status lookup failed");
        Vec::new()
    })
    .into_iter()
    .map(|mut l| {
        l.row.expire_message(now);
        let mut v = l.row.public(&l.uid, now, language);
        if let Some(v) = v.as_object_mut() {
            v.remove("userId");
        }
        (l.row.user_id, v)
    })
    .collect()
}

/// One entry of the dashboard's "Recent statuses".
pub(super) struct Recent {
    pub user_id: Uuid,
    pub uid: String,
    pub icon: Option<String>,
    pub message: Option<String>,
    pub at: i64,
}

#[derive(sqlx::FromRow)]
struct RecentRow {
    uid: String,
    message_at: i64,
    #[sqlx(flatten)]
    row: Row,
}

/// Others' latest chosen statuses and messages, newest first, as
/// Nextcloud's widget lists them: a message, an icon, or a status other
/// than online, away and offline. Empty for callers who may not look.
pub(super) async fn recent(
    pool: &PgPool,
    user: &AuthUser,
    language: &str,
    since: Option<i64>,
    limit: i64,
) -> Result<Vec<Recent>, sqlx::Error> {
    if !may_look(user) {
        return Ok(Vec::new());
    }
    let rows: Vec<RecentRow> = sqlx::query_as(&format!(
        "SELECT q.* FROM ({LISTED}) q
          WHERE q.user_id <> $1 AND q.message_at <> 0 AND q.message_at > $2
            AND (q.status NOT IN ('online', 'away', 'offline')
                 OR q.message_id IS NOT NULL OR q.icon IS NOT NULL OR q.message IS NOT NULL)
          ORDER BY q.message_at DESC LIMIT $3"
    ))
    .bind(user.id)
    .bind(since.unwrap_or(0))
    .bind(limit)
    .fetch_all(pool)
    .await?;
    let now = Utc::now().timestamp();
    Ok(rows
        .into_iter()
        .map(|mut r| {
            r.row.expire_message(now);
            let (message, icon) = r.row.spelled_out(language);
            Recent {
                user_id: r.row.user_id,
                uid: r.uid,
                icon,
                message,
                at: r.message_at,
            }
        })
        .collect())
}

async fn statuses(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    Language(language): Language,
    uri: Uri,
    axum::extract::Query(q): axum::extract::Query<std::collections::HashMap<String, String>>,
) -> Response {
    let Some(pool) = pool(&state) else {
        return failed(&uri, &"no database");
    };
    if !may_look(&user) {
        return ocs(&uri, StatusCode::OK, "", json!([]));
    }
    let limit: i64 = q
        .get("limit")
        .and_then(|s| s.parse().ok())
        .unwrap_or(100)
        .clamp(1, 1000);
    let offset: i64 = q
        .get("offset")
        .and_then(|s| s.parse().ok())
        .unwrap_or(0)
        .max(0);
    let rows: Result<Vec<Listed>, sqlx::Error> =
        sqlx::query_as(&format!("{LISTED} ORDER BY s.user_id LIMIT $1 OFFSET $2"))
            .bind(limit)
            .bind(offset)
            .fetch_all(pool)
            .await;
    let now = Utc::now().timestamp();
    match rows {
        Ok(rows) => ocs(
            &uri,
            StatusCode::OK,
            "",
            Value::Array(
                rows.into_iter()
                    .map(|mut l| {
                        l.row.expire_message(now);
                        l.row.public(&l.uid, now, language)
                    })
                    .collect(),
            ),
        ),
        Err(e) => failed(&uri, &e),
    }
}

async fn status_of(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    Language(language): Language,
    uri: Uri,
    Path(uid): Path<String>,
) -> Response {
    let Some(pool) = pool(&state) else {
        return failed(&uri, &"no database");
    };
    let none = || {
        ocs_error(
            &uri,
            StatusCode::NOT_FOUND,
            "No status for the requested userId",
        )
    };
    if !may_look(&user) {
        return none();
    }
    let row: Result<Option<Listed>, sqlx::Error> = sqlx::query_as(&format!(
        "{LISTED} AND lower(coalesce(n.nc_uid, u.username)) = lower($1)"
    ))
    .bind(&uid)
    .fetch_optional(pool)
    .await;
    let now = Utc::now().timestamp();
    match row {
        Ok(Some(mut l)) => {
            l.row.expire_message(now);
            ocs(
                &uri,
                StatusCode::OK,
                "",
                l.row.public(&l.uid, now, language),
            )
        }
        Ok(None) => none(),
        Err(e) => failed(&uri, &e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row() -> Row {
        Row {
            status_at: 1000,
            ..Row::fresh(Uuid::nil())
        }
    }

    #[test]
    fn others_see_invisible_and_stale_as_offline() {
        let mut r = row();
        r.status = "online".into();
        assert_eq!(r.public("bob", 1000 + 60, "en")["status"], "online");
        assert_eq!(
            r.public("bob", 1000 + STALE_SECS + 1, "en")["status"],
            "offline"
        );
        r.is_user_defined = true;
        r.status = "dnd".into();
        assert_eq!(
            r.public("bob", 1000 + STALE_SECS + 1, "en")["status"],
            "dnd"
        );
        r.status = "invisible".into();
        assert_eq!(r.public("bob", 1001, "en")["status"], "offline");
        assert_eq!(r.own("bob")["status"], "invisible");
    }

    #[test]
    fn predefined_messages_are_spelled_out_for_others() {
        let mut r = row();
        r.message_id = Some("meeting".into());
        r.clear_at = Some(5000);
        let own = r.own("bob");
        assert_eq!(
            (own["message"].clone(), own["messageIsPredefined"].clone()),
            (Value::Null, json!(true))
        );
        let public = r.public("bob", 1001, "en");
        assert_eq!(public["message"], "In a meeting");
        assert_eq!(public["icon"], "📅");
        r.expire_message(5000);
        assert_eq!(r.message_id, None);
        assert_eq!(r.clear_at, None);
    }

    #[test]
    fn clear_at_must_lie_ahead() {
        let mut p = std::collections::HashMap::new();
        assert_eq!(clear_at(&p, 100), Ok(None));
        p.insert("clearAt".to_string(), "200".to_string());
        assert_eq!(clear_at(&p, 100), Ok(Some(200)));
        assert_eq!(clear_at(&p, 300), Err("ClearAt is in the past"));
    }

    #[test]
    fn the_predefined_list_is_nextclouds() {
        let ids: Vec<&str> = predefined_list().iter().map(|p| p.id).collect();
        assert_eq!(
            ids,
            [
                "meeting",
                "commuting",
                "be-right-back",
                "remote-work",
                "sick-leave",
                "vacationing"
            ]
        );
    }
}
