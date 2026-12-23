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
    response::{IntoResponse, Response},
};
use uuid::Uuid;

use super::calendar_query;
use super::calendar_settings::{self, Settings};
use super::collection::{
    self, CALENDAR_RO, CALENDAR_RW, CALENDAR_SHARED_RW, HOME, HOME_ALL, Privileges,
};
use super::delegate::{self, Upstream};
use super::public_calendars;
use super::shared::{self, Shared};
use super::uris::{self, Kind};
use super::webcal;
use super::xml::{self, CALDAV, CS, DAV, ICAL, OC, Value, qn};
use crate::application::adapters::webdav_adapter::{PropFindType, QualifiedName};
use crate::application::dtos::calendar_dto::{CreateCalendarDto, UpdateCalendarDto};
use crate::application::ports::calendar_ports::{
    AccessibleCalendar, CalendarAccess, CalendarUseCase,
};
use crate::common::di::AppState;
use crate::inplace::language::{self, Name};
use crate::inplace::scheduling;
use crate::inplace::subscriptions::{self, Subscription};
use crate::interfaces::middleware::auth::CurrentCaller;

const PREFIX: &str = "/remote.php/dav/calendars/";

/// Nextcloud's default calendar, created on first use like Nextcloud does
/// at first login. Colour is Nextcloud's default theming colour.
const DEFAULT_URI: &str = "personal";
const DEFAULT_NAME: &str = Name::Personal.english();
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
            "OPTIONS, GET, HEAD, DELETE, PROPFIND, PUT, PROPPATCH, COPY, MOVE, REPORT, MKCOL, \
             MKCALENDAR, POST",
            "1, 3, extended-mkcol, access-control, calendar-access, calendar-auto-schedule, \
             nc-calendar-webcal-cache, calendarserver-subscribed",
        );
    }

    let mut calendars = match visible_calendars(&state, pool, caller).await {
        Ok(c) => c,
        Err(r) => return r,
    };
    if let Err(r) = calendars.add_shared(pool, caller).await {
        return r;
    }
    let calendars = calendars;

    let ids: Vec<Uuid> = calendars
        .list
        .iter()
        .filter_map(|c| c.calendar.id.parse().ok())
        .collect();
    let (subscribed, components, settings, published) = match tokio::try_join!(
        subscriptions::of(pool, caller),
        uris::components(pool, &ids),
        calendar_settings::of(pool, caller, &ids),
        public_calendars::tokens(pool, &ids)
    ) {
        Ok(found) => found,
        Err(e) => {
            tracing::warn!(target: "oxicloud::inplace", error = %e, "reading calendars failed");
            return super::status(StatusCode::INTERNAL_SERVER_ERROR);
        }
    };
    let cached = webcal::wants_cached(&req);
    let language = language::of(Some(pool), caller, req.headers()).await;
    let view = View {
        state: &state,
        caller,
        uid: &uid,
        home: &home,
        mapped: &calendars.mapped,
        shared: &calendars.shared,
        subscribed: &subscribed,
        components: &components,
        settings: &settings,
        published: &published,
        language,
        cached,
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
                out.push(view.collection(c, &names).await);
            }
            for name in [BIRTHDAYS, INBOX, OUTBOX, TRASHBIN] {
                out.push(synthetic_response(&uid, &home, name, language, &names));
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
                    &uid, &home, cal_uri, language, &names,
                )]))
            }
            "REPORT" => super::multistatus_response(xml::multistatus(&[])),
            "POST" if cal_uri == OUTBOX => scheduling::outbox(&state, caller, req)
                .await
                .unwrap_or_else(|e| e.into_response()),
            "MKCOL" | "MKCALENDAR" => super::status(StatusCode::METHOD_NOT_ALLOWED),
            _ => super::status(StatusCode::FORBIDDEN),
        };
    }

    // ── a real calendar ─────────────────────────────────────────────
    let creates = matches!(req.method().as_str(), "MKCOL" | "MKCALENDAR");
    let Some(id) = uris::resolve(&calendars.mapped, &ids, cal_uri) else {
        if creates && object.is_empty() {
            let internal = session.user.kind.is_internal();
            return webcal::create(&state, pool, caller, internal, cal_uri, req).await;
        }
        return super::status(StatusCode::NOT_FOUND);
    };
    if creates {
        // It is there already, or is to be below a calendar.
        return super::status(if object.is_empty() {
            StatusCode::METHOD_NOT_ALLOWED
        } else {
            StatusCode::FORBIDDEN
        });
    }
    let href = format!("{home}{}/", super::seg(cal_uri));
    let req = if object.is_empty() && req.method().as_str() == "PROPPATCH" {
        match keep_settings(pool, caller, id, req).await {
            Ok(req) => req,
            Err(r) => return r,
        }
    } else {
        req
    };
    if calendars.shared.contains_key(&id) && object.is_empty() {
        // The owner's calendar stays as it is.
        match req.method().as_str() {
            "PROPPATCH" => return shared::proppatch(pool, caller, id, &href, req).await,
            "DELETE" => return shared::delete(pool, caller, id).await,
            _ => {}
        }
    }
    let subscription = subscribed.get(&id);
    if let Some(s) = subscription {
        let method = req.method().as_str();
        if let Some(refused) = webcal::refuse(method, cached, !object.is_empty()) {
            return super::status(refused);
        }
        match method {
            "PROPPATCH" => {
                return webcal::proppatch(&state, pool, caller, id, s, &href, req).await;
            }
            // Its events are to be had from the source.
            "REPORT" if !cached => return empty_report(req).await,
            _ => {}
        }
    }
    let alone = super::depth(&req) == 0 || (subscription.is_some() && !cached);
    if object.is_empty() && req.method().as_str() == "PROPFIND" && alone {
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
        let resp = view.collection(c, &names).await;
        return super::multistatus_response(xml::multistatus(&[resp]));
    }
    if object.is_empty() && matches!(req.method().as_str(), "GET" | "HEAD" | "POST") {
        let (Some(c), Some(as_caller)) = (
            calendars
                .list
                .iter()
                .find(|c| c.calendar.id == id.to_string()),
            req.extensions().get::<Arc<CurrentCaller>>().cloned(),
        ) else {
            return super::status(StatusCode::NOT_FOUND);
        };
        if req.method().as_str() == "POST" {
            return public_calendars::post(pool, caller, id, view.may_publish(c), req).await;
        }
        if !public_calendars::exports(req.uri()) {
            return public_calendars::for_clients();
        }
        let theirs = calendars.shared.get(&id);
        return public_calendars::Export {
            collection: id,
            caller: as_caller,
            uri: cal_uri,
            title: &theirs.map_or_else(|| c.calendar.name.clone(), |s| s.name(&c.calendar.name)),
            color: theirs
                .and_then(|s| s.own_color.as_deref())
                .or(c.calendar.color.as_deref()),
        }
        .answer(&state)
        .await;
    }
    let changes = matches!(req.method().as_str(), "PUT" | "DELETE");
    let owner = calendars
        .list
        .iter()
        .find(|c| c.calendar.id == id.to_string())
        .and_then(|c| c.calendar.owner_id.parse::<Uuid>().ok());
    let rest = object.join("/");
    if let ([name], true, None, Some(owner)) = (object, changes, subscription, owner) {
        return scheduling::forward(&state, pool, req, id, owner, name.clone(), &href).await;
    }
    if object.is_empty() && req.method().as_str() == "REPORT" {
        let (req, wanted) = match calendar_query::read(&state, pool, caller, id, req).await {
            Ok(read) => read,
            Err(refused) => return super::status(refused),
        };
        let answer = forward_keeping_headers(&state, pool, req, id, rest, &href).await;
        return match wanted {
            Some(wanted) => calendar_query::only(answer, &href, &wanted).await,
            None => answer,
        };
    }
    forward_keeping_headers(&state, pool, req, id, rest, &href).await
}

