//! Comments on files and folders: `/remote.php/dav/comments/files/<fileid>`.
//!
//! The files sidebar of the web UI and the apps' details view read and
//! write them here. Upstream has no comments; the layer keeps them in
//! `inplace.nc_comments` and each reader's "read up to" mark in
//! `inplace.nc_comment_read_markers` (schema step 17). Measured on the
//! 35.0.4 reference (decision `inplace/docs/decisions/nc-comments.md`):
//!
//! | request | answer |
//! |---|---|
//! | `PROPFIND comments/files/<id>` | the collection (`oc:readMarker`) and, at depth 1, every comment, newest first |
//! | `REPORT` `oc:filter-comments` (`limit`, `offset`, `datetime`) | a page of comments, newest first |
//! | `POST` JSON `{actorType, verb, message}` | 201, `Content-Location` names the comment; 400 without a verb or over 1000 characters; 415 for anything but JSON |
//! | `PROPPATCH <comment>` `oc:message` | the author only, otherwise 403 |
//! | `DELETE <comment>` | the author only, otherwise 403 |
//! | `PROPPATCH` collection `oc:readMarker` | marks the caller's reading |
//!
//! Who can read the file can read and write its comments; anyone else gets
//! 404, so a file id says nothing. Mentioned accounts are notified, and see
//! it while they can see the file (`super::super::notifications`).

use std::collections::HashMap;
use std::sync::Arc;

use axum::{
    extract::{Request, State},
    http::{HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use chrono::{DateTime, Utc};
use serde_json::json;
use sqlx::PgPool;
use uuid::Uuid;

use super::collection;
use super::systemtags::{Object, find_object};
use super::xml::{self, DAV, OC, Value, qn};
use crate::application::adapters::webdav_adapter::{PropFindType, QualifiedName};
use crate::common::di::AppState;
use crate::domain::entities::notification::NewNotification;
use crate::interfaces::errors::AppError;

pub const PREFIX: &str = "/remote.php/dav/comments";
/// The notification kind of a mention (`super::super::notifications`).
pub const MENTION_KIND: &str = "inplace.comment_mention";

/// Nextcloud's `MAX_MESSAGE_LENGTH`.
const MAX_MESSAGE: usize = 1000;
const MAX_BODY: usize = 64 * 1024;
/// A page of `oc:filter-comments` without a limit.
const DEFAULT_LIMIT: i64 = 20;

#[derive(sqlx::FromRow, Debug, Clone)]
struct Comment {
    id: i64,
    actor_uid: String,
    /// `None` once the account is deleted.
    actor_user: Option<Uuid>,
    verb: String,
    message: String,
    created_at: DateTime<Utc>,
}

const COLUMNS: &str = "c.id, c.actor_uid, c.actor_user, c.verb, c.message, c.created_at";

/// An account named in a message.
#[derive(Debug, Clone, PartialEq)]
struct Mention {
    user_id: Uuid,
    uid: String,
    display: String,
}

fn db_error(e: sqlx::Error) -> AppError {
    AppError::internal_error(format!("comments: {e}"))
}

fn sabre_forbidden(message: &str) -> Response {
    let body = format!(
        "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<d:error xmlns:d=\"DAV:\" \
         xmlns:s=\"http://sabredav.org/ns\">\n  \
         <s:exception>Sabre\\DAV\\Exception\\Forbidden</s:exception>\n  \
         <s:message>{}</s:message>\n</d:error>\n",
        xml::escape(message)
    );
    let mut r = (StatusCode::FORBIDDEN, body).into_response();
    r.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/xml; charset=utf-8"),
    );
    r
}

/// The `@uid` and `@"uid with spaces"` tokens of a message, as Nextcloud's
/// mention pattern finds them: at the start or after whitespace.
fn mention_tokens(message: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let chars: Vec<char> = message.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let starts = chars[i] == '@' && (i == 0 || chars[i - 1].is_whitespace());
        if !starts {
            i += 1;
            continue;
        }
        let mut j = i + 1;
        let token: String = if chars.get(j) == Some(&'"') {
            j += 1;
            let start = j;
            while j < chars.len() && chars[j] != '"' {
                j += 1;
            }
            if j >= chars.len() {
                i += 1;
                continue;
            }
            let t = chars[start..j].iter().collect();
            j += 1;
            t
        } else {
            let start = j;
            while j < chars.len()
                && (chars[j].is_alphanumeric() || matches!(chars[j], '_' | '-' | '@' | '.' | '\''))
            {
                j += 1;
            }
            chars[start..j].iter().collect()
        };
        let token = token
            .strip_prefix("user/")
            .unwrap_or(&token)
            .trim_end_matches('.')
            .to_string();
        if !token.is_empty() && !out.iter().any(|t| t.eq_ignore_ascii_case(&token)) {
            out.push(token);
        }
        i = j.max(i + 1);
    }
    out
}

