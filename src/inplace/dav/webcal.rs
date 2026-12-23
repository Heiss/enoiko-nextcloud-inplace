//! Creating calendars, and subscribed web calendars, below the calendar home.
//!
//! Nextcloud shows a subscription in one of two ways. To most clients it is a
//! `cs:subscribed` collection that names its source, which the client then
//! fetches itself. A client that asks for the cached copy, with the header
//! `X-NC-CalDAV-Webcal-Caching: On` or by its name, gets a read-only calendar
//! with the events (`crate::inplace::subscriptions` keeps them). All answers
//! were measured on Nextcloud 35.0.4.

use std::sync::Arc;

use axum::{
    extract::Request,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use chrono::Utc;
use sqlx::PgPool;
use uuid::Uuid;

use super::calendar_settings::Settings;
use super::collection::{self, HOME_ALL};
use super::uris::{self, Kind};
use super::xml::{self, CALDAV, CS, DAV, ICAL, PropUpdate, Value};
use crate::application::adapters::webdav_adapter::QualifiedName;
use crate::application::dtos::calendar_dto::{CalendarDto, CreateCalendarDto, UpdateCalendarDto};
use crate::application::ports::calendar_ports::CalendarUseCase;
use crate::common::di::AppState;
use crate::inplace::subscriptions::{self, Subscription};

const MAX_BODY: usize = 1024 * 1024;

/// Whether the client wants the events rather than the source.
pub fn wants_cached(req: &Request) -> bool {
    let header = |name: &str| {
        req.headers()
            .get(name)
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default()
            .to_owned()
    };
    let agent = header("user-agent");
    header("x-nc-caldav-webcal-caching").eq_ignore_ascii_case("on")
        || agent.contains("Evolution/")
        || agent.contains("KIO/")
}

pub(super) async fn read(req: Request) -> Result<Vec<u8>, Response> {
    axum::body::to_bytes(req.into_body(), MAX_BODY)
        .await
        .map(|b| b.to_vec())
        .map_err(|_| super::status(StatusCode::PAYLOAD_TOO_LARGE))
}

pub(super) fn failed(what: &str, e: &dyn std::fmt::Display) -> Response {
    tracing::warn!(target: "oxicloud::inplace", error = %e, "{what} failed");
    super::status(StatusCode::INTERNAL_SERVER_ERROR)
}

/// The value a request sets a property to.
fn value<'a>(updates: &'a [PropUpdate], ns: &str, name: &str) -> Option<&'a str> {
    updates
        .iter()
        .find(|(n, _)| n.namespace == ns && n.name == name)
        .and_then(|(_, v)| v.as_deref())
}

pub(super) fn text(updates: &[PropUpdate], ns: &str, name: &str) -> Option<String> {
    value(updates, ns, name)
        .filter(|v| !v.is_empty())
        .map(str::to_owned)
}

/// `MKCALENDAR` and extended `MKCOL` on a name that is free.
pub async fn create(
    state: &Arc<AppState>,
    pool: &PgPool,
    caller: Uuid,
    internal: bool,
    uri: &str,
    req: Request,
) -> Response {
    if !internal {
        // Upstream gates its own CalDAV routes the same way; this is another
        // door to the same service method.
        tracing::info!(
            target: "audit",
            event = "calendar.create_rejected",
            reason = "external_caller",
            caller_id = %caller,
            "👮🏻‍♂️ an external account may not create calendars"
        );
        return super::status(StatusCode::FORBIDDEN);
    }
    let extended = super::is(&req, "MKCOL");
    let is_xml = req
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|t| t.contains("xml"));
    let body = match read(req).await {
        Ok(b) => b,
        Err(r) => return r,
    };
    if extended && !body.is_empty() && !is_xml {
        return super::status(StatusCode::UNSUPPORTED_MEDIA_TYPE);
    }
    let updates = if body.is_empty() {
        Vec::new()
    } else {
        match xml::proppatch(&body) {
            Some(u) => u,
            None => return super::status(StatusCode::BAD_REQUEST),
        }
    };
    let subscribed = xml::mentions(&body, CS, "subscribed");
    if extended && !subscribed && !xml::mentions(&body, CALDAV, "calendar") {
        // The home holds calendars and subscriptions, not plain folders.
        return super::status(StatusCode::FORBIDDEN);
    }
    let source = text(&updates, CS, "source");
    if subscribed && source.is_none() {
        return super::status(StatusCode::FORBIDDEN);
    }

    let Some(service) = state.calendar_use_case.as_ref() else {
        return super::status(StatusCode::NOT_IMPLEMENTED);
    };
    let created = service
        .create_calendar(
            CreateCalendarDto {
                name: text(&updates, DAV, "displayname").unwrap_or_else(|| uri.to_owned()),
                description: text(&updates, CALDAV, "calendar-description"),
                color: text(&updates, ICAL, "calendar-color"),
            },
            caller,
        )
        .await;
    let id: Uuid = match created {
        Ok(c) => match c.id.parse() {
            Ok(id) => id,
            Err(e) => return failed("creating a calendar", &e),
        },
        Err(e) => return crate::interfaces::errors::AppError::from(e).into_response(),
    };
    match uris::insert(pool, Kind::Calendar, id, caller, uri).await {
        Ok(true) => {}
        Ok(false) => {
            // The same request twice at once, and the other one was first.
            if let Err(e) = service.delete_calendar(&id.to_string(), caller).await {
                return failed("removing a calendar created twice", &e);
            }
            return super::status(StatusCode::METHOD_NOT_ALLOWED);
        }
        Err(e) => return failed("recording the calendar URI", &e),
    }
    let components = xml::elements(&body, CALDAV, "comp");
    let components: Vec<&str> = components.iter().flatten().map(String::as_str).collect();
    if !components.is_empty()
        && let Err(e) = uris::set_components(pool, id, &components.join(",")).await
    {
        return failed("recording what a calendar is for", &e);
    }
    if let (true, Some(source)) = (subscribed, source) {
        let mut s = Subscription {
            source,
            ..Default::default()
        };
        apply(&mut s, &updates);
        // On creation Nextcloud looks at which of these are there, not at
        // what they say; `0` counts only in a later PROPPATCH.
        for strip in [
            &mut s.strip_todos,
            &mut s.strip_alarms,
            &mut s.strip_attachments,
        ] {
            *strip = strip.map(|_| true);
        }
        if let Err(e) = subscriptions::save(pool, id, &s).await {
            return failed("saving a calendar subscription", &e);
        }
        refresh_soon(state, id);
    }
    super::status(StatusCode::CREATED)
}

