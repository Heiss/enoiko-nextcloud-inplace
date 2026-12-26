//! `/remote.php/dav/` and `/remote.php/dav/principals/users/<uid>/`: the
//! discovery steps every CalDAV/CardDAV client takes first.

use std::sync::Arc;

use axum::{
    extract::{Request, State},
    http::StatusCode,
    response::Response,
};

use crate::common::di::AppState;

use super::principal_search::SABRE;
use super::xml::{self, CALDAV, CARDDAV, DAV, Value, qn};
use crate::application::adapters::webdav_adapter::{PropFindType, QualifiedName};

/// `/remote.php/dav/`: `current-user-principal` points at the principal;
/// `SEARCH` is the files search (`super::search`).
pub async fn handle_root(State(state): State<Arc<AppState>>, req: Request) -> Response {
    if req.method().as_str() == "SEARCH" {
        let Some(session) = super::session(&req) else {
            return super::status(StatusCode::UNAUTHORIZED);
        };
        return super::search::handle(state, session, req).await;
    }
    if req.method().as_str() == "REPORT" {
        return super::principal_search::handle(State(state), req).await;
    }
    if req.method().as_str() != "PROPFIND" {
        // The pre-existing probe answer, unchanged for every other method.
        let mut r = super::options_response("OPTIONS, GET, HEAD, PROPFIND, REPORT, SEARCH", "1, 3");
        if super::is(&req, "OPTIONS") || super::is(&req, "GET") || super::is(&req, "HEAD") {
            return r;
        }
        *r.status_mut() = StatusCode::METHOD_NOT_ALLOWED;
        return r;
    }
    let Some(session) = super::session(&req) else {
        return super::status(StatusCode::UNAUTHORIZED);
    };
    let uid = super::uid(&session).to_owned();
    let props = match super::read_propfind(req).await {
        Ok(p) => p,
        Err(r) => return r,
    };
    let href = format!("{}/remote.php/dav/", super::base());
    let mut resp = xml::Response::new(href);
    let principal = super::principal_href(&uid);
    for name in requested(
        props,
        &[qn(DAV, "resourcetype"), qn(DAV, "current-user-principal")],
    ) {
        match (name.namespace.as_str(), name.name.as_str()) {
            (DAV, "current-user-principal") => resp.found(&name, Value::href(&principal)),
            (DAV, "resourcetype") => resp.found(&name, Value::Xml("<d:collection/>".into())),
            (DAV, "principal-collection-set") => resp.found(&name, collections()),
            _ => resp.missing(&name),
        }
    }
    super::multistatus_response(xml::multistatus(&[resp]))
}

/// `/remote.php/dav/principals/users/<uid>/`: the home sets.
pub async fn handle_principal(State(state): State<Arc<AppState>>, req: Request) -> Response {
    match req.method().as_str() {
        "OPTIONS" => {
            return super::options_response(
                "OPTIONS, GET, HEAD, PROPFIND, REPORT",
                "1, 3, access-control, calendar-access, addressbook",
            );
        }
        "PROPFIND" => {}
        "REPORT" => return super::principal_search::handle(State(state), req).await,
        _ => return super::status(StatusCode::METHOD_NOT_ALLOWED),
    }
    let Some(session) = super::session(&req) else {
        return super::status(StatusCode::UNAUTHORIZED);
    };
    let url_user = req
        .uri()
        .path()
        .trim_end_matches('/')
        .rsplit('/')
        .next()
        .map(|s| {
            urlencoding::decode(s)
                .map(|c| c.into_owned())
                .unwrap_or_default()
        })
        .unwrap_or_default();
    // Other accounts' principals are not served: Enoiko's sharing works
    // differently, and answering 404 enumerates nothing.
    if !super::is_own(&session, &url_user) {
        return super::status(StatusCode::NOT_FOUND);
    }
    let uid = super::uid(&session).to_owned();
    let email = session.user.email.to_string();
    let props = match super::read_propfind(req).await {
        Ok(p) => p,
        Err(r) => return r,
    };
    let principal = super::principal_href(&uid);
    let mut resp = xml::Response::new(principal.clone());
    let defaults = [
        qn(DAV, "resourcetype"),
        qn(DAV, "displayname"),
        qn(CALDAV, "calendar-home-set"),
        qn(CARDDAV, "addressbook-home-set"),
    ];
    for name in requested(props, &defaults) {
        match (name.namespace.as_str(), name.name.as_str()) {
            (DAV, "resourcetype") => {
                resp.found(&name, Value::Xml("<d:collection/><d:principal/>".into()))
            }
            // Warmed by the auth middleware; the uid when there is none.
            (DAV, "displayname") => resp.found(
                &name,
                Value::Text(crate::inplace::nc_profile::display_name_for(&uid).to_string()),
            ),
            (DAV, "principal-URL") => resp.found(&name, Value::href(&principal)),
            (DAV, "principal-collection-set") => resp.found(&name, collections()),
            (CALDAV, "calendar-user-type") => resp.found(&name, Value::Text("INDIVIDUAL".into())),
            (SABRE, "email-address") if !email.is_empty() => {
                resp.found(&name, Value::Text(email.clone()))
            }
            (CALDAV, "calendar-home-set") => {
                resp.found(&name, Value::href(&super::calendar_home_href(&uid)))
            }
            (CARDDAV, "addressbook-home-set") => {
                resp.found(&name, Value::href(&super::addressbook_home_href(&uid)))
            }
            (CALDAV, "calendar-user-address-set") => {
                let mailto = format!("mailto:{email}");
                resp.found(&name, Value::hrefs([principal.as_str(), mailto.as_str()]))
            }
            _ => resp.missing(&name),
        }
    }
    super::multistatus_response(xml::multistatus(&[resp]))
}

/// Where to look for people and groups (`super::principal_search`).
fn collections() -> Value {
    let at = |kind: &str| format!("{}/remote.php/dav/principals/{kind}/", super::base());
    Value::hrefs([at("users").as_str(), at("groups").as_str()])
}

/// The props a PROPFIND asks for; `allprop` / `propname` get `defaults`.
fn requested(props: PropFindType, defaults: &[QualifiedName]) -> Vec<QualifiedName> {
    match props {
        PropFindType::Prop(names) => names,
        PropFindType::AllProp | PropFindType::PropName => defaults.to_vec(),
    }
}
