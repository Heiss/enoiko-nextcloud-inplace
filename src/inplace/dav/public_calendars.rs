//! `/remote.php/dav/public-calendars/<token>/`: calendars their owner has
//! published, for whoever has the link, and `?export` of any calendar.
//!
//! People subscribe to these addresses (`…/<token>?export`) from other
//! calendar programs, so they have to go on after the move
//! ([decision](../../../inplace/docs/decisions/nc-public-calendars.md)).
//! The token is the only key. A visitor reads as the owner, but only the one
//! calendar, only through the methods here, and with the eyes of a stranger
//! (`event_privacy::for_visitor`).

use std::collections::HashMap;
use std::sync::Arc;

use axum::extract::{Request, State};
use axum::http::{HeaderValue, Method, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use sqlx::PgPool;
use uuid::Uuid;

use super::calendars;
use super::collection::{self, Privileges};
use super::shared::owner_principal;
use super::xml::{self, CALDAV, CS, DAV, ICAL, OC, Value};
use super::{calendar_settings, delegate, uris, vcal_header};
use crate::application::adapters::webdav_adapter::QualifiedName;
use crate::application::dtos::calendar_dto::CalendarDto;
use crate::application::dtos::user_dto::CurrentCaller;
use crate::application::ports::calendar_ports::CalendarUseCase;
use crate::application::ports::scope_ports::{Access, Scope, ScopeSet};
use crate::common::di::AppState;
use crate::domain::entities::user::CallerKind;
use crate::inplace::event_privacy;
use crate::inplace::oauth2::random_alnum;
use crate::interfaces::errors::AppError;

const PREFIX: &str = "/remote.php/dav/public-calendars/";

/// As long as Nextcloud's.
const TOKEN: usize = 16;

const PRIVILEGES: Privileges = &[
    (DAV, "read"),
    (DAV, "read-acl"),
    (DAV, "read-current-user-privilege-set"),
    (CALDAV, "read-free-busy"),
];

/// What Nextcloud answers a browser that opens a DAV address.
const FOR_CLIENTS: &str = "This is the WebDAV interface. It can only be accessed by WebDAV \
                           clients such as the Nextcloud desktop sync client.";

// ───────────────────────────── the links ───────────────────────────

/// The tokens of those of `ids` that are published.
pub async fn tokens(pool: &PgPool, ids: &[Uuid]) -> Result<HashMap<Uuid, String>, sqlx::Error> {
    sqlx::query_as::<_, (Uuid, String)>(
        "SELECT calendar_id, token FROM inplace.nc_public_calendars WHERE calendar_id = ANY($1)",
    )
    .bind(ids)
    .fetch_all(pool)
    .await
    .map(|rows| rows.into_iter().collect())
}

/// Publish `calendar` under `token`. For the importer, which asks nobody and
/// keeps the token people have; [`publish`] is for everyone else.
pub async fn store(pool: &PgPool, calendar: Uuid, token: &str) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO inplace.nc_public_calendars (calendar_id, token) VALUES ($1, $2)
         ON CONFLICT (calendar_id) DO UPDATE SET token = EXCLUDED.token",
    )
    .bind(calendar)
    .bind(token)
    .execute(pool)
    .await?;
    Ok(())
}

/// Publish a calendar its owner asks to; one that is published keeps its
/// address.
pub async fn publish(pool: &PgPool, caller: Uuid, calendar: Uuid) -> Result<String, sqlx::Error> {
    let token = sqlx::query_scalar(
        "INSERT INTO inplace.nc_public_calendars (calendar_id, token) VALUES ($1, $2)
         ON CONFLICT (calendar_id) DO UPDATE SET token = inplace.nc_public_calendars.token
         RETURNING token",
    )
    .bind(calendar)
    .bind(random_alnum(TOKEN))
    .fetch_one(pool)
    .await?;
    noted("calendar.published", caller, calendar);
    Ok(token)
}

pub async fn unpublish(pool: &PgPool, caller: Uuid, calendar: Uuid) -> Result<(), sqlx::Error> {
    sqlx::query("DELETE FROM inplace.nc_public_calendars WHERE calendar_id = $1")
        .bind(calendar)
        .execute(pool)
        .await?;
    noted("calendar.unpublished", caller, calendar);
    Ok(())
}

