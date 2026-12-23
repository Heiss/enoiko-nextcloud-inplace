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
    http::{Extensions, HeaderMap, HeaderValue, StatusCode, Uri, header},
    middleware,
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

use super::language::{self, Language};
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
/// The caller's address, as the request log and the rate limits see it.
fn caller_ip(headers: &HeaderMap, extensions: &Extensions) -> Option<std::net::IpAddr> {
    let peer = extensions
        .get::<axum::extract::ConnectInfo<std::net::SocketAddr>>()
        .map(|c| c.0);
    let ip =
        crate::interfaces::middleware::trusted_proxy::client_ip_from_parts(headers, peer, false);
    super::suspicious_login::parse_ip(&ip)
}

async fn unread(
    state: &AppState,
    user: &AuthUser,
    language: Language,
    caller: Option<std::net::IpAddr>,
) -> Result<Vec<(i64, Value)>, String> {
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
        if !visible(state, pool, user.id, &row).await {
            continue;
        }
        if row.kind == super::suspicious_login::KIND
            && super::suspicious_login::hidden_from(&row.payload, caller)
        {
            continue;
        }
        if let Some(words) = words(pool, &base, &row, language.0).await {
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
            Some((id, words.render(id, &uid, &row, language.0)))
        })
        .collect())
}

/// One unread notification as the push proxy carries it (`push.rs`): its
/// number and its line, rendered as the list renders it. `None` when it
/// is read, hidden or has no words.
pub(super) async fn for_push(state: &AppState, pool: &PgPool, id: Uuid) -> Option<(i64, Value)> {
    type Row = (
        Uuid,
        Uuid,
        String,
        Value,
        chrono::DateTime<chrono::Utc>,
        Option<chrono::DateTime<chrono::Utc>>,
        Option<String>,
    );
    let row: Option<Row> = sqlx::query_as(
        "SELECT n.id, n.user_id, n.kind, n.payload, n.created_at, n.read_at, u.username
           FROM notif.notifications n JOIN auth.users u ON u.id = n.user_id
          WHERE n.id = $1",
    )
    .bind(id)
    .fetch_optional(pool)
    .await
    .ok()
    .flatten();
    let (id, user_id, kind, payload, created_at, read_at, username) = row?;
    let n = Notification {
        id,
        user_id,
        kind,
        payload,
        created_at,
        read_at,
    };
    if n.read_at.is_some() || !visible(state, pool, user_id, &n).await {
        return None;
    }
    let base = state.core.config.base_url();
    // The phone is not asking: only the account's own choice counts.
    let language = language::of(Some(pool), user_id, &HeaderMap::new()).await;
    let words = words(pool, &base, &n, language).await?;
    let nid = *numbers(pool, &[n.id]).await.ok()?.get(&n.id)?;
    let username: Arc<str> = Arc::from(username.unwrap_or_default().as_str());
    let uid = super::nc_uid::resolve(Some(pool), user_id, &username).await;
    Some((nid, words.render(nid, &uid, &n, language)))
}

/// A mention is shown only while its account can see the item, as on
/// Nextcloud: being named in a comment says nothing about the file.
async fn visible(state: &AppState, pool: &PgPool, user: Uuid, n: &Notification) -> bool {
    if n.kind != super::dav::comments::MENTION_KIND {
        return true;
    }
    let Some(nc_id) = n.payload.get("nc_id").and_then(Value::as_i64) else {
        return false;
    };
    matches!(
        super::dav::systemtags::find_object(state, pool, user, nc_id).await,
        Ok(Some(_))
    )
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
    /// Where the action leads, when not to `link`.
    action_link: Option<String>,
    /// An OCS address answered by `POST` (Accept) or `DELETE` (Decline),
    /// as a pending remote share is.
    answers: Option<String>,
    /// Whether the plain subject writes the user as `@name`.
    at: bool,
    /// The subject of a notification that has no rich one.
    plain: Option<&'static str>,
    /// `(plain, rich, parameters)` of the message line.
    message: Option<(String, String, Value)>,
}