/// Keep the settings in a `PROPPATCH`; its other properties are for whoever
/// gets the request next.
async fn keep_settings(
    pool: &sqlx::PgPool,
    caller: Uuid,
    id: Uuid,
    req: Request,
) -> Result<Request, Response> {
    let (parts, body) = req.into_parts();
    let body = webcal::read(Request::from_parts(parts.clone(), body)).await?;
    if let Some(updates) = xml::proppatch(&body) {
        let failed = |e| webcal::failed("saving calendar settings", &e);
        let mut s = calendar_settings::own(pool, id, caller)
            .await
            .map_err(failed)?;
        if s.apply(&updates, &body) {
            calendar_settings::save(pool, id, caller, &s)
                .await
                .map_err(failed)?;
        }
    }
    Ok(Request::from_parts(parts, body.into()))
}

/// Nextcloud finds nothing in a subscription, and does not sync it at all.
async fn empty_report(req: Request) -> Response {
    let Ok(body) = axum::body::to_bytes(req.into_body(), 1024 * 1024).await else {
        return super::status(StatusCode::PAYLOAD_TOO_LARGE);
    };
    if xml::mentions(&body, DAV, "sync-collection") {
        return super::status(StatusCode::UNSUPPORTED_MEDIA_TYPE);
    }
    super::multistatus_response(xml::multistatus(&[]))
}