fn noted(event: &'static str, caller: Uuid, calendar: Uuid) {
    tracing::info!(
        target: "audit",
        event,
        caller_id = %caller,
        resource_type = "calendar",
        resource_id = %calendar,
        "📅 public link of a calendar",
    );
}

/// The address to subscribe to, as `cs:publish-url` has it.
pub fn url(state: &AppState, token: &str) -> String {
    format!("{}{PREFIX}{token}", state.core.config.base_url())
}

/// `POST` on a calendar its caller owns.
pub async fn post(pool: &PgPool, caller: Uuid, id: Uuid, may: bool, req: Request) -> Response {
    let Ok(body) = axum::body::to_bytes(req.into_body(), 64 * 1024).await else {
        return super::status(StatusCode::PAYLOAD_TOO_LARGE);
    };
    let publishes = xml::mentions(&body, CS, "publish-calendar");
    if !publishes && !xml::mentions(&body, CS, "unpublish-calendar") {
        return super::status(StatusCode::NOT_IMPLEMENTED);
    }
    if !may {
        tracing::info!(
            target: "audit",
            event = "calendar.publish_rejected",
            reason = "not_the_owner",
            caller_id = %caller,
            resource_type = "calendar",
            resource_id = %id,
            "👮🏻‍♂️ only its owner publishes a calendar",
        );
        return super::status(StatusCode::NOT_FOUND);
    }
    let done = if publishes {
        publish(pool, caller, id)
            .await
            .map(|_| StatusCode::ACCEPTED)
    } else {
        unpublish(pool, caller, id).await.map(|()| StatusCode::OK)
    };
    match done {
        Ok(code) => super::status(code),
        Err(e) => super::webcal::failed("publishing a calendar", &e),
    }
}

// ───────────────────────────── a visitor ───────────────────────────

/// A published calendar and whose it is.
pub(super) struct Published {
    token: String,
    id: Uuid,
    owner: Arc<CurrentCaller>,
    owner_uid: String,
    pub(super) calendar: CalendarDto,
}

fn unknown() -> AppError {
    AppError::not_found("Calendar not found")
}

/// The calendar behind `token`, unless its owner may no longer sign in.
pub(super) async fn open(state: &Arc<AppState>, token: &str) -> Result<Published, AppError> {
    let pool = state.db_pool.as_deref().ok_or_else(unknown)?;
    let found: Option<(Uuid, Uuid, String, Option<String>)> = sqlx::query_as(
        "SELECT c.id, u.id, u.username, n.nc_uid
           FROM inplace.nc_public_calendars p
           JOIN caldav.calendars c ON c.id = p.calendar_id
           JOIN auth.users u ON u.id = c.owner_id
           LEFT JOIN inplace.nc_uids n ON n.user_id = u.id AND LOWER(n.nc_uid) = u.username
          WHERE p.token = $1",
    )
    .bind(token)
    .fetch_optional(pool)
    .await
    .map_err(|e| AppError::internal_error(format!("public calendar: {e}")))?;
    let (id, owner, username, nc_uid) = found.ok_or_else(unknown)?;
    let auth = state.auth_service.as_ref().ok_or_else(unknown)?;
    let flags = auth
        .auth_application_service
        .get_user_flags(owner)
        .await
        .map_err(|_| unknown())?;
    if !flags.active {
        return Err(unknown());
    }
    let service = state.calendar_use_case.as_ref().ok_or_else(unknown)?;
    let calendar = service.get_calendar(&id.to_string(), owner).await?;
    Ok(Published {
        token: token.to_owned(),
        id,
        owner_uid: nc_uid.unwrap_or_else(|| username.clone()),
        owner: Arc::new(CurrentCaller {
            id: owner,
            username: username.into(),
            email: "".into(),
            kind: CallerKind::from_flags(&flags),
            dpop_jkt: None,
            token: Default::default(),
            scopes: ScopeSet::empty().with(Scope::Calendar, Access::ReadOnly),
        }),
        calendar,
    })
}

impl Published {
    fn href(&self) -> String {
        format!("{}{PREFIX}{}/", super::base(), super::seg(&self.token))
    }