/// Fetch the feed now rather than at the next round, without keeping the
/// client waiting for somebody else's server.
fn refresh_soon(state: &Arc<AppState>, id: Uuid) {
    let state = state.clone();
    tokio::spawn(async move {
        if let Some(pool) = state.db_pool.as_deref() {
            subscriptions::refresh(&state, pool, id).await;
        }
    });
}

/// Take over the subscription's own properties. `true` when one was there.
fn apply(s: &mut Subscription, updates: &[PropUpdate]) -> bool {
    let mut touched = false;
    for (n, v) in updates {
        let v = v.as_deref();
        match (n.namespace.as_str(), n.name.as_str()) {
            (CS, "source") => match v.filter(|v| !v.is_empty()) {
                Some(v) => s.source = v.to_owned(),
                None => continue,
            },
            (ICAL, "refreshrate") => {
                s.refresh_rate = v.filter(|v| !v.is_empty()).map(str::to_owned);
            }
            (ICAL, "calendar-order") => {
                s.calendar_order = v.and_then(|v| v.parse().ok()).unwrap_or(0);
            }
            (CS, "subscribed-strip-todos") => s.strip_todos = subscriptions::flag(v),
            (CS, "subscribed-strip-alarms") => s.strip_alarms = subscriptions::flag(v),
            (CS, "subscribed-strip-attachments") => s.strip_attachments = subscriptions::flag(v),
            _ => continue,
        }
        touched = true;
    }
    touched
}

/// `PROPPATCH` on a subscription.
pub async fn proppatch(
    state: &Arc<AppState>,
    pool: &PgPool,
    caller: Uuid,
    id: Uuid,
    s: &Subscription,
    href: &str,
    req: Request,
) -> Response {
    let body = match read(req).await {
        Ok(b) => b,
        Err(r) => return r,
    };
    let Some(updates) = xml::proppatch(&body) else {
        return super::status(StatusCode::BAD_REQUEST);
    };
    let change = UpdateCalendarDto {
        name: text(&updates, DAV, "displayname"),
        description: value(&updates, CALDAV, "calendar-description").map(str::to_owned),
        color: text(&updates, ICAL, "calendar-color"),
    };
    if (change.name.is_some() || change.description.is_some() || change.color.is_some())
        && let Some(service) = state.calendar_use_case.as_ref()
        && let Err(e) = service
            .update_calendar(&id.to_string(), change, caller)
            .await
    {
        return crate::interfaces::errors::AppError::from(e).into_response();
    }
    let mut s = s.clone();
    if apply(&mut s, &updates) {
        if let Err(e) = subscriptions::save(pool, id, &s).await {
            return failed("saving a calendar subscription", &e);
        }
        refresh_soon(state, id);
    }
    let mut r = xml::Response::new(href);
    for (n, _) in &updates {
        r.found(n, Value::Empty);
    }
    super::multistatus_response(xml::multistatus(&[r]))
}

/// What a request below a subscription gets; `None` hands it on to the
/// calendar that holds the events.
pub fn refuse(method: &str, cached: bool, object: bool) -> Option<StatusCode> {
    match (method, object) {
        ("PUT" | "MKCOL" | "MKCALENDAR" | "COPY" | "MOVE" | "PATCH", true) => {
            Some(StatusCode::FORBIDDEN)
        }
        ("DELETE", true) if cached => Some(StatusCode::FORBIDDEN),
        (_, true) if !cached => Some(StatusCode::NOT_FOUND),
        _ => None,
    }
}