/// What a listing of the caller's calendars draws on.
struct View<'a> {
    state: &'a Arc<AppState>,
    caller: Uuid,
    uid: &'a str,
    home: &'a str,
    mapped: &'a HashMap<Uuid, String>,
    shared: &'a HashMap<Uuid, Shared>,
    subscribed: &'a HashMap<Uuid, Subscription>,
    components: &'a HashMap<Uuid, String>,
    settings: &'a HashMap<Uuid, Settings>,
    /// The tokens of published calendars.
    published: &'a HashMap<Uuid, String>,
    language: &'static str,
    /// The client wants the events of subscriptions, not their source.
    cached: bool,
}

/// Journals, which Nextcloud would take, have no place here.
pub(super) fn component_set(kinds: Option<&str>) -> Value {
    Value::Xml(
        kinds
            .unwrap_or("VEVENT,VTODO")
            .split(',')
            .filter(|c| matches!(*c, "VEVENT" | "VTODO"))
            .map(|c| format!("<cal:comp name=\"{c}\"/>"))
            .collect(),
    )
}

impl View<'_> {
    /// Its own calendars, where links may be shared at all.
    fn may_publish(&self, c: &AccessibleCalendar) -> bool {
        self.state.core.config.features.enable_file_sharing
            && c.calendar.owner_id == self.caller.to_string()
            && !c
                .calendar
                .id
                .parse()
                .is_ok_and(|id| self.subscribed.contains_key(&id))
    }

    /// A calendar, or a subscription in the form this client gets it.
    async fn collection(&self, c: &AccessibleCalendar, names: &[QualifiedName]) -> xml::Response {
        let id: Uuid = c.calendar.id.parse().unwrap_or_default();
        match self.subscribed.get(&id) {
            None => self.calendar(c, false, names).await,
            Some(_) if self.cached => self.calendar(c, true, names).await,
            Some(s) => {
                let href = format!(
                    "{}{}/",
                    self.home,
                    super::seg(&uris::uri_of(self.mapped, id))
                );
                let principal = self.home.replace("/calendars/", "/principals/users/");
                let token = sync_token(self.state, id, self.caller).await;
                let own = self.settings.get(&id).cloned().unwrap_or_default();
                webcal::response(
                    href,
                    &principal,
                    &c.calendar,
                    s,
                    &own,
                    token.as_deref(),
                    names,
                )
            }
        }
    }

    async fn calendar(
        &self,
        c: &AccessibleCalendar,
        read_only: bool,
        names: &[QualifiedName],
    ) -> xml::Response {
        let Self {
            state,
            caller,
            uid,
            home,
            mapped,
            ..
        } = *self;
        let id: Uuid = c.calendar.id.parse().unwrap_or_default();
        let uri = uris::uri_of(mapped, id);
        let mut r = xml::Response::new(format!("{home}{}/", super::seg(&uri)));
        let privileges: Privileges = match c.access {
            _ if read_only => CALENDAR_RO,
            CalendarAccess::Read => CALENDAR_RO,
            _ if self.shared.contains_key(&id) => CALENDAR_SHARED_RW,
            _ => CALENDAR_RW,
        };
        let shared = self.shared.get(&id);
        let color = shared
            .and_then(|s| s.own_color.as_ref())
            .or(c.calendar.color.as_ref());
        let settings = self.settings.get(&id).cloned().unwrap_or_default();
        let mut token: Option<Option<String>> = None;
        for n in names {
            match (n.namespace.as_str(), n.name.as_str()) {
                (DAV, "resourcetype") => {
                    r.found(n, Value::Xml("<d:collection/><cal:calendar/>".into()))
                }
                (DAV, "displayname") => r.found(
                    n,
                    Value::Text(match shared {
                        Some(s) => s.name(&c.calendar.name),
                        None if uri == DEFAULT_URI => {
                            language::shown(self.language, &c.calendar.name, Name::Personal)
                        }
                        None => c.calendar.name.clone(),
                    }),
                ),
                (DAV, "current-user-privilege-set") => {
                    r.found(n, collection::privilege_set(privileges))
                }
                (CALDAV, "supported-calendar-component-set") => {
                    // Nextcloud's `personal` holds events only; tasks go to a
                    // calendar of their own. Enoiko calendars hold both.
                    let comps = match self.components.get(&id) {
                        Some(c) => Some(c.as_str()),
                        None if uri == DEFAULT_URI => Some("VEVENT"),
                        None => None,
                    };
                    r.found(n, component_set(comps))
                }
                (ICAL, "calendar-color") => match color {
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
                (CS, "publish-url") => match self.published.get(&id) {
                    Some(token) => r.found(n, public_calendars::publish_url(state, token)),
                    None => r.missing(n),
                },
                (CS, "allowed-sharing-modes") => r.found(
                    n,
                    if self.may_publish(c) {
                        Value::Xml("<cs:can-be-published/>".into())
                    } else {
                        Value::Empty
                    },
                ),
                // Of a calendar it is always said, of an address book only
                // when it is shared.
                (OC, "owner-principal") if shared.is_none() => {
                    r.found(n, Value::Text(shared::owner_principal(uid)))
                }
                _ => {
                    let writable = c.access != CalendarAccess::Read;
                    if !settings.answer(&mut r, n)
                        && !shared::sharing_prop(&mut r, n, uid, shared.map(|s| (s, writable)))
                    {
                        r.missing(n);
                    }
                }
            }
        }
        r
    }
}