/// The accounts the tokens name, by Nextcloud uid, case-insensitively.
async fn resolve_mentions(pool: &PgPool, tokens: &[String]) -> Vec<Mention> {
    if tokens.is_empty() {
        return Vec::new();
    }
    let lower: Vec<String> = tokens.iter().map(|t| t.to_lowercase()).collect();
    let rows: Vec<(Uuid, String)> = sqlx::query_as(
        "SELECT u.id, coalesce(n.nc_uid, u.username)
           FROM auth.users u LEFT JOIN inplace.nc_uids n ON n.user_id = u.id
          WHERE lower(coalesce(n.nc_uid, u.username)) = ANY($1)",
    )
    .bind(&lower)
    .fetch_all(pool)
    .await
    .unwrap_or_default();
    let mut out = Vec::new();
    for t in &lower {
        if let Some((id, uid)) = rows.iter().find(|(_, u)| u.to_lowercase() == *t) {
            let display = crate::inplace::nc_profile::display_name(Some(pool), *id, uid)
                .await
                .to_string();
            out.push(Mention {
                user_id: *id,
                uid: uid.clone(),
                display,
            });
        }
    }
    out
}

/// The comment operations on one file or folder, for one caller.
struct Thread<'a> {
    state: &'a Arc<AppState>,
    pool: &'a PgPool,
    caller: Uuid,
    caller_uid: String,
    nc_id: i64,
    object: Object,
}

