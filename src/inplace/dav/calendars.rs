//! `/remote.php/dav/calendars/<uid>/…` — Nextcloud's calendar home.
//!
//! The home and collection PROPFINDs are rendered here, with Nextcloud's
//! collection set: the account's calendars under their Nextcloud URI, plus
//! the scheduling `inbox` / `outbox`, the calendar `trashbin` and the
//! generated `contact_birthdays`, which Enoiko does not have and which are
//! served as empty, read-only collections so the listing a client caches
//! does not change at cut-over. Everything below a real calendar is
//! forwarded to upstream's CalDAV handler (`super::delegate`).

use std::collections::HashMap;
use std::sync::Arc;

use axum::{
    extract::{Request, State},
    http::StatusCode,
    response::Response,
};
use uuid::Uuid;

use super::collection::{self, CALENDAR_RO, CALENDAR_RW, HOME, HOME_ALL, Privileges};
use super::delegate::{self, Upstream};
use super::uris::{self, Kind};
use super::xml::{self, CALDAV, CS, DAV, ICAL, Value, qn};
use crate::application::adapters::webdav_adapter::{PropFindType, QualifiedName};
use crate::application::dtos::calendar_dto::{CreateCalendarDto, UpdateCalendarDto};
use crate::application::ports::calendar_ports::{
    AccessibleCalendar, CalendarAccess, CalendarUseCase,
};
use crate::common::di::AppState;

const PREFIX: &str = "/remote.php/dav/calendars/";

/// Nextcloud's default calendar, created on first use like Nextcloud does
/// at first login. Colour is Nextcloud's default theming colour.
const DEFAULT_URI: &str = "personal";
const DEFAULT_NAME: &str = "Personal";
const DEFAULT_COLOR: &str = "#00679e";

/// Collections Nextcloud always lists and Enoiko does not have.
const INBOX: &str = "inbox";
const OUTBOX: &str = "outbox";
const TRASHBIN: &str = "trashbin";
const BIRTHDAYS: &str = "contact_birthdays";