    /// Nextcloud names it with its owner's user id.
    pub(super) fn title(&self) -> String {
        format!("{} ({})", self.calendar.name, self.owner_uid)
    }

    pub(super) fn owner(&self) -> Uuid {
        self.owner.id
    }
}

/// `/remote.php/dav/public-calendars/<token>[/<object>]`.
pub async fn handle(State(state): State<Arc<AppState>>, req: Request) -> Response {
    serve(&state, req)
        .await
        .unwrap_or_else(|e| e.into_response())
}

async fn serve(state: &Arc<AppState>, req: Request) -> Result<Response, AppError> {
    if req.method() == Method::OPTIONS {
        return Ok(super::options_response(
            "OPTIONS, GET, HEAD, PROPFIND, REPORT",
            "1, 3, access-control, calendar-access",
        ));
    }
    let segs = collection::segments_after(&req, PREFIX).ok_or_else(unknown)?;
    let (token, object) = match segs.as_slice() {
        [token] => (token, None),
        [token, object] => (token, Some(object)),
        _ => return Err(unknown()),
    };
    let it = open(state, token).await?;
    let pool = state.db_pool.as_deref().ok_or_else(unknown)?;
    match (req.method().as_str(), object) {
        ("GET" | "HEAD", None) if exports(req.uri()) => {
            let of = Export {
                collection: it.id,
                caller: Arc::clone(&it.owner),
                uri: &it.token,
                title: &it.title(),
                color: it.calendar.color.as_deref(),
            };
            Ok(event_privacy::for_visitor(of.answer(state)).await)
        }
        ("GET" | "HEAD", None) => Ok(for_clients()),
        ("PROPFIND", None) => {
            let depth = super::depth(&req);
            let (parts, body) = req.into_parts();
            let bytes = axum::body::to_bytes(body, 1024 * 1024)
                .await
                .map_err(|_| AppError::bad_request("invalid PROPFIND body"))?;
            let again = Request::from_parts(parts.clone(), bytes.clone().into());
            let props = super::read_propfind(again)
                .await
                .map_err(|_| AppError::bad_request("invalid PROPFIND body"))?;
            let own = it
                .described(state, pool, &calendars::requested(props))
                .await?;
            if depth == 0 {
                return Ok(super::multistatus_response(xml::multistatus(&[own])));
            }
            // Its entries are upstream's; what it says of the calendar is
            // meant for the owner.
            let r = it
                .forward(state, pool, Request::from_parts(parts, bytes.into()), "")
                .await;
            Ok(delegate::map_xml_body(r, |all| instead_of_first(all, &own.to_xml())).await)
        }
        ("REPORT", None) => Ok(it.forward(state, pool, req, "").await),
        ("GET" | "HEAD" | "PROPFIND", Some(name)) => Ok(it.forward(state, pool, req, name).await),
        _ => Err(unknown()),
    }
}

impl Published {
    /// Let upstream answer, and read that to its end as a visitor.
    async fn forward(
        &self,
        state: &Arc<AppState>,
        pool: &PgPool,
        mut req: Request,
        object: &str,
    ) -> Response {
        req.extensions_mut().insert(Arc::clone(&self.owner));
        let href = self.href();
        event_privacy::for_visitor(async {
            let r = calendars::forward_keeping_headers(
                state,
                pool,
                req,
                self.id,
                object.to_owned(),
                &href,
            )
            .await;
            whole(r, delegate::MAX_REWRITE_BODY).await
        })
        .await
    }