impl Thread<'_> {
    fn object_filter(&self) -> (Option<Uuid>, Option<Uuid>) {
        self.object.columns()
    }

    async fn list(
        &self,
        limit: i64,
        offset: i64,
        newer_than: Option<DateTime<Utc>>,
    ) -> Result<Vec<Comment>, AppError> {
        let (file, folder) = self.object_filter();
        sqlx::query_as::<_, Comment>(&format!(
            "SELECT {COLUMNS} FROM inplace.nc_comments c
              WHERE (c.file_id = $1 OR c.folder_id = $2)
                AND ($3::timestamptz IS NULL OR c.created_at > $3)
              ORDER BY c.created_at DESC, c.id DESC
              LIMIT $4 OFFSET $5"
        ))
        .bind(file)
        .bind(folder)
        .bind(newer_than)
        .bind(limit)
        .bind(offset)
        .fetch_all(self.pool)
        .await
        .map_err(db_error)
    }

    async fn get(&self, id: i64) -> Result<Comment, AppError> {
        let (file, folder) = self.object_filter();
        sqlx::query_as::<_, Comment>(&format!(
            "SELECT {COLUMNS} FROM inplace.nc_comments c
              WHERE c.id = $1 AND (c.file_id = $2 OR c.folder_id = $3)"
        ))
        .bind(id)
        .bind(file)
        .bind(folder)
        .fetch_optional(self.pool)
        .await
        .map_err(db_error)?
        .ok_or_else(|| AppError::not_found("Comment not found"))
    }

    async fn read_marker(&self) -> Result<Option<DateTime<Utc>>, AppError> {
        let (file, folder) = self.object_filter();
        sqlx::query_scalar(
            "SELECT marked_at FROM inplace.nc_comment_read_markers
              WHERE user_id = $1 AND (file_id = $2 OR folder_id = $3)",
        )
        .bind(self.caller)
        .bind(file)
        .bind(folder)
        .fetch_optional(self.pool)
        .await
        .map_err(db_error)
    }

    async fn mark_read(&self, at: DateTime<Utc>) -> Result<(), AppError> {
        let (file, folder) = self.object_filter();
        let conflict = if file.is_some() {
            "(user_id, file_id) WHERE file_id IS NOT NULL"
        } else {
            "(user_id, folder_id) WHERE folder_id IS NOT NULL"
        };
        sqlx::query(&format!(
            "INSERT INTO inplace.nc_comment_read_markers (user_id, file_id, folder_id, marked_at)
             VALUES ($1, $2, $3, $4)
             ON CONFLICT {conflict} DO UPDATE SET marked_at = EXCLUDED.marked_at"
        ))
        .bind(self.caller)
        .bind(file)
        .bind(folder)
        .bind(at)
        .execute(self.pool)
        .await
        .map_err(db_error)?;
        Ok(())
    }

    async fn create(&self, verb: &str, message: &str) -> Result<i64, AppError> {
        let (file, folder) = self.object_filter();
        let (id, at): (i64, DateTime<Utc>) = sqlx::query_as(
            "INSERT INTO inplace.nc_comments
                    (file_id, folder_id, actor_uid, actor_user, verb, message)
             VALUES ($1, $2, $3, $4, $5, $6)
             RETURNING id, created_at",
        )
        .bind(file)
        .bind(folder)
        .bind(&self.caller_uid)
        .bind(self.caller)
        .bind(verb)
        .bind(message)
        .fetch_one(self.pool)
        .await
        .map_err(db_error)?;
        // The author has read what they wrote, as on Nextcloud.
        self.mark_read(at).await?;
        Ok(id)
    }

    fn authored(&self, c: &Comment) -> bool {
        c.actor_user == Some(self.caller)
    }

    fn deny(&self, comment_id: i64, reason: &'static str, message: &str) -> Response {
        tracing::info!(
            target: "audit",
            event = "comment.denied",
            reason,
            caller_id = %self.caller,
            comment_id,
            "👮🏻‍♂️ comment change refused: {message}",
        );
        sabre_forbidden(message)
    }

    /// Tell each mentioned account, except the author.
    async fn notify(&self, comment_id: i64, message: &str, mentions: &[Mention]) {
        let Some(service) = self.state.notification_service.as_ref() else {
            return;
        };
        let author = crate::inplace::nc_profile::display_name(
            Some(self.pool),
            self.caller,
            &self.caller_uid,
        )
        .await
        .to_string();
        // Named as the author sees it. Nextcloud notifies every mentioned
        // account and shows the notification only while they can see the
        // item; the list does the same (`notifications::unread`).
        let Some(item) = item_for(self.state, self.pool, self.caller, self.nc_id).await else {
            return;
        };
        for m in mentions.iter().filter(|m| m.user_id != self.caller) {
            let payload = json!({
                "comment_id": comment_id,
                "nc_id": self.nc_id,
                "resource_type": item.kind,
                "resource_id": item.id,
                "resource_name": item.name,
                "navigate_folder_id": item.folder,
                "author_uid": self.caller_uid,
                "author_name": author,
                "message": message,
                "mentions": mentions
                    .iter()
                    .map(|m| json!({ "id": m.uid, "name": m.display }))
                    .collect::<Vec<_>>(),
            });
            let new = NewNotification {
                user_id: m.user_id,
                kind: MENTION_KIND.into(),
                payload,
            };
            if let Err(e) = service.create(new).await {
                tracing::warn!(target: "oxicloud::inplace", error = %e, "mention not notified");
            }
        }
    }
}

/// What a notification needs to name an item `user` can see.
struct Item {
    kind: &'static str,
    id: Uuid,
    name: String,
    folder: Option<Uuid>,
}

async fn item_for(state: &AppState, pool: &PgPool, user: Uuid, nc_id: i64) -> Option<Item> {
    let object = find_object(state, pool, user, nc_id).await.ok()??;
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
    let (name, folder): (String, Option<Uuid>) = sqlx::query_as(sql)
        .bind(id)
        .fetch_optional(pool)
        .await
        .ok()??;
    Some(Item {
        kind,
        id,
        name,
        folder,
    })
}

fn base() -> &'static str {
    crate::common::config::server_base_path()
}

fn collection_href(nc_id: i64) -> String {
    format!("{}{PREFIX}/files/{nc_id}", base())
}