pub async fn handle(State(state): State<Arc<AppState>>, req: Request) -> Response {
    let Some(session) = super::session(&req) else {
        return super::status(StatusCode::UNAUTHORIZED);
    };
    let Some(segs) = collection::segments_after(&req, PREFIX) else {
        return super::status(StatusCode::BAD_REQUEST);
    };
    let Some((url_user, rest)) = segs.split_first() else {
        return super::status(StatusCode::NOT_FOUND);
    };
    if !super::is_own(&session, url_user) {
        return super::status(StatusCode::NOT_FOUND);
    }
    let Some(pool) = state.db_pool.as_deref() else {
        return super::status(StatusCode::NOT_IMPLEMENTED);
    };
    let caller = session.user.id;
    let uid = super::uid(&session).to_owned();
    let home = super::calendar_home_href(&uid);

    if req.method().as_str() == "OPTIONS" {
        return super::options_response(
            "OPTIONS, GET, HEAD, DELETE, PROPFIND, PUT, PROPPATCH, COPY, MOVE, REPORT, MKCALENDAR",
            "1, 3, extended-mkcol, access-control, calendar-access, calendar-auto-schedule",
        );
    }

    let calendars = match visible_calendars(&state, pool, caller).await {
        Ok(c) => c,
        Err(r) => return r,
    };

    // ── the home itself ──────────────────────────────────────────────
    let Some((cal_uri, object)) = rest.split_first() else {
        if req.method().as_str() != "PROPFIND" {
            return super::status(StatusCode::METHOD_NOT_ALLOWED);
        }
        let depth = super::depth(&req);
        let props = match super::read_propfind(req).await {
            Ok(p) => p,
            Err(r) => return r,
        };
        let names = requested(props);
        let mut out = vec![home_response(&home, &names)];
        if depth > 0 {
            for c in &calendars.list {
                out.push(
                    calendar_response(&state, caller, &home, c, &calendars.mapped, &names).await,
                );
            }
            for name in [BIRTHDAYS, INBOX, OUTBOX, TRASHBIN] {
                out.push(synthetic_response(&home, name, &names));
            }
        }
        return super::multistatus_response(xml::multistatus(&out));
    };

    // ── the synthetic collections ───────────────────────────────────
    if [BIRTHDAYS, INBOX, OUTBOX, TRASHBIN].contains(&cal_uri.as_str()) {
        if !object.is_empty() {
            return super::status(StatusCode::NOT_FOUND);
        }
        return match req.method().as_str() {
            "PROPFIND" => {
                let props = match super::read_propfind(req).await {
                    Ok(p) => p,
                    Err(r) => return r,
                };
                let names = requested(props);
                super::multistatus_response(xml::multistatus(&[synthetic_response(
                    &home, cal_uri, &names,
                )]))
            }
            "REPORT" => super::multistatus_response(xml::multistatus(&[])),
            _ => super::status(StatusCode::FORBIDDEN),
        };
    }

    // ── a real calendar ─────────────────────────────────────────────
    let ids: Vec<Uuid> = calendars
        .list
        .iter()
        .filter_map(|c| c.calendar.id.parse().ok())
        .collect();
    let Some(id) = uris::resolve(&calendars.mapped, &ids, cal_uri) else {
        return super::status(StatusCode::NOT_FOUND);
    };
    let href = format!("{home}{}/", super::seg(cal_uri));
    if object.is_empty() && req.method().as_str() == "PROPFIND" && super::depth(&req) == 0 {
        let props = match super::read_propfind(req).await {
            Ok(p) => p,
            Err(r) => return r,
        };
        let names = requested(props);
        let Some(c) = calendars
            .list
            .iter()
            .find(|c| c.calendar.id == id.to_string())
        else {
            return super::status(StatusCode::NOT_FOUND);
        };
        let resp = calendar_response(&state, caller, &home, c, &calendars.mapped, &names).await;
        return super::multistatus_response(xml::multistatus(&[resp]));
    }
    let rest = object.join("/");
    delegate::forward(&state, Upstream::CalDav, req, id, &rest, &href).await
}

struct Calendars {
    list: Vec<AccessibleCalendar>,
    mapped: HashMap<Uuid, String>,
}

/// The caller's calendars, with Nextcloud's `personal` in place.
///
/// Upstream provisions one calendar per account (`DefaultCalendarLifecycleHook`,
/// "Personal", no colour). An account none of whose calendars has a URI yet
/// was never seen by a Nextcloud client: its oldest calendar becomes
/// `personal`, and gets Nextcloud's default colour if it has none — what a
/// fresh Nextcloud account shows. Migrated accounts arrive with every URI
/// set by the importer and are left alone. An account owning no calendar at
/// all gets one created, as Nextcloud does at login.
async fn visible_calendars(
    state: &Arc<AppState>,
    pool: &sqlx::PgPool,
    caller: Uuid,
) -> Result<Calendars, Response> {
    let service = state
        .calendar_use_case
        .as_ref()
        .ok_or_else(|| super::status(StatusCode::NOT_IMPLEMENTED))?;
    let fail = |what: &'static str| {
        move |e: &dyn std::fmt::Display| {
            tracing::warn!(target: "oxicloud::inplace", error = %e, "{what} failed");
            super::status(StatusCode::INTERNAL_SERVER_ERROR)
        }
    };
    let list = service
        .list_my_calendars(caller)
        .await
        .map_err(|e| fail("listing calendars")(&e))?;
    let mut mapped = uris::list(pool, Kind::Calendar, caller)
        .await
        .map_err(|e| fail("reading calendar URIs")(&e))?;
    if !mapped.is_empty() {
        return Ok(Calendars { list, mapped });
    }

    let owner = caller.to_string();
    let oldest = list
        .iter()
        .filter(|c| c.calendar.owner_id == owner)
        .min_by_key(|c| c.calendar.created_at);
    let id = match oldest {
        Some(c) => {
            if c.calendar.color.is_none() {
                service
                    .update_calendar(
                        &c.calendar.id,
                        UpdateCalendarDto {
                            name: None,
                            description: None,
                            color: Some(DEFAULT_COLOR.into()),
                        },
                        caller,
                    )
                    .await
                    .map_err(|e| fail("colouring the default calendar")(&e))?;
            }
            c.calendar.id.clone()
        }
        None => {
            service
                .create_calendar(
                    CreateCalendarDto {
                        name: DEFAULT_NAME.into(),
                        description: None,
                        color: Some(DEFAULT_COLOR.into()),
                    },
                    caller,
                )
                .await
                .map_err(|e| fail("creating the default calendar")(&e))?
                .id
        }
    };
    if let Ok(id) = id.parse::<Uuid>() {
        uris::insert(pool, Kind::Calendar, id, caller, DEFAULT_URI)
            .await
            .map_err(|e| fail("recording the calendar URI")(&e))?;
        mapped.insert(id, DEFAULT_URI.into());
    }
    let list = service
        .list_my_calendars(caller)
        .await
        .map_err(|e| fail("listing calendars")(&e))?;
    Ok(Calendars { list, mapped })
}