/// The collection as a client that fetches the source itself sees it.
pub fn response(
    href: String,
    principal: &str,
    c: &CalendarDto,
    s: &Subscription,
    own: &Settings,
    token: Option<&str>,
    names: &[QualifiedName],
) -> xml::Response {
    let mut r = xml::Response::new(href);
    for n in names {
        match (n.namespace.as_str(), n.name.as_str()) {
            (DAV, "resourcetype") => {
                r.found(n, Value::Xml("<d:collection/><cs:subscribed/>".into()));
            }
            (DAV, "displayname") => r.found(n, Value::Text(c.name.clone())),
            (CS, "source") => r.found(n, Value::href(&s.source)),
            (CS, "getctag") => match token {
                Some(t) => r.found(n, Value::Text(t.to_owned())),
                None => r.missing(n),
            },
            (ICAL, "calendar-color") => match &c.color {
                Some(color) => r.found(n, Value::Text(color.clone())),
                None => r.found(n, Value::Empty),
            },
            (ICAL, "calendar-order") => r.found(n, Value::Text(s.calendar_order.to_string())),
            (ICAL, "refreshrate") => match &s.refresh_rate {
                Some(rate) => r.found(n, Value::Text(rate.clone())),
                None => r.found(n, Value::Empty),
            },
            // Nextcloud answers these empty whatever they are set to.
            (
                CS,
                "subscribed-strip-todos"
                | "subscribed-strip-alarms"
                | "subscribed-strip-attachments",
            ) => r.found(n, Value::Empty),
            (DAV, "current-user-privilege-set") => r.found(n, collection::privilege_set(HOME_ALL)),
            (CALDAV, "supported-calendar-component-set") => r.found(
                n,
                Value::Xml("<cal:comp name=\"VTODO\"/><cal:comp name=\"VEVENT\"/>".into()),
            ),
            (DAV, "owner") => r.found(n, Value::href(principal)),
            (DAV, "getlastmodified") => r.found(
                n,
                Value::Text(
                    s.modified_at
                        .with_timezone(&Utc)
                        .format("%a, %d %b %Y %H:%M:%S GMT")
                        .to_string(),
                ),
            ),
            _ if own.answer(&mut r, n) => {}
            _ => r.missing(n),
        }
    }
    r
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(name: &str, value: &str) -> Request {
        Request::builder()
            .header(name, value)
            .body(axum::body::Body::empty())
            .unwrap()
    }

    // Measured on the reference, name by name.
    #[test]
    fn who_gets_the_cached_calendar() {
        assert!(wants_cached(&request("X-NC-CalDAV-Webcal-Caching", "On")));
        assert!(wants_cached(&request("User-Agent", "Evolution/3.52.0")));
        assert!(wants_cached(&request(
            "User-Agent",
            "Mozilla/5.0 (X11; Linux x86_64) KIO/6.0"
        )));
        for ua in [
            "DAVx5/4.4.5-ose (dav4jvm; okhttp/4.12.0) Android/14",
            "Mozilla/5.0 (X11; Linux x86_64; rv:128.0) Gecko/20100101 Thunderbird/128.0",
            "iOS/17.5 (21F79) remindd/1.0",
        ] {
            assert!(!wants_cached(&request("User-Agent", ua)), "{ua}");
        }
    }

    #[test]
    fn a_mkcol_body_becomes_a_subscription() {
        let body = br#"<d:mkcol xmlns:d="DAV:" xmlns:cs="http://calendarserver.org/ns/"
            xmlns:a="http://apple.com/ns/ical/"><d:set><d:prop>
            <d:resourcetype><d:collection/><cs:subscribed/></d:resourcetype>
            <a:refreshrate>PT4H</a:refreshrate><cs:subscribed-strip-alarms/>
            <cs:subscribed-strip-todos>0</cs:subscribed-strip-todos>
            <cs:source><d:href>https://a.example/b?c=1&amp;d=2</d:href></cs:source>
            </d:prop></d:set></d:mkcol>"#;
        assert!(xml::mentions(body, CS, "subscribed"));
        assert!(!xml::mentions(
            b"<d:mkcol xmlns:d='DAV:'/>",
            CS,
            "subscribed"
        ));
        let mut s = Subscription::default();
        assert!(apply(&mut s, &xml::proppatch(body).unwrap()));
        assert_eq!(s.source, "https://a.example/b?c=1&d=2");
        assert_eq!(s.refresh_rate.as_deref(), Some("PT4H"));
        assert_eq!((s.strip_todos, s.strip_alarms), (Some(false), Some(true)));
        assert_eq!(s.strip_attachments, None);
    }

    #[test]
    fn subscriptions_are_read_only() {
        for cached in [true, false] {
            assert_eq!(refuse("PUT", cached, true), Some(StatusCode::FORBIDDEN));
            assert!(refuse("DELETE", cached, true).is_some());
            assert_eq!(refuse("DELETE", cached, false), None, "unsubscribe");
        }
        assert_eq!(refuse("GET", true, true), None);
        assert_eq!(refuse("GET", false, true), Some(StatusCode::NOT_FOUND));
    }
}