fn comment_href(nc_id: i64, id: i64) -> String {
    format!("{}{PREFIX}/files/{nc_id}/{id}", base())
}

/// Seam for the files tree: where an item's comments are.
pub fn href_for(nc_id: i64) -> String {
    collection_href(nc_id)
}

fn text(s: impl Into<String>) -> Value {
    Value::Text(s.into())
}

/// An HTTP date as sabre writes it, with `GMT`.
fn http_date(t: DateTime<Utc>) -> String {
    t.format("%a, %d %b %Y %H:%M:%S GMT").to_string()
}

fn date(t: Option<DateTime<Utc>>) -> Value {
    match t {
        Some(t) => text(http_date(t)),
        None => Value::Empty,
    }
}

fn mentions_xml(ms: &[Mention]) -> Value {
    if ms.is_empty() {
        return Value::Empty;
    }
    Value::Xml(
        ms.iter()
            .map(|m| {
                format!(
                    "<oc:mention><oc:mentionType>user</oc:mentionType>\
                     <oc:mentionId>{}</oc:mentionId>\
                     <oc:mentionDisplayName>{}</oc:mentionDisplayName></oc:mention>",
                    xml::escape(&m.uid),
                    xml::escape(&m.display)
                )
            })
            .collect(),
    )
}

/// The props of a comment, in the order Nextcloud lists them on a PROPFIND.
const PROPFIND_PROPS: [(&str, &str); 20] = [
    (DAV, "resourcetype"),
    (OC, "id"),
    (OC, "parentId"),
    (OC, "topmostParentId"),
    (OC, "childrenCount"),
    (OC, "message"),
    (OC, "verb"),
    (OC, "actorType"),
    (OC, "actorId"),
    (OC, "creationDateTime"),
    (OC, "latestChildDateTime"),
    (OC, "objectType"),
    (OC, "objectId"),
    (OC, "referenceId"),
    (OC, "metaData"),
    (OC, "reactions"),
    (OC, "expireDate"),
    (OC, "actorDisplayName"),
    (OC, "mentions"),
    (OC, "isUnread"),
];

/// …and on a REPORT.
const REPORT_PROPS: [(&str, &str); 15] = [
    (OC, "id"),
    (OC, "parentId"),
    (OC, "topmostParentId"),
    (OC, "childrenCount"),
    (OC, "verb"),
    (OC, "actorType"),
    (OC, "actorId"),
    (OC, "creationDateTime"),
    (OC, "latestChildDateTime"),
    (OC, "objectType"),
    (OC, "objectId"),
    (OC, "message"),
    (OC, "actorDisplayName"),
    (OC, "isUnread"),
    (OC, "mentions"),
];

struct Rendered<'a> {
    nc_id: i64,
    marker: Option<DateTime<Utc>>,
    caller: Uuid,
    displays: &'a HashMap<String, String>,
    mentions: &'a HashMap<i64, Vec<Mention>>,
}

impl Rendered<'_> {
    fn value(&self, c: &Comment, ns: &str, name: &str) -> Option<Value> {
        Some(match (ns, name) {
            (DAV, "resourcetype") => Value::Empty,
            (OC, "id") => text(c.id.to_string()),
            (OC, "parentId" | "topmostParentId" | "childrenCount") => text("0"),
            (OC, "message") => text(c.message.clone()),
            (OC, "verb") => text(c.verb.clone()),
            (OC, "actorType") => text(if c.actor_user.is_some() {
                "users"
            } else {
                "deleted_users"
            }),
            (OC, "actorId") => text(c.actor_uid.clone()),
            (OC, "creationDateTime") => date(Some(c.created_at)),
            (OC, "objectType") => text("files"),
            (OC, "objectId") => text(self.nc_id.to_string()),
            (
                OC,
                "latestChildDateTime" | "referenceId" | "metaData" | "reactions" | "expireDate",
            ) => Value::Empty,
            (OC, "actorDisplayName") => text(
                self.displays
                    .get(&c.actor_uid)
                    .cloned()
                    .unwrap_or_else(|| c.actor_uid.clone()),
            ),
            (OC, "mentions") => {
                mentions_xml(self.mentions.get(&c.id).map_or(&[][..], Vec::as_slice))
            }
            (OC, "isUnread") => text(
                (c.actor_user != Some(self.caller) && self.marker.is_none_or(|m| c.created_at > m))
                    .to_string(),
            ),
            _ => return None,
        })
    }

    fn response(&self, c: &Comment, names: &[QualifiedName]) -> xml::Response {
        let mut r = xml::Response::new(comment_href(self.nc_id, c.id));
        for n in names {
            match self.value(c, &n.namespace, &n.name) {
                Some(v) => r.found(n, v),
                None => r.missing(n),
            }
        }
        r
    }
}