fn param<'a>(v: &'a Value, key: &str) -> &'a str {
    v.get(key).and_then(Value::as_str).unwrap_or_default()
}

async fn words(pool: &PgPool, base: &str, n: &Notification, language: &str) -> Option<Words> {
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
                action: Some(if param(&n.payload, "resource_type") == "folder" {
                    "View folder"
                } else {
                    "View file"
                }),
                action_link: None,
                answers: None,
                plain: None,
                at: false,
                message: None,
            })
        }
        super::dav::comments::MENTION_KIND => Some(mention_words(base, &n.payload)?),
        super::suspicious_login::KIND => Some(suspicious_words(&n.payload, language)),
        super::federation::incoming::KIND => Some(remote_share_words(base, &n.payload)?),
        kind::SHARE_GRANTED => {
            let p: SharegrantedPayload = serde_json::from_value(n.payload.clone()).ok()?;
            // Measured: Nextcloud announces files and folders only.
            if matches!(p.resource_type.as_str(), "calendar" | "address_book") {
                return None;
            }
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
                action_link: None,
                answers: None,
                plain: None,
                at: false,
                message: None,
            })
        }
        _ => None,
    }
}

/// A mention in a comment, in Nextcloud's words: the subject names the
/// author and the file, the message is the comment with each mention as a
/// `{mention-userN}` parameter.
fn mention_words(base: &str, p: &Value) -> Option<Words> {
    let nc_id = p.get("nc_id").and_then(Value::as_i64)?;
    let author = param(p, "author_uid").to_owned();
    let author_name = param(p, "author_name").to_owned();
    let file = param(p, "resource_name").to_owned();
    let (mut plain, mut rich) = (
        param(p, "message").to_owned(),
        param(p, "message").to_owned(),
    );
    let mut params = serde_json::Map::new();
    let mentions = p
        .get("mentions")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    for (i, m) in mentions.iter().enumerate() {
        let (id, name) = (param(m, "id"), param(m, "name"));
        let key = format!("mention-user{}", i + 1);
        for token in [format!("@\"{id}\""), format!("@{id}")] {
            plain = plain.replace(&token, &format!("@{name}"));
            rich = rich.replace(&token, &format!("{{{key}}}"));
        }
        params.insert(key, json!({ "type": "user", "id": id, "name": name }));
    }
    let link = format!("{base}{}", path_of(p));
    Some(Words {
        app: "comments",
        object_type: "comment",
        object_id: p.get("comment_id")?.to_string(),
        subject: "{user} mentioned you in a comment on \"{file}\"",
        params: vec![
            (
                "user",
                json!({ "type": "user", "id": author, "name": author_name }),
            ),
            (
                "file",
                json!({
                    "type": "file",
                    "id": nc_id.to_string(),
                    "name": file,
                    "path": file,
                    "link": format!("{base}/f/{nc_id}"),
                }),
            ),
        ],
        link,
        action: Some("Go to file"),
        action_link: None,
        answers: None,
        plain: None,
        at: true,
        message: Some((plain, rich, Value::Object(params))),
    })
}

/// Nextcloud's warning about a sign-in from an unusual address; it sets
/// only the parsed lines, so the rich ones are empty.
/// A share another server made, waiting for an answer, as the reference
/// words it: the sender by cloud id, Accept and Decline on the pending
/// share (decision `nc-federation.md`).
fn remote_share_words(base: &str, p: &Value) -> Option<Words> {
    let id = p
        .get("remote_share_id")
        .and_then(Value::as_i64)?
        .to_string();
    let sender = param(p, "sender");
    let user = sender.rsplit_once('@').map_or(sender, |(u, _)| u);
    Some(Words {
        app: "files_sharing",
        object_type: "remote_share",
        object_id: id.clone(),
        subject: "You received {share} as a remote share from {user}",
        params: vec![
            (
                "share",
                json!({ "type": "pending-federated-share", "id": id, "name": param(p, "name") }),
            ),
            (
                "user",
                json!({ "type": "user", "id": user, "name": sender, "server": param(p, "server") }),
            ),
        ],
        link: String::new(),
        action: None,
        action_link: None,
        answers: Some(format!(
            "{base}/ocs/v2.php/apps/files_sharing/api/v1/remote_shares/pending/{id}"
        )),
        at: true,
        plain: None,
        message: None,
    })
}

