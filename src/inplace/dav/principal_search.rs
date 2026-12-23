//! `DAV:principal-property-search` (RFC 3744 §9.4): calendar programs look
//! for people and groups with it while a name is typed.
//!
//! As measured on the reference: people are found by a part of the name they
//! show, whatever its case, or by their whole address; groups by a part of
//! their name; nothing else can be searched for. It finds whom the share
//! sheet's search finds (`super::super::sharees`), and the caller as well.

use std::sync::Arc;

use axum::extract::{Request, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};

use super::search::{Node, parse};
use super::xml::{self, CALDAV, DAV, Value, qn};
use crate::application::adapters::webdav_adapter::QualifiedName;
use crate::common::di::AppState;
use crate::inplace::sharees;
use crate::interfaces::errors::AppError;

pub(super) const SABRE: &str = "http://sabredav.org/ns";
const ROOT: &str = "/remote.php/dav";
/// More are of no use to somebody who types a name.
const MOST: usize = 100;

const SEARCHABLE: &str = "<?xml version=\"1.0\"?>\n\
    <d:principal-search-property-set xmlns:d=\"DAV:\" xmlns:s=\"http://sabredav.org/ns\">\
    <d:principal-search-property><d:prop><d:displayname/></d:prop>\
    <d:description xml:lang=\"en\">Display name</d:description></d:principal-search-property>\
    <d:principal-search-property><d:prop><s:email-address/></d:prop>\
    <d:description xml:lang=\"en\">Email address</d:description></d:principal-search-property>\
    </d:principal-search-property-set>";

/// A person or a group.
#[derive(Debug, PartialEq)]
struct Principal {
    href: String,
    name: String,
    /// `None`: a group.
    email: Option<String>,
}

#[derive(Debug, PartialEq)]
enum Term {
    Name(String),
    Email(String),
    /// By something nobody is found by.
    Other,
}

impl Term {
    fn fits(&self, p: &Principal) -> bool {
        match self {
            Term::Name(part) => p.name.to_lowercase().contains(&part.to_lowercase()),
            Term::Email(whole) => p
                .email
                .as_ref()
                .is_some_and(|e| e.eq_ignore_ascii_case(whole)),
            Term::Other => false,
        }
    }

    fn text(&self) -> Option<&str> {
        match self {
            Term::Name(t) | Term::Email(t) => Some(t),
            Term::Other => None,
        }
    }
}

#[derive(Debug, PartialEq)]
struct Search {
    terms: Vec<Term>,
    /// One of them is enough.
    any: bool,
    /// Wherever people and groups are, not only below the address asked.
    everywhere: bool,
    props: Vec<QualifiedName>,
}

fn read(body: &[u8]) -> Result<Option<Search>, AppError> {
    let bad = |m: &str| AppError::bad_request(m);
    let tree = parse(body).ok_or_else(|| bad("The request body is not XML"))?;
    if tree.is(DAV, "principal-search-property-set") {
        return Ok(None);
    }
    if !tree.is(DAV, "principal-property-search") {
        return Err(AppError::new(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "The report is not supported here",
            "ReportNotSupported",
        ));
    }
    let mut terms = Vec::new();
    for s in tree
        .children
        .iter()
        .filter(|c| c.is(DAV, "property-search"))
    {
        let text = s.child(DAV, "match").map(|m| m.text.trim()).unwrap_or("");
        let props = s.child(DAV, "prop").map(|p| &p.children[..]).unwrap_or(&[]);
        if text.is_empty() || props.is_empty() {
            return Err(bad(
                "The {DAV:}property-search element must contain one {DAV:}match and one {DAV:}prop element",
            ));
        }
        terms.extend(props.iter().map(|p| {
            if p.is(DAV, "displayname") {
                Term::Name(text.to_owned())
            } else if p.is(SABRE, "email-address") {
                Term::Email(text.to_owned())
            } else {
                Term::Other
            }
        }));
    }
    Ok(Some(Search {
        terms,
        any: tree.attribute("test") == Some("anyof"),
        everywhere: tree
            .child(DAV, "apply-to-principal-collection-set")
            .is_some(),
        props: tree
            .child(DAV, "prop")
            .map(|p| p.children.iter().map(Node::qualified).collect())
            .unwrap_or_default(),
    }))
}

impl Search {
    fn fits(&self, p: &Principal) -> bool {
        if self.any {
            self.terms.iter().any(|t| t.fits(p))
        } else {
            !self.terms.is_empty() && self.terms.iter().all(|t| t.fits(p))
        }
    }

    /// What to look for in the database: with `any`, each term, else the
    /// first is enough to start from.
    fn wanted(&self) -> impl Iterator<Item = &str> {
        self.terms
            .iter()
            .filter_map(Term::text)
            .take(if self.any { 10 } else { 1 })
    }
}

/// `REPORT` on the DAV root, on the caller's own principal, or on
/// `principals/users/` and `principals/groups/`.
pub async fn handle(State(state): State<Arc<AppState>>, req: Request) -> Response {
    if super::is(&req, "OPTIONS") {
        return super::options_response("OPTIONS, GET, HEAD, REPORT", "1, 3, access-control");
    }
    if req.method().as_str() != "REPORT" {
        return super::status(StatusCode::METHOD_NOT_ALLOWED);
    }
    report(&state, req)
        .await
        .unwrap_or_else(|e| e.into_response())
}