/// Forward to upstream, keeping the client's `VCALENDAR` header lines
/// (`super::vcal_header`): captured on `PUT`, dropped on `DELETE` and
/// `MOVE`, put back in `GET` bodies and in multistatus `calendar-data`.
pub(in crate::inplace) async fn forward_keeping_headers(
    state: &Arc<AppState>,
    pool: &sqlx::PgPool,
    req: Request,
    id: Uuid,
    rest: String,
    href: &str,
) -> Response {
    use super::vcal_header;
    let method = req.method().as_str().to_owned();
    let object = (!rest.is_empty() && !rest.contains('/')).then(|| rest.clone());
    match (method.as_str(), &object) {
        ("PUT", Some(name)) => {
            let (parts, body) = req.into_parts();
            let Ok(bytes) = axum::body::to_bytes(body, MAX_OBJECT).await else {
                return super::status(StatusCode::PAYLOAD_TOO_LARGE);
            };
            let header = vcal_header::capture(&bytes);
            let req = Request::from_parts(parts, axum::body::Body::from(bytes));
            let resp = delegate::forward(state, Upstream::Cal, req, id, &rest, href).await;
            if resp.status().is_success() {
                vcal_header::store(pool, id, name, header.as_deref()).await;
            }
            resp
        }
        ("DELETE" | "MOVE", Some(name)) => {
            let resp = delegate::forward(state, Upstream::Cal, req, id, &rest, href).await;
            if resp.status().is_success() {
                let _ = vcal_header::forget(pool, id, name).await;
            }
            resp
        }
        ("GET", Some(name)) => {
            let resp = delegate::forward(state, Upstream::Cal, req, id, &rest, href).await;
            if !resp.status().is_success() {
                return resp;
            }
            let headers = vcal_header::load(pool, id, std::slice::from_ref(name)).await;
            let Some(header) = headers.get(name) else {
                return resp;
            };
            let (mut parts, body) = resp.into_parts();
            let Ok(bytes) = axum::body::to_bytes(body, MAX_OBJECT).await else {
                return super::status(StatusCode::INTERNAL_SERVER_ERROR);
            };
            let text = String::from_utf8_lossy(&bytes);
            let out = vcal_header::restore_body(&text, header)
                .map_or_else(|| bytes.to_vec(), String::into_bytes);
            parts.headers.remove(axum::http::header::CONTENT_LENGTH);
            Response::from_parts(parts, axum::body::Body::from(out))
        }
        ("REPORT" | "PROPFIND", _) => {
            let resp = delegate::forward(state, Upstream::Cal, req, id, &rest, href).await;
            // Two passes over one buffered body: find the names, load their
            // headers (one query), then rewrite.
            let (mut parts, body) = resp.into_parts();
            let Ok(bytes) = axum::body::to_bytes(body, delegate::MAX_REWRITE_BODY).await else {
                return super::status(StatusCode::INTERNAL_SERVER_ERROR);
            };
            let text = String::from_utf8_lossy(&bytes).into_owned();
            if !text.contains(vcal_header::UPSTREAM_HEADER) {
                return Response::from_parts(parts, axum::body::Body::from(bytes));
            }
            let wanted = vcal_header::names_in(&text, href);
            let headers = vcal_header::load(pool, id, &wanted).await;
            let out = vcal_header::restore_multistatus(&text, &headers, |h| {
                vcal_header::object_name(h, href)
            });
            parts.headers.remove(axum::http::header::CONTENT_LENGTH);
            Response::from_parts(parts, axum::body::Body::from(out))
        }
        _ => delegate::forward(state, Upstream::Cal, req, id, &rest, href).await,
    }
}