    async fn described(
        &self,
        state: &Arc<AppState>,
        pool: &PgPool,
        names: &[QualifiedName],
    ) -> Result<xml::Response, AppError> {
        let failed = |e: sqlx::Error| AppError::internal_error(format!("public calendar: {e}"));
        let ids = [self.id];
        let settings = calendar_settings::of(pool, self.owner.id, &ids)
            .await
            .map_err(failed)?
            .remove(&self.id)
            .unwrap_or_default();
        let components = uris::components(pool, &ids).await.map_err(failed)?;
        let mut r = xml::Response::new(self.href());
        for n in names {
            match (n.namespace.as_str(), n.name.as_str()) {
                (DAV, "resourcetype") => {
                    r.found(n, Value::Xml("<d:collection/><cal:calendar/>".into()))
                }
                (DAV, "displayname") => r.found(n, Value::Text(self.title())),
                (DAV, "owner") => r.found(n, Value::href(&super::principal_href(&self.owner_uid))),
                (OC, "owner-principal") => {
                    r.found(n, Value::Text(owner_principal(&self.owner_uid)))
                }
                (OC, "read-only") => r.found(n, Value::Text("1".into())),
                (OC, "invite") | (CS, "allowed-sharing-modes") => r.found(n, Value::Empty),
                (CS, "publish-url") => r.found(n, publish_url(state, &self.token)),
                (DAV, "current-user-privilege-set") => {
                    r.found(n, collection::privilege_set(PRIVILEGES))
                }
                (ICAL, "calendar-color") => match &self.calendar.color {
                    Some(c) => r.found(n, Value::Text(c.clone())),
                    None => r.missing(n),
                },
                (CALDAV, "calendar-description") => match &self.calendar.description {
                    Some(d) if !d.is_empty() => r.found(n, Value::Text(d.clone())),
                    _ => r.missing(n),
                },
                (CALDAV, "supported-calendar-component-set") => r.found(
                    n,
                    calendars::component_set(components.get(&self.id).map(String::as_str)),
                ),
                (CS, "getctag") | (DAV, "sync-token") => {
                    match calendars::sync_token(state, self.id, self.owner.id).await {
                        Some(t) => r.found(n, Value::Text(t)),
                        None => r.missing(n),
                    }
                }
                _ => {
                    if !settings.answer(&mut r, n) {
                        r.missing(n);
                    }
                }
            }
        }
        Ok(r)
    }
}

pub fn publish_url(state: &AppState, token: &str) -> Value {
    Value::href(&url(state, token))
}

/// `all` with `own` in place of its first response.
fn instead_of_first(all: &str, own: &str) -> String {
    let Some(at) = vcal_header::find_response_start(all) else {
        return all.to_owned();
    };
    let end = vcal_header::find_response_end(&all[at..]).map_or(all.len(), |e| at + e);
    format!("{}{own}{}", &all[..at], &all[end..])
}

/// Read a body to its end: upstream makes it while it is sent.
async fn whole(r: Response, most: usize) -> Response {
    let (parts, body) = r.into_parts();
    match axum::body::to_bytes(body, most).await {
        Ok(bytes) => Response::from_parts(parts, bytes.into()),
        Err(_) => super::status(StatusCode::INTERNAL_SERVER_ERROR),
    }
}

pub fn for_clients() -> Response {
    let mut r = FOR_CLIENTS.into_response();
    r.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/html; charset=UTF-8"),
    );
    r
}

// ───────────────────────────── ?export ─────────────────────────────

/// Whether a `GET` asks for a calendar as one file.
pub fn exports(uri: &Uri) -> bool {
    uri.query().is_some_and(|q| {
        url::form_urlencoded::parse(q.as_bytes()).any(|(name, _)| name == "export")
    })
}

/// A calendar as one file.
pub struct Export<'a> {
    pub collection: Uuid,
    /// As whom to read it.
    pub caller: Arc<CurrentCaller>,
    /// Its last name in the address, which the file gets.
    pub uri: &'a str,
    pub title: &'a str,
    pub color: Option<&'a str>,
}