pub async fn report(state: &Arc<AppState>, req: Request) -> Result<Response, AppError> {
    if super::session(&req).is_none() {
        return Ok(super::status(StatusCode::UNAUTHORIZED));
    }
    let below = req.uri().path().trim_end_matches('/').to_owned();
    let deep = req.headers().get("depth").is_none_or(|d| d != "0");
    let body = axum::body::to_bytes(req.into_body(), 256 * 1024)
        .await
        .map_err(|_| AppError::bad_request("The request body is too large"))?;
    let Some(search) = read(&body)? else {
        let mut r = SEARCHABLE.into_response();
        r.headers_mut().insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/xml; charset=utf-8"),
        );
        return Ok(r);
    };
    if deep {
        return Err(AppError::bad_request("Depth must be 0"));
    }
    let in_users = below.ends_with(&format!("{ROOT}/principals/users"));
    let in_groups = below.ends_with(&format!("{ROOT}/principals/groups"));
    let mut found: Vec<Principal> = Vec::new();
    for text in search.wanted() {
        if search.everywhere || in_users {
            found.extend(sharees::accounts(state, text, MOST).await.into_iter().map(
                |(uid, name, email)| Principal {
                    href: super::principal_href(&uid),
                    name,
                    email: Some(email),
                },
            ));
        }
        if search.everywhere || in_groups {
            found.extend(
                sharees::group_names(state, text, MOST)
                    .await
                    .into_iter()
                    .map(|name| Principal {
                        href: group_href(&name),
                        name,
                        email: None,
                    }),
            );
        }
    }
    let mut out: Vec<xml::Response> = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for p in found.iter().filter(|p| search.fits(p)) {
        if out.len() < MOST && seen.insert(&p.href) {
            out.push(described(p, &search.props));
        }
    }
    Ok(super::multistatus_response(xml::multistatus(&out)))
}

fn group_href(name: &str) -> String {
    format!(
        "{}{ROOT}/principals/groups/{}/",
        super::base(),
        super::seg(name)
    )
}

fn described(p: &Principal, props: &[QualifiedName]) -> xml::Response {
    let mut r = xml::Response::new(p.href.clone());
    let default = [qn(DAV, "displayname")];
    for n in if props.is_empty() {
        &default[..]
    } else {
        props
    } {
        let value = match (n.namespace.as_str(), n.name.as_str()) {
            (DAV, "displayname") => Value::Text(p.name.clone()),
            (DAV, "resourcetype") => Value::Xml("<d:collection/><d:principal/>".into()),
            (DAV, "principal-URL") => Value::href(&p.href),
            (CALDAV, "calendar-user-type") => Value::Text(
                if p.email.is_some() {
                    "INDIVIDUAL"
                } else {
                    "GROUP"
                }
                .into(),
            ),
            (CALDAV, "calendar-user-address-set") => match &p.email {
                Some(e) if !e.is_empty() => {
                    let mailto = format!("mailto:{e}");
                    Value::hrefs([mailto.as_str(), p.href.as_str()])
                }
                _ => Value::href(&p.href),
            },
            (SABRE, "email-address") if p.email.as_ref().is_some_and(|e| !e.is_empty()) => {
                Value::Text(p.email.clone().unwrap_or_default())
            }
            _ => {
                r.missing(n);
                continue;
            }
        };
        r.found(n, value);
    }
    r
}

#[cfg(test)]
mod tests {
    use super::*;

    fn search(inner: &str) -> Search {
        read(
            format!(
                "<d:principal-property-search xmlns:d='DAV:' xmlns:s='http://sabredav.org/ns' \
                 {inner}</d:principal-property-search>"
            )
            .as_bytes(),
        )
        .ok()
        .flatten()
        .unwrap()
    }

    fn alice() -> Principal {
        Principal {
            href: "/a/".into(),
            name: "Alice Uppercase".into(),
            email: Some("alice@example.com".into()),
        }
    }

    /// Every case is an answer of the 35.0.4 reference.
    #[test]
    fn names_are_found_by_a_part_and_addresses_as_a_whole() {
        let one = |prop: &str, text: &str| {
            format!(
                "<d:property-search><d:prop><{prop}/></d:prop><d:match>{text}</d:match>\
                 </d:property-search>"
            )
        };
        let name = |t| one("d:displayname", t);
        let mail = |t| one("s:email-address", t);
        for (terms, fits) in [
            (format!(">{}", name("UPPER")), true),
            (format!(">{}", mail("Alice@example.com")), true),
            (format!(">{}", mail("alice@")), false),
            (format!(">{}", one("d:owner", "alice")), false),
            (
                format!(">{}{}", name("ali"), mail("bob@example.com")),
                false,
            ),
            (
                format!("test='anyof'>{}{}", name("ali"), mail("bob@example.com")),
                true,
            ),
        ] {
            assert_eq!(search(&terms).fits(&alice()), fits, "{terms}");
        }
        assert!(
            read(
                b"<d:principal-property-search xmlns:d='DAV:'><d:property-search><d:match/>\
                  </d:property-search></d:principal-property-search>"
            )
            .is_err()
        );
    }
}