fn requested(props: PropFindType) -> Vec<QualifiedName> {
    match props {
        PropFindType::Prop(names) => names,
        PropFindType::AllProp | PropFindType::PropName => vec![
            qn(DAV, "resourcetype"),
            qn(DAV, "displayname"),
            qn(DAV, "current-user-privilege-set"),
            qn(CALDAV, "supported-calendar-component-set"),
            qn(CS, "getctag"),
            qn(DAV, "sync-token"),
            qn(ICAL, "calendar-color"),
        ],
    }
}

fn home_response(home: &str, names: &[QualifiedName]) -> xml::Response {
    let mut r = xml::Response::new(home);
    for n in names {
        match (n.namespace.as_str(), n.name.as_str()) {
            (DAV, "resourcetype") => r.found(n, Value::Xml("<d:collection/>".into())),
            (DAV, "current-user-privilege-set") => r.found(n, collection::privilege_set(HOME)),
            _ => r.missing(n),
        }
    }
    r
}

async fn calendar_response(
    state: &Arc<AppState>,
    caller: Uuid,
    home: &str,
    c: &AccessibleCalendar,
    mapped: &HashMap<Uuid, String>,
    names: &[QualifiedName],
) -> xml::Response {
    let id: Uuid = c.calendar.id.parse().unwrap_or_default();
    let uri = uris::uri_of(mapped, id);
    let mut r = xml::Response::new(format!("{home}{}/", super::seg(&uri)));
    let privileges: Privileges = match c.access {
        CalendarAccess::Read => CALENDAR_RO,
        _ => CALENDAR_RW,
    };
    let mut token: Option<Option<String>> = None;
    for n in names {
        match (n.namespace.as_str(), n.name.as_str()) {
            (DAV, "resourcetype") => {
                r.found(n, Value::Xml("<d:collection/><cal:calendar/>".into()))
            }
            (DAV, "displayname") => r.found(n, Value::Text(c.calendar.name.clone())),
            (DAV, "current-user-privilege-set") => {
                r.found(n, collection::privilege_set(privileges))
            }
            (CALDAV, "supported-calendar-component-set") => {
                // Nextcloud's `personal` holds events only; tasks go to a
                // calendar of their own. Enoiko calendars hold both.
                let comps = if uri == DEFAULT_URI {
                    "<cal:comp name=\"VEVENT\"/>"
                } else {
                    "<cal:comp name=\"VEVENT\"/><cal:comp name=\"VTODO\"/>"
                };
                r.found(n, Value::Xml(comps.into()))
            }
            (ICAL, "calendar-color") => match &c.calendar.color {
                Some(color) => r.found(n, Value::Text(color.clone())),
                None => r.missing(n),
            },
            (CALDAV, "calendar-description") => match &c.calendar.description {
                Some(d) if !d.is_empty() => r.found(n, Value::Text(d.clone())),
                _ => r.missing(n),
            },
            (CS, "getctag") | (DAV, "sync-token") => {
                if token.is_none() {
                    token = Some(sync_token(state, id, caller).await);
                }
                match token.clone().flatten() {
                    Some(t) => r.found(n, Value::Text(t)),
                    None => r.missing(n),
                }
            }
            (DAV, "owner") => r.found(
                n,
                Value::href(&home.replace("/calendars/", "/principals/users/")),
            ),
            _ => r.missing(n),
        }
    }
    r
}