fn names(list: &[(&str, &str)]) -> Vec<QualifiedName> {
    list.iter().map(|(ns, n)| qn(ns, n)).collect()
}

/// Display names and mentions of a page of comments.
async fn decorations(
    pool: &PgPool,
    comments: &[Comment],
) -> (HashMap<String, String>, HashMap<i64, Vec<Mention>>) {
    let mut displays = HashMap::new();
    let mut mentions = HashMap::new();
    for c in comments {
        if let (Some(id), false) = (c.actor_user, displays.contains_key(&c.actor_uid)) {
            let d = crate::inplace::nc_profile::display_name(Some(pool), id, &c.actor_uid).await;
            displays.insert(c.actor_uid.clone(), d.to_string());
        }
        let ms = resolve_mentions(pool, &mention_tokens(&c.message)).await;
        mentions.insert(c.id, ms);
    }
    (displays, mentions)
}

/// The `oc:filter-comments` arguments.
#[derive(Debug, PartialEq)]
struct Filter {
    limit: i64,
    offset: i64,
    newer_than: Option<DateTime<Utc>>,
}

/// The text of each `oc:` element of a REPORT body, by local name.
fn oc_texts(body: &[u8]) -> HashMap<String, String> {
    use quick_xml::events::Event;
    use quick_xml::name::{Namespace, ResolveResult};
    let mut reader = quick_xml::NsReader::from_reader(body);
    let mut buf = Vec::new();
    let mut out = HashMap::new();
    let mut current: Option<String> = None;
    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => {
                let (ns, local) = reader.resolver().resolve_element(e.name());
                current = (ns == ResolveResult::Bound(Namespace(OC.as_bytes())))
                    .then(|| String::from_utf8_lossy(local.as_ref()).into_owned());
            }
            Ok(Event::Text(t)) => {
                if let (Some(name), Ok(text)) = (&current, t.decode()) {
                    out.entry(name.clone())
                        .or_insert_with(|| text.trim().to_string());
                }
            }
            Ok(Event::End(_)) => current = None,
            Ok(Event::Eof) | Err(_) => return out,
            Ok(_) => {}
        }
        buf.clear();
    }
}

fn filter(body: &[u8]) -> Filter {
    let texts = oc_texts(body);
    let one = |name: &str| texts.get(name).cloned();
    Filter {
        limit: one("limit")
            .and_then(|s| s.parse().ok())
            .filter(|n: &i64| *n > 0)
            .unwrap_or(DEFAULT_LIMIT)
            .min(1000),
        offset: one("offset")
            .and_then(|s| s.parse().ok())
            .unwrap_or(0)
            .max(0),
        newer_than: one("datetime").and_then(|s| parse_date(&s)),
    }
}

fn parse_date(s: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc2822(s)
        .or_else(|_| DateTime::parse_from_rfc3339(s))
        .ok()
        .map(|t| t.with_timezone(&Utc))
}

/// `POST`: the verb and message, or why not.
fn parse_post(body: &[u8]) -> Result<(String, String), &'static str> {
    let v: serde_json::Value = serde_json::from_slice(body).map_err(|_| "Invalid JSON")?;
    let verb = v
        .get("verb")
        .and_then(serde_json::Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or("Comment verb is missing")?;
    if v.get("actorType")
        .and_then(serde_json::Value::as_str)
        .is_some_and(|t| t != "users")
    {
        return Err("Unsupported actor type");
    }
    let message = v
        .get("message")
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default();
    check_length(message)?;
    Ok((verb.to_string(), message.to_string()))
}

fn check_length(message: &str) -> Result<(), &'static str> {
    if message.chars().count() > MAX_MESSAGE {
        Err("Message exceeds allowed character limit of 1000")
    } else {
        Ok(())
    }
}

