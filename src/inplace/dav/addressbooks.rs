//! `/remote.php/dav/addressbooks/users/<uid>/…` — Nextcloud's address-book
//! home. Same shape as `super::calendars`: home and collection PROPFINDs
//! here, with Nextcloud's generated books (`z-app-generated--…--recent`,
//! `z-server-generated--system`) served empty and read-only; everything
//! below a real book forwarded to upstream's CardDAV handler.

use std::collections::HashMap;
use std::sync::Arc;

use axum::{
    body::Body,
    extract::{Request, State},
    http::{StatusCode, header},
    response::Response,
};
use uuid::Uuid;

use super::collection::{self, ADDRESSBOOK_RO, HOME, HOME_ALL, Privileges};
use super::delegate::{self, Upstream};
use super::uris::{self, Kind};
use super::xml::{self, CARDDAV, CS, DAV, Value, qn};
use crate::application::adapters::webdav_adapter::{PropFindType, QualifiedName};
use crate::application::dtos::address_book_dto::{AddressBookDto, CreateAddressBookDto};
use crate::application::ports::carddav_ports::AddressBookUseCase;
use crate::common::di::AppState;

const PREFIX: &str = "/remote.php/dav/addressbooks/users/";

const DEFAULT_URI: &str = "contacts";
const DEFAULT_NAME: &str = "Contacts";

const RECENT: &str = "z-app-generated--contactsinteraction--recent";
const SYSTEM: &str = "z-server-generated--system";

const RECENT_PRIVS: Privileges = &[
    (DAV, "read"),
    (DAV, "read-acl"),
    (DAV, "read-current-user-privilege-set"),
    (DAV, "unbind"),
];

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
    let home = super::addressbook_home_href(&uid);

    if req.method().as_str() == "OPTIONS" {
        return super::options_response(
            "OPTIONS, GET, HEAD, DELETE, PROPFIND, PUT, PROPPATCH, COPY, MOVE, REPORT",
            "1, 3, extended-mkcol, access-control, addressbook",
        );
    }

    let books = match visible_books(&state, pool, caller).await {
        Ok(b) => b,
        Err(r) => return r,
    };

    let Some((book_uri, object)) = rest.split_first() else {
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
            for b in &books.list {
                out.push(book_response(&state, caller, &home, b, &books.mapped, &names).await);
            }
            for name in [RECENT, SYSTEM] {
                out.push(synthetic_response(&home, name, &names));
            }
        }
        return super::multistatus_response(xml::multistatus(&out));
    };

    if [RECENT, SYSTEM].contains(&book_uri.as_str()) {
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
                    &home, book_uri, &names,
                )]))
            }
            "REPORT" => super::multistatus_response(xml::multistatus(&[])),
            _ => super::status(StatusCode::FORBIDDEN),
        };
    }

    let ids: Vec<Uuid> = books
        .list
        .iter()
        .filter_map(|b| b.id.parse().ok())
        .collect();
    let Some(id) = uris::resolve(&books.mapped, &ids, book_uri) else {
        return super::status(StatusCode::NOT_FOUND);
    };
    let href = format!("{home}{}/", super::seg(book_uri));
    if object.is_empty() && req.method().as_str() == "PROPFIND" && super::depth(&req) == 0 {
        let props = match super::read_propfind(req).await {
            Ok(p) => p,
            Err(r) => return r,
        };
        let names = requested(props);
        let Some(b) = books.list.iter().find(|b| b.id == id.to_string()) else {
            return super::status(StatusCode::NOT_FOUND);
        };
        let resp = book_response(&state, caller, &home, b, &books.mapped, &names).await;
        return super::multistatus_response(xml::multistatus(&[resp]));
    }
    let rest = object.join("/");
    forward_with_stored_cards(&state, pool, req, id, &rest, &href).await
}

/// Largest REPORT request: a multiget naming every card of a big book.
const MAX_REPORT: usize = 32 * 1024 * 1024;