/// Largest calendar object a client PUTs or GETs through the front.
pub(in crate::inplace) const MAX_OBJECT: usize = 64 * 1024 * 1024;

struct Calendars {
    list: Vec<AccessibleCalendar>,
    mapped: HashMap<Uuid, String>,
    shared: HashMap<Uuid, Shared>,
}

impl Calendars {
    /// Address what others share with the caller, without what they left.
    async fn add_shared(&mut self, pool: &sqlx::PgPool, caller: Uuid) -> Result<(), Response> {
        let ids: Vec<Uuid> = self
            .list
            .iter()
            .filter_map(|c| c.calendar.id.parse().ok())
            .collect();
        self.shared = shared::add(pool, Kind::Calendar, caller, &ids, &mut self.mapped)
            .await
            .map_err(|e| webcal::failed("reading shared calendars", &e))?;
        self.list
            .retain(|c| !shared::has_left(&self.shared, &c.calendar.id));
        Ok(())
    }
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
        return Ok(Calendars {
            list,
            mapped,
            shared: HashMap::new(),
        });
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
    Ok(Calendars {
        list,
        mapped,
        shared: HashMap::new(),
    })
}

pub(super) fn requested(props: PropFindType) -> Vec<QualifiedName> {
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

/// The collection's current sync token — upstream's, so a sync-collection
/// REPORT forwarded to upstream understands it. Doubles as the ctag: both
/// change exactly when the collection does.
pub(super) async fn sync_token(state: &Arc<AppState>, id: Uuid, caller: Uuid) -> Option<String> {
    let svc = state.caldav_sync_collection_service.as_ref()?;
    svc.mint_initial_token(id, caller)
        .await
        .ok()
        .map(|t| t.to_string())
}

fn synthetic_response(
    uid: &str,
    home: &str,
    name: &str,
    language: &str,
    names: &[QualifiedName],
) -> xml::Response {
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
            (DAV, "displayname") if birthdays => r.found(
                n,
                Value::Text(language::name(language, Name::Birthdays).into()),
            ),
            (ICAL, "calendar-color") if birthdays => r.found(n, Value::Text("#E9D859".into())),
            (CALDAV, "supported-calendar-component-set") if birthdays => {
                r.found(n, Value::Xml("<cal:comp name=\"VEVENT\"/>".into()))
            }
            // Always empty, so the token never changes.
            (DAV, "sync-token") | (CS, "getctag") if birthdays => {
                r.found(n, Value::Text("http://sabre.io/ns/sync/0".into()))
            }
            (OC, "owner-principal") if birthdays => {
                r.found(n, Value::Text(shared::owner_principal(uid)))
            }
            _ if birthdays && Settings::default().answer(&mut r, n) => {}
            _ if birthdays && shared::sharing_prop(&mut r, n, uid, None) => {}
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