impl Export<'_> {
    pub async fn answer(&self, state: &Arc<AppState>) -> Response {
        let Ok(req) =
            Request::get(format!("/caldav/{}/", self.collection)).body(axum::body::Body::empty())
        else {
            return super::status(StatusCode::INTERNAL_SERVER_ERROR);
        };
        let r = delegate::send(state, delegate::Upstream::Cal, req, Some(&self.caller)).await;
        if !r.status().is_success() {
            return r;
        }
        let Ok(bytes) = axum::body::to_bytes(r.into_body(), delegate::MAX_REWRITE_BODY).await
        else {
            return super::status(StatusCode::INTERNAL_SERVER_ERROR);
        };
        let mut out = self.head().into_bytes();
        out.extend_from_slice(entries(&bytes));
        let day = chrono::Utc::now().format("%Y-%m-%d");
        let mut r = out.into_response();
        let h = r.headers_mut();
        h.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("text/calendar;charset=UTF-8"),
        );
        let name = super::seg(self.uri);
        if let Ok(v) = HeaderValue::from_str(&format!("attachment; filename=\"{name}-{day}.ics\""))
        {
            h.insert(header::CONTENT_DISPOSITION, v);
        }
        r
    }

    /// Nextcloud's, with the hint to come back every four hours.
    fn head(&self) -> String {
        let mut out = String::from(
            "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nCALSCALE:GREGORIAN\r\n\
             PRODID:-//Enoiko//NONSGML Calendar//EN\r\n",
        );
        out.push_str(&folded(&format!("X-WR-CALNAME:{}", escaped(self.title))));
        if let Some(color) = self.color {
            out.push_str(&folded(&format!(
                "X-APPLE-CALENDAR-COLOR:{}",
                escaped(color)
            )));
        }
        out.push_str("REFRESH-INTERVAL;VALUE=DURATION:PT4H\r\nX-PUBLISHED-TTL:PT4H\r\n");
        out
    }
}

/// A file from its first component on.
fn entries(ics: &[u8]) -> &[u8] {
    let first = b"BEGIN:VCALENDAR".len();
    [&b"\nBEGIN:"[..], &b"\nEND:VCALENDAR"[..]]
        .iter()
        .filter_map(|m| {
            ics.get(first..)?
                .windows(m.len())
                .position(|w| w == *m)
                .map(|at| first + at + 1)
        })
        .min()
        .map_or(&[], |at| &ics[at..])
}

/// RFC 5545 §3.3.11.
fn escaped(text: &str) -> String {
    text.replace('\\', "\\\\")
        .replace(';', "\\;")
        .replace(',', "\\,")
        .replace("\r\n", "\\n")
        .replace(['\r', '\n'], "\\n")
}

/// RFC 5545 §3.1: no line is longer than 75 bytes.
fn folded(line: &str) -> String {
    let mut out = String::with_capacity(line.len() + 4);
    let mut used = 0;
    for c in line.chars() {
        if used + c.len_utf8() > 75 {
            out.push_str("\r\n ");
            used = 1;
        }
        out.push(c);
        used += c.len_utf8();
    }
    out.push_str("\r\n");
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_starts_with_its_first_component() {
        let of = |s: &'static str| std::str::from_utf8(entries(s.as_bytes())).unwrap();
        assert_eq!(
            of("BEGIN:VCALENDAR\r\nX:1\r\nBEGIN:VEVENT\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n"),
            "BEGIN:VEVENT\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n"
        );
        assert_eq!(
            of("BEGIN:VCALENDAR\r\nX:1\r\nEND:VCALENDAR\r\n"),
            "END:VCALENDAR\r\n"
        );
    }

    /// The owner chooses the name: it stays one property.
    #[test]
    fn a_name_is_one_property() {
        let line = folded(&format!(
            "X-WR-CALNAME:{}",
            escaped("a\r\nBEGIN:VEVENT;b, c\\")
        ));
        assert_eq!(line, "X-WR-CALNAME:a\\nBEGIN:VEVENT\\;b\\, c\\\\\r\n");
        let long = folded(&"ä".repeat(100));
        assert!(long.split("\r\n").all(|l| l.len() <= 75), "{long}");
        assert_eq!(long.replace("\r\n ", "").trim_end(), "ä".repeat(100));
    }

    #[test]
    fn the_collection_is_described_for_visitors() {
        let all = "<m><d:response><d:owner>x</d:owner></d:response><d:response>b</d:response></m>";
        assert_eq!(
            instead_of_first(all, "<own/>"),
            "<m><own/><d:response>b</d:response></m>"
        );
    }

    #[test]
    fn export_is_asked_for_by_name() {
        for (uri, yes) in [
            ("/a?export", true),
            ("/a?x=1&export=", true),
            ("/a?exports", false),
            ("/a", false),
        ] {
            assert_eq!(exports(&uri.parse().unwrap()), yes, "{uri}");
        }
    }
}