/// The collection's current sync token — upstream's, so a sync-collection
/// REPORT forwarded to upstream understands it. Doubles as the ctag: both
/// change exactly when the collection does.
async fn sync_token(state: &Arc<AppState>, id: Uuid, caller: Uuid) -> Option<String> {
    let svc = state.caldav_sync_collection_service.as_ref()?;
    svc.mint_initial_token(id, caller)
        .await
        .ok()
        .map(|t| t.to_string())
}

fn synthetic_response(home: &str, name: &str, names: &[QualifiedName]) -> xml::Response {
    let mut r = xml::Response::new(format!("{home}{name}/"));
    let (rtype, privileges): (&str, Privileges) = match name {
        INBOX => ("<d:collection/><cal:schedule-inbox/>", INBOX_PRIVS),
        OUTBOX => ("<d:collection/><cal:schedule-outbox/>", OUTBOX_PRIVS),
        TRASHBIN => (
            "<d:collection/><x:trash-bin xmlns:x=\"http://nextcloud.com/ns\"/>",
            HOME_ALL,
        ),
        _ => ("<d:collection/><cal:calendar/>", CALENDAR_RO),
    };
    let birthdays = name == BIRTHDAYS;
    for n in names {
        match (n.namespace.as_str(), n.name.as_str()) {
            (DAV, "resourcetype") => r.found(n, Value::Xml(rtype.into())),
            (DAV, "current-user-privilege-set") => {
                r.found(n, collection::privilege_set(privileges))
            }
            (DAV, "displayname") if birthdays => {
                r.found(n, Value::Text("Contact birthdays".into()))
            }
            (ICAL, "calendar-color") if birthdays => r.found(n, Value::Text("#E9D859".into())),
            (CALDAV, "supported-calendar-component-set") if birthdays => {
                r.found(n, Value::Xml("<cal:comp name=\"VEVENT\"/>".into()))
            }
            // Always empty, so the token never changes.
            (DAV, "sync-token") | (CS, "getctag") if birthdays => {
                r.found(n, Value::Text("http://sabre.io/ns/sync/0".into()))
            }
            _ => r.missing(n),
        }
    }
    r
}

const INBOX_PRIVS: Privileges = &[
    (DAV, "read"),
    (DAV, "read-acl"),
    (DAV, "read-current-user-privilege-set"),
    (DAV, "unbind"),
    (DAV, "write-properties"),
    (CALDAV, "schedule-deliver"),
    (CALDAV, "schedule-deliver-invite"),
    (CALDAV, "schedule-deliver-reply"),
    (CALDAV, "schedule-query-freebusy"),
];

const OUTBOX_PRIVS: Privileges = &[
    (DAV, "read"),
    (DAV, "read-acl"),
    (DAV, "read-current-user-privilege-set"),
    (CALDAV, "schedule-post-vevent"),
    (CALDAV, "schedule-send"),
    (CALDAV, "schedule-send-freebusy"),
    (CALDAV, "schedule-send-invite"),
    (CALDAV, "schedule-send-reply"),
];