pub async fn handle(State(state): State<Arc<AppState>>, req: Request) -> Response {
    dispatch(&state, req)
        .await
        .unwrap_or_else(IntoResponse::into_response)
}

async fn dispatch(state: &Arc<AppState>, req: Request) -> Result<Response, AppError> {
    let session =
        super::session(&req).ok_or_else(|| AppError::unauthorized("authentication required"))?;
    let segs = collection::segments_after(&req, PREFIX)
        .ok_or_else(|| AppError::bad_request("invalid path"))?;
    let method = req.method().as_str().to_owned();
    if method == "OPTIONS" {
        let mut r = StatusCode::OK.into_response();
        r.headers_mut().insert(
            header::ALLOW,
            HeaderValue::from_static(
                "OPTIONS, GET, HEAD, POST, DELETE, PROPFIND, PROPPATCH, REPORT",
            ),
        );
        r.headers_mut()
            .insert("DAV", HeaderValue::from_static("1, 3"));
        return Ok(r);
    }
    let (nc_id, comment_id) = match segs.as_slice() {
        [files, id] if files == "files" => (id.parse::<i64>().ok(), None),
        [files, id, c] if files == "files" => {
            (id.parse::<i64>().ok(), Some(c.parse::<i64>().unwrap_or(0)))
        }
        _ => return Err(AppError::not_found("not found")),
    };
    let nc_id = nc_id.ok_or_else(|| AppError::not_found("not found"))?;
    let pool = state
        .db_pool
        .clone()
        .ok_or_else(|| AppError::internal_error("no database"))?;
    let object = find_object(state, &pool, session.user.id, nc_id)
        .await?
        .ok_or_else(|| AppError::not_found("Entity does not exist or is not available"))?;
    let caller_uid =
        crate::inplace::nc_uid::resolve(Some(&pool), session.user.id, &session.user.username)
            .await
            .to_string();
    let t = Thread {
        state,
        pool: &pool,
        caller: session.user.id,
        caller_uid,
        nc_id,
        object,
    };
    match (method.as_str(), comment_id) {
        ("PROPFIND", None) => {
            let depth = super::depth(&req);
            let _ = super::read_propfind(req).await;
            let marker = t.read_marker().await?;
            let mut coll = xml::Response::new(format!("{}/", collection_href(nc_id)));
            coll.found(
                &qn(DAV, "resourcetype"),
                Value::Xml("<d:collection/>".into()),
            );
            coll.found(&qn(OC, "readMarker"), date(marker));
            let mut out = vec![coll];
            if depth > 0 {
                let comments = t.list(i64::from(i32::MAX), 0, None).await?;
                let (displays, mentions) = decorations(&pool, &comments).await;
                let r = Rendered {
                    nc_id,
                    marker,
                    caller: t.caller,
                    displays: &displays,
                    mentions: &mentions,
                };
                let names = names(&PROPFIND_PROPS);
                out.extend(comments.iter().map(|c| r.response(c, &names)));
            }
            Ok(super::multistatus_response(xml::multistatus(&out)))
        }
        ("REPORT", None) => {
            let body = axum::body::to_bytes(req.into_body(), MAX_BODY)
                .await
                .map_err(|_| AppError::bad_request("body too large"))?;
            let f = filter(&body);
            let comments = t.list(f.limit, f.offset, f.newer_than).await?;
            let marker = t.read_marker().await?;
            let (displays, mentions) = decorations(&pool, &comments).await;
            let r = Rendered {
                nc_id,
                marker,
                caller: t.caller,
                displays: &displays,
                mentions: &mentions,
            };
            let names = names(&REPORT_PROPS);
            let out: Vec<xml::Response> = comments.iter().map(|c| r.response(c, &names)).collect();
            Ok(super::multistatus_response(xml::multistatus(&out)))
        }
        ("POST", None) => {
            let is_json = req
                .headers()
                .get(header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok())
                .is_some_and(|v| v.trim_start().starts_with("application/json"));
            if !is_json {
                return Ok(StatusCode::UNSUPPORTED_MEDIA_TYPE.into_response());
            }
            let body = axum::body::to_bytes(req.into_body(), MAX_BODY)
                .await
                .map_err(|_| AppError::bad_request("body too large"))?;
            let (verb, message) = parse_post(&body).map_err(AppError::bad_request)?;
            let id = t.create(&verb, &message).await?;
            let mentions = resolve_mentions(&pool, &mention_tokens(&message)).await;
            t.notify(id, &message, &mentions).await;
            let mut r = StatusCode::CREATED.into_response();
            if let Ok(v) = HeaderValue::from_str(&comment_href(nc_id, id)) {
                r.headers_mut().insert(header::CONTENT_LOCATION, v);
            }
            Ok(r)
        }
        ("PROPPATCH", None) => {
            let body = axum::body::to_bytes(req.into_body(), MAX_BODY)
                .await
                .map_err(|_| AppError::bad_request("body too large"))?;
            let updates =
                xml::proppatch(&body).ok_or_else(|| AppError::bad_request("invalid PROPPATCH"))?;
            let mut r = xml::Response::new(collection_href(nc_id));
            for (name, value) in &updates {
                if name.namespace == OC && name.name == "readMarker" {
                    let at = value
                        .as_deref()
                        .and_then(parse_date)
                        .unwrap_or_else(Utc::now);
                    t.mark_read(at).await?;
                    r.found(name, Value::Empty);
                } else {
                    r.with_status(name, "403 Forbidden");
                }
            }
            Ok(super::multistatus_response(xml::multistatus(&[r])))
        }
        ("PROPFIND", Some(id)) => {
            let props = super::read_propfind(req)
                .await
                .map_err(|_| AppError::bad_request("invalid PROPFIND body"))?;
            let c = t.get(id).await?;
            let marker = t.read_marker().await?;
            let (displays, mentions) = decorations(&pool, std::slice::from_ref(&c)).await;
            let r = Rendered {
                nc_id,
                marker,
                caller: t.caller,
                displays: &displays,
                mentions: &mentions,
            };
            let names = match props {
                PropFindType::Prop(n) => n,
                _ => names(&PROPFIND_PROPS),
            };
            Ok(super::multistatus_response(xml::multistatus(&[
                r.response(&c, &names)
            ])))
        }
        ("PROPPATCH", Some(id)) => {
            let c = t.get(id).await?;
            let body = axum::body::to_bytes(req.into_body(), MAX_BODY)
                .await
                .map_err(|_| AppError::bad_request("body too large"))?;
            let updates =
                xml::proppatch(&body).ok_or_else(|| AppError::bad_request("invalid PROPPATCH"))?;
            if !t.authored(&c) {
                return Ok(t.deny(
                    id,
                    "not_author",
                    "Only authors are allowed to edit their comment.",
                ));
            }
            let mut r = xml::Response::new(comment_href(nc_id, id));
            for (name, value) in &updates {
                if name.namespace == OC && name.name == "message" {
                    let message = value.clone().unwrap_or_default();
                    if let Err(why) = check_length(&message) {
                        return Err(AppError::bad_request(why));
                    }
                    sqlx::query("UPDATE inplace.nc_comments SET message = $2 WHERE id = $1")
                        .bind(id)
                        .bind(&message)
                        .execute(&*pool)
                        .await
                        .map_err(db_error)?;
                    r.found(name, Value::Empty);
                } else {
                    r.with_status(name, "403 Forbidden");
                }
            }
            Ok(super::multistatus_response(xml::multistatus(&[r])))
        }
        ("DELETE", Some(id)) => {
            let c = t.get(id).await?;
            if !t.authored(&c) {
                return Ok(t.deny(
                    id,
                    "not_author",
                    "Only authors are allowed to delete their comment.",
                ));
            }
            sqlx::query("DELETE FROM inplace.nc_comments WHERE id = $1")
                .bind(id)
                .execute(&*pool)
                .await
                .map_err(db_error)?;
            Ok(StatusCode::NO_CONTENT.into_response())
        }
        _ => Ok(StatusCode::METHOD_NOT_ALLOWED.into_response()),
    }
}