/// Forward to upstream and answer with the cards as they were written
/// (`super::vcard`).
async fn forward_with_stored_cards(
    state: &Arc<AppState>,
    pool: &sqlx::PgPool,
    req: Request,
    id: Uuid,
    rest: &str,
    href: &str,
) -> Response {
    use super::{vcal_header, vcard};
    let get = req.method().as_str() == "GET" && !rest.is_empty();
    let report = req.method().as_str() == "REPORT";
    if !get && !report {
        return delegate::forward(state, Upstream::Card, req, id, rest, href).await;
    }
    let (req, v4) = if get {
        let accept = req.headers().get(header::ACCEPT);
        let v4 = accept
            .and_then(|a| a.to_str().ok())
            .is_some_and(vcard::wants_v4);
        (req, v4)
    } else {
        let (parts, body) = req.into_parts();
        let Ok(bytes) = axum::body::to_bytes(body, MAX_REPORT).await else {
            return super::status(StatusCode::PAYLOAD_TOO_LARGE);
        };
        let v4 = String::from_utf8_lossy(&bytes)
            .split_once("address-data")
            .and_then(|(_, rest)| rest.split_once('>'))
            .is_some_and(|(attributes, _)| vcard::wants_v4(attributes));
        (Request::from_parts(parts, Body::from(bytes)), v4)
    };
    let resp = delegate::forward(state, Upstream::Card, req, id, rest, href).await;
    if !resp.status().is_success() {
        return resp;
    }
    let (mut parts, body) = resp.into_parts();
    let Ok(bytes) = axum::body::to_bytes(body, delegate::MAX_REWRITE_BODY).await else {
        return super::status(StatusCode::INTERNAL_SERVER_ERROR);
    };
    let out = if get {
        let uid = vcard::uid_of(rest).to_owned();
        let cards = vcard::load(pool, id, std::slice::from_ref(&uid)).await;
        cards.get(&uid).map(|c| vcard::render(c, v4))
    } else {
        let text = String::from_utf8_lossy(&bytes);
        let uids: Vec<String> = vcal_header::names_in(&text, href)
            .iter()
            .map(|n| vcard::uid_of(n).to_owned())
            .collect();
        let cards = vcard::load(pool, id, &uids).await;
        Some(vcard::restore_multistatus(&text, &cards, v4, |h| {
            vcal_header::object_name(h, href)
        }))
    };
    let Some(out) = out else {
        return Response::from_parts(parts, Body::from(bytes));
    };
    parts.headers.remove(header::CONTENT_LENGTH);
    Response::from_parts(parts, Body::from(out))
}

struct Books {
    list: Vec<AddressBookDto>,
    mapped: HashMap<Uuid, String>,
}

/// The caller's address books, with Nextcloud's `contacts` in place. Same
/// rule as the calendars (`super::calendars::visible_calendars`): an account
/// none of whose books has a URI yet gets its oldest book mapped to
/// `contacts`, or one created if it owns none.
async fn visible_books(
    state: &Arc<AppState>,
    pool: &sqlx::PgPool,
    caller: Uuid,
) -> Result<Books, Response> {
    let service = state
        .contact_use_case
        .as_ref()
        .ok_or_else(|| super::status(StatusCode::NOT_IMPLEMENTED))?;
    let fail = |what: &'static str| {
        move |e: &dyn std::fmt::Display| {
            tracing::warn!(target: "oxicloud::inplace", error = %e, "{what} failed");
            super::status(StatusCode::INTERNAL_SERVER_ERROR)
        }
    };
    let list = service
        .list_user_address_books(caller)
        .await
        .map_err(|e| fail("listing address books")(&e))?;
    let mut mapped = uris::list(pool, Kind::AddressBook, caller)
        .await
        .map_err(|e| fail("reading address-book URIs")(&e))?;
    if !mapped.is_empty() {
        return Ok(Books { list, mapped });
    }

    let owner = caller.to_string();
    let oldest = list
        .iter()
        .filter(|b| b.owner_id == owner)
        .min_by_key(|b| b.created_at);
    let id = match oldest {
        Some(b) => b.id.clone(),
        None => {
            service
                .create_address_book(CreateAddressBookDto {
                    name: DEFAULT_NAME.into(),
                    owner_id: owner.clone(),
                    description: None,
                    color: None,
                })
                .await
                .map_err(|e| fail("creating the default address book")(&e))?
                .id
        }
    };
    if let Ok(id) = id.parse::<Uuid>() {
        uris::insert(pool, Kind::AddressBook, id, caller, DEFAULT_URI)
            .await
            .map_err(|e| fail("recording the address-book URI")(&e))?;
        mapped.insert(id, DEFAULT_URI.into());
    }
    let list = service
        .list_user_address_books(caller)
        .await
        .map_err(|e| fail("listing address books")(&e))?;
    Ok(Books { list, mapped })
}