fn suspicious_words(p: &Value, language: &str) -> Words {
    let ip = param(p, "ip").to_owned();
    Words {
        app: "suspicious_login",
        object_type: "ip",
        object_id: ip.clone(),
        subject: "",
        params: Vec::new(),
        link: String::new(),
        action: Some(super::suspicious_login::OPEN),
        action_link: Some(super::suspicious_login::lookup_link(&ip)),
        answers: None,
        plain: Some("New login detected"),
        at: false,
        message: Some((
            super::suspicious_login::message(language, &ip),
            String::new(),
            json!([]),
        )),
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
    fn render(&self, id: i64, uid: &str, n: &Notification, language: &str) -> Value {
        let rich = language::phrase(language, self.subject);
        let mut subject = rich.to_owned();
        for (key, p) in &self.params {
            let at = if self.at && param(p, "type") == "user" {
                "@"
            } else {
                ""
            };
            let name = format!("{at}{}", param(p, "name"));
            subject = subject.replace(&format!("{{{key}}}"), &name);
        }
        if let Some(plain) = self.plain {
            language::phrase(language, plain).clone_into(&mut subject);
        }
        let (message, message_rich, message_params) = match &self.message {
            Some((m, r, p)) => (m.clone(), r.clone(), p.clone()),
            None => (String::new(), String::new(), json!([])),
        };
        let params: serde_json::Map<String, Value> = self
            .params
            .iter()
            .map(|(k, v)| ((*k).to_owned(), v.clone()))
            .collect();
        let mut actions: Vec<Value> = self
            .action
            .iter()
            .map(|label| {
                let link = self.action_link.as_ref().unwrap_or(&self.link);
                json!({ "label": language::phrase(language, label), "link": link, "type": "WEB", "primary": true })
            })
            .collect();
        if let Some(link) = &self.answers {
            for (label, kind, primary) in [("Accept", "POST", true), ("Decline", "DELETE", false)] {
                actions.push(json!({
                    "label": language::phrase(language, label),
                    "link": link,
                    "type": kind,
                    "primary": primary,
                }));
            }
        }
        json!({
            "notification_id": id,
            "app": self.app,
            "user": uid,
            "datetime": n.created_at.format("%Y-%m-%dT%H:%M:%S+00:00").to_string(),
            "object_type": self.object_type,
            "object_id": self.object_id,
            "subject": subject,
            "message": message,
            "link": self.link,
            "subjectRich": rich,
            // PHP's empty array is a JSON list.
            "subjectRichParameters": if params.is_empty() { json!([]) } else { Value::Object(params) },
            "messageRich": message_rich,
            "messageRichParameters": message_params,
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
    language: Language,
    uri: Uri,
    headers: HeaderMap,
    extensions: Extensions,
) -> Response {
    let rows = match unread(&state, &user, language, caller_ip(&headers, &extensions)).await {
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
    language: Language,
    uri: Uri,
    headers: HeaderMap,
    extensions: Extensions,
    Path(id): Path<i64>,
) -> Response {
    match unread(&state, &user, language, caller_ip(&headers, &extensions)).await {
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
    language: Language,
    uri: Uri,
    headers: HeaderMap,
    extensions: Extensions,
    body: Bytes,
) -> Response {
    let asked: Vec<i64> = serde_json::from_slice::<Value>(&body)
        .ok()
        .and_then(|v| serde_json::from_value(v.get("ids")?.clone()).ok())
        .unwrap_or_default();
    match unread(&state, &user, language, caller_ip(&headers, &extensions)).await {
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
    fn a_suspicious_login_reads_like_nextclouds() {
        // Measured on the reference (suspicious_login 13.0.0): plain lines
        // only, empty rich ones with a list (not an object) of parameters,
        // and the lookup as the primary web action.
        let n = Notification {
            id: Uuid::nil(),
            user_id: Uuid::nil(),
            kind: super::super::suspicious_login::KIND.into(),
            payload: json!({ "ip": "203.0.113.9" }),
            created_at: "2026-12-23T00:14:58Z".parse().unwrap(),
            read_at: None,
        };
        let say = |l| suspicious_words(&n.payload, l).render(21, "bob", &n, l);
        let v = say("de");
        assert_eq!(v["subject"], "Neue Anmeldung erkannt");
        assert_eq!(v["actions"][0]["label"], "Öffne iplookup.flagfox.net ↗");
        let message = v["message"].as_str().unwrap();
        assert!(message.starts_with("Eine neue Anmeldung mit deinem Konto wurde erkannt."));
        assert!(
            message.contains("203.0.113.9") && message.ends_with("https://iplookup.flagfox.net")
        );
        let v = say("en");
        assert_eq!(v["app"], "suspicious_login");
        assert_eq!(v["object_type"], "ip");
        assert_eq!(v["object_id"], "203.0.113.9");
        assert_eq!(v["subject"], "New login detected");
        assert_eq!(v["subjectRich"], "");
        assert_eq!(v["subjectRichParameters"], json!([]));
        assert_eq!(v["messageRich"], "");
        assert_eq!(v["link"], "");
        assert!(
            v["message"]
                .as_str()
                .unwrap()
                .contains("The IP address 203.0.113.9 was classified as suspicious")
        );
        assert_eq!(
            v["actions"],
            json!([{ "label": "Open iplookup.flagfox.net ↗",
                     "link": "https://iplookup.flagfox.net/?ip=203.0.113.9",
                     "type": "WEB", "primary": true }])
        );
    }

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
            action_link: None,
            answers: None,
            plain: None,
            at: false,
            message: None,
        };
        let v = words.render(4, "bob", &n, "en");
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

    /// A mention in a comment reads as on the reference: the author and
    /// file in the subject, the comment with the mention as a parameter.
    #[test]
    fn a_mention_reads_like_nextclouds() {
        let payload = json!({
            "comment_id": 1, "nc_id": 138, "resource_type": "file", "resource_id": "f",
            "resource_name": "c.txt", "navigate_folder_id": "d", "author_uid": "bob",
            "author_name": "bob", "message": "hello @Alice",
            "mentions": [{"id": "Alice", "name": "Alice Uppercase"}],
        });
        let n = Notification {
            id: Uuid::nil(),
            user_id: Uuid::nil(),
            kind: super::super::dav::comments::MENTION_KIND.into(),
            payload: payload.clone(),
            created_at: "2026-12-22T15:53:35Z".parse().unwrap(),
            read_at: None,
        };
        let v = mention_words("http://h", &payload)
            .unwrap()
            .render(14, "Alice", &n, "en");
        // Regression: the lock screen read English on a German account.
        let de = mention_words("http://h", &payload)
            .unwrap()
            .render(14, "Alice", &n, "de");
        assert_eq!(
            de["subject"],
            "@bob hat dich in einem Kommentar zu \"c.txt\" erwähnt"
        );
        assert_eq!(de["actions"][0]["label"], "Zur Datei wechseln");
        assert_eq!(v["app"], "comments");
        assert_eq!(v["object_type"], "comment");
        assert_eq!(v["object_id"], "1");
        assert_eq!(v["subject"], "@bob mentioned you in a comment on \"c.txt\"");
        assert_eq!(
            v["subjectRich"],
            "{user} mentioned you in a comment on \"{file}\""
        );
        assert_eq!(v["message"], "hello @Alice Uppercase");
        assert_eq!(v["messageRich"], "hello {mention-user1}");
        assert_eq!(
            v["messageRichParameters"]["mention-user1"],
            json!({"type": "user", "id": "Alice", "name": "Alice Uppercase"})
        );
        assert_eq!(v["subjectRichParameters"]["file"]["id"], "138");
    }
}