/// Seam for the files tree: per Nextcloud id, how many comments an item
/// has and how many of them `user` has not read.
pub(crate) async fn counts(
    pool: &PgPool,
    user: Uuid,
    nc_ids: &[i64],
) -> Result<HashMap<i64, (i64, i64)>, sqlx::Error> {
    let rows: Vec<(i64, i64, i64)> = sqlx::query_as(
        "WITH n AS (
             SELECT id, object_type, object_id FROM storage.nextcloud_object_ids
              WHERE id = ANY($1)
         )
         SELECT n.id,
                count(c.id),
                count(c.id) FILTER (
                    WHERE c.actor_user IS DISTINCT FROM $2
                      AND (m.marked_at IS NULL OR c.created_at > m.marked_at))
           FROM n
           JOIN inplace.nc_comments c
             ON (n.object_type = 'file' AND c.file_id = n.object_id)
             OR (n.object_type = 'folder' AND c.folder_id = n.object_id)
           LEFT JOIN inplace.nc_comment_read_markers m
             ON m.user_id = $2
            AND ((n.object_type = 'file' AND m.file_id = n.object_id)
              OR (n.object_type = 'folder' AND m.folder_id = n.object_id))
          GROUP BY n.id",
    )
    .bind(nc_ids)
    .bind(user)
    .fetch_all(pool)
    .await?;
    Ok(rows.into_iter().map(|(id, n, u)| (id, (n, u))).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mentions_as_nextcloud_finds_them() {
        assert_eq!(mention_tokens("hello @Alice"), vec!["Alice"]);
        assert_eq!(
            mention_tokens("@bob and @\"eve space\", cc @alice."),
            vec!["bob", "eve space", "alice"]
        );
        assert!(mention_tokens("mail me at x@example.com").is_empty());
        assert_eq!(mention_tokens("@a @A"), vec!["a"]);
        assert_eq!(mention_tokens("@\"user/Frank\""), vec!["Frank"]);
        assert!(mention_tokens("@\"unterminated").is_empty());
    }

    #[test]
    fn post_bodies() {
        assert_eq!(
            parse_post(br#"{"actorType":"users","verb":"comment","message":"hi"}"#),
            Ok(("comment".into(), "hi".into()))
        );
        // An empty message is a comment too, as on Nextcloud.
        assert!(parse_post(br#"{"verb":"comment","message":""}"#).is_ok());
        assert!(parse_post(br#"{"message":"m"}"#).is_err());
        let long = format!(r#"{{"verb":"comment","message":"{}"}}"#, "x".repeat(1001));
        assert!(parse_post(long.as_bytes()).is_err());
        let max = format!(r#"{{"verb":"comment","message":"{}"}}"#, "ü".repeat(1000));
        assert!(parse_post(max.as_bytes()).is_ok());
    }

    #[test]
    fn filter_arguments() {
        let f = filter(
            br#"<oc:filter-comments xmlns:oc="http://owncloud.org/ns"><oc:limit>2</oc:limit><oc:offset>4</oc:offset><oc:datetime>Tue, 22 Dec 2026 15:53:35 GMT</oc:datetime></oc:filter-comments>"#,
        );
        assert_eq!((f.limit, f.offset), (2, 4));
        assert_eq!(
            f.newer_than.unwrap().to_rfc3339(),
            "2026-12-22T15:53:35+00:00"
        );
        let f = filter(br#"<oc:filter-comments xmlns:oc="http://owncloud.org/ns"/>"#);
        assert_eq!((f.limit, f.offset, f.newer_than), (DEFAULT_LIMIT, 0, None));
    }

    #[test]
    fn dates_as_sabre_writes_them() {
        let t: DateTime<Utc> = "2026-12-22T15:53:35Z".parse().unwrap();
        assert_eq!(http_date(t), "Tue, 22 Dec 2026 15:53:35 GMT");
        assert_eq!(parse_date("Tue, 22 Dec 2026 15:53:35 GMT"), Some(t));
    }

    #[test]
    fn mention_markup() {
        let m = Mention {
            user_id: Uuid::nil(),
            uid: "Alice".into(),
            display: "Alice <U>".into(),
        };
        let Value::Xml(x) = mentions_xml(&[m]) else {
            panic!("xml expected");
        };
        assert!(x.contains("<oc:mentionId>Alice</oc:mentionId>"));
        assert!(x.contains("Alice &lt;U&gt;"));
    }
}