fn requested(props: PropFindType) -> Vec<QualifiedName> {
    match props {
        PropFindType::Prop(names) => names,
        PropFindType::AllProp | PropFindType::PropName => vec![
            qn(DAV, "resourcetype"),
            qn(DAV, "displayname"),
            qn(DAV, "current-user-privilege-set"),
            qn(CS, "getctag"),
            qn(DAV, "sync-token"),
        ],
    }
}

fn home_response(home: &str, names: &[QualifiedName]) -> xml::Response {
    let mut r = xml::Response::new(home);
    for n in names {
        match (n.namespace.as_str(), n.name.as_str()) {
            (DAV, "resourcetype") => r.found(n, Value::Xml("<d:collection/>".into())),
            (DAV, "current-user-privilege-set") => r.found(n, collection::privilege_set(HOME_ALL)),
            _ => r.missing(n),
        }
    }
    r
}

async fn book_response(
    state: &Arc<AppState>,
    caller: Uuid,
    home: &str,
    b: &AddressBookDto,
    mapped: &HashMap<Uuid, String>,
    names: &[QualifiedName],
) -> xml::Response {
    let id: Uuid = b.id.parse().unwrap_or_default();
    let uri = uris::uri_of(mapped, id);
    let mut r = xml::Response::new(format!("{home}{}/", super::seg(&uri)));
    // The book listing carries no access level; a book someone else owns
    // reached this caller through a share, which may be read-only.
    let privileges: Privileges = if b.owner_id == caller.to_string() {
        HOME
    } else {
        ADDRESSBOOK_RO
    };
    let mut token: Option<Option<String>> = None;
    for n in names {
        match (n.namespace.as_str(), n.name.as_str()) {
            (DAV, "resourcetype") => {
                r.found(n, Value::Xml("<d:collection/><card:addressbook/>".into()))
            }
            (DAV, "displayname") => r.found(n, Value::Text(b.name.clone())),
            (DAV, "current-user-privilege-set") => {
                r.found(n, collection::privilege_set(privileges))
            }
            (CARDDAV, "addressbook-description") => match &b.description {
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
            _ => r.missing(n),
        }
    }
    r
}

async fn sync_token(state: &Arc<AppState>, id: Uuid, caller: Uuid) -> Option<String> {
    let svc = state.carddav_sync_collection_service.as_ref()?;
    svc.mint_initial_token(id, caller)
        .await
        .ok()
        .map(|t| t.to_string())
}

fn synthetic_response(home: &str, name: &str, names: &[QualifiedName]) -> xml::Response {
    let mut r = xml::Response::new(format!("{home}{name}/"));
    let system = name == SYSTEM;
    let privileges = if system { ADDRESSBOOK_RO } else { RECENT_PRIVS };
    for n in names {
        match (n.namespace.as_str(), n.name.as_str()) {
            (DAV, "resourcetype") => {
                r.found(n, Value::Xml("<d:collection/><card:addressbook/>".into()))
            }
            (DAV, "current-user-privilege-set") => {
                r.found(n, collection::privilege_set(privileges))
            }
            (DAV, "displayname") => r.found(
                n,
                Value::Text(
                    if system {
                        "Accounts"
                    } else {
                        "Recently contacted"
                    }
                    .into(),
                ),
            ),
            (CARDDAV, "addressbook-description") if system => r.found(
                n,
                Value::Text("System address book which holds all accounts".into()),
            ),
            // Always empty, so the token never changes.
            (CS, "getctag") => r.found(n, Value::Text("0".into())),
            (DAV, "sync-token") if system => {
                r.found(n, Value::Text("http://sabre.io/ns/sync/0".into()))
            }
            _ => r.missing(n),
        }
    }
    r
}
