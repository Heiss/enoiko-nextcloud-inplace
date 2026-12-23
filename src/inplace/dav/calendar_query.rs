//! The filters of a `calendar-query` upstream passes over: by property, by
//! parameter and by what a component contains (RFC 4791 §9.7).
//!
//! Upstream looks at the kind of component and the time range and answers
//! everything else as if it had not been asked: a program looking for one
//! UID got the whole calendar. Such a query is answered by upstream as
//! before, and what does not match is taken out of the answer. The rules are
//! those measured on Nextcloud 35.0.4 (`test_calendar_query.py`), except that
//! Nextcloud passes over the filters beside a time range. A query for objects
//! that lack a whole component (`is-not-defined` on `VTODO`) finds nothing.

use std::collections::{HashMap, HashSet};

use axum::body::Body;
use axum::extract::Request;
use axum::http::{StatusCode, header};
use axum::response::Response;
use sqlx::PgPool;
use uuid::Uuid;

use super::xml::CALDAV;
use super::{delegate, names, search::Node};
use crate::common::di::AppState;
use crate::inplace::event_privacy::{self, Sight};
use crate::inplace::scheduling::ics::{Line, Part};

const MAX_REPORT: usize = 1024 * 1024;

/// What others learn of a confidential event: when it is.
const OF_CONFIDENTIAL: [&str; 9] = [
    "UID",
    "DTSTAMP",
    "DTSTART",
    "DTEND",
    "DURATION",
    "RRULE",
    "RDATE",
    "EXDATE",
    "RECURRENCE-ID",
];

/// The names of the objects of `calendar` that match, if `req` asks for more
/// than upstream looks at.
pub(super) async fn read(
    state: &AppState,
    pool: &PgPool,
    caller: Uuid,
    calendar: Uuid,
    req: Request,
) -> Result<(Request, Option<HashSet<String>>), StatusCode> {
    let (parts, body) = req.into_parts();
    let bytes = axum::body::to_bytes(body, MAX_REPORT)
        .await
        .map_err(|_| StatusCode::PAYLOAD_TOO_LARGE)?;
    let query = super::search::parse(&bytes).filter(|q| q.is(CALDAV, "calendar-query"));
    let filter = query
        .as_ref()
        .and_then(|q| q.child(CALDAV, "filter"))
        .and_then(|f| f.child(CALDAV, "comp-filter"))
        .filter(|f| beyond_upstream(f, 0));
    let wanted = match filter {
        Some(filter) if !collations_known(filter) => return Err(StatusCode::BAD_REQUEST),
        Some(filter) => Some(
            matching(state, pool, caller, calendar, filter)
                .await
                .map_err(|e| {
                    tracing::warn!(target: "oxicloud::inplace", error = %e, "a calendar query failed");
                    StatusCode::INTERNAL_SERVER_ERROR
                })?,
        ),
        None => None,
    };
    Ok((Request::from_parts(parts, Body::from(bytes)), wanted))
}

/// Whether there is more to it than `VCALENDAR` / a component / a time range.
fn beyond_upstream(filter: &Node, depth: usize) -> bool {
    filter.children.iter().any(|c| match c.name.as_str() {
        "time-range" => false,
        "comp-filter" => depth > 0 || beyond_upstream(c, depth + 1),
        _ => true,
    })
}

fn collations_known(filter: &Node) -> bool {
    let known = |c: &str| {
        matches!(
            c,
            "i;ascii-casemap" | "i;octet" | "i;unicode-casemap" | "default"
        )
    };
    filter.attribute("collation").is_none_or(known) && filter.children.iter().all(collations_known)
}

async fn matching(
    state: &AppState,
    pool: &PgPool,
    caller: Uuid,
    calendar: Uuid,
    filter: &Node,
) -> Result<HashSet<String>, crate::common::errors::DomainError> {
    let sight = event_privacy::sight(&state.authorization, &calendar.to_string(), caller).await?;
    let rows: Vec<(String, Option<String>)> = sqlx::query_as(
        "SELECT ical_uid::text, ical_data FROM (
             SELECT ical_uid, ical_data FROM caldav.calendar_events WHERE calendar_id = $1
             UNION ALL
             SELECT ical_uid, ical_data FROM caldav.calendar_todos WHERE calendar_id = $1) o
          WHERE $2::text IS NULL OR strpos(lower(ical_uid), lower($2)) > 0",
    )
    .bind(calendar)
    .bind(uid_looked_for(filter))
    .fetch_all(pool)
    .await
    .map_err(|e| {
        crate::common::errors::DomainError::internal_error("CalendarQuery", e.to_string())
    })?;
    let mut objects: HashMap<String, Vec<String>> = HashMap::new();
    for (uid, data) in rows {
        objects
            .entry(uid)
            .or_default()
            .push(data.unwrap_or_default());
    }
    let named = names::all(pool, calendar).await;
    Ok(objects
        .into_iter()
        .filter(|(uid, rows)| {
            let secret =
                matches!(&sight, Sight::Shared { classes, .. } if classes.contains_key(uid));
            Part::joined(rows).is_some_and(|mut object| {
                if secret {
                    // Or a query would tell what the event does not.
                    for part in &mut object.parts {
                        part.parts.clear();
                        part.lines
                            .retain(|l| OF_CONFIDENTIAL.contains(&l.name.as_str()));
                    }
                }
                holds(filter, &object)
            })
        })
        .map(|(uid, _)| {
            let name = format!("{uid}.ics");
            named.get(&name).cloned().unwrap_or(name)
        })
        .collect())
}

/// The UID a query is for, when it is for one: spares reading the rest.
fn uid_looked_for(calendar: &Node) -> Option<&str> {
    let component = calendar.child(CALDAV, "comp-filter")?;
    let uid = component.children.iter().find(|c| {
        c.name == "prop-filter"
            && c.attribute("name")
                .is_some_and(|n| n.eq_ignore_ascii_case("UID"))
    })?;
    uid.child(CALDAV, "text-match")
        .filter(|m| m.attribute("negate-condition") != Some("yes") && m.text.is_ascii())
        .map(|m| m.text.as_str())
        .filter(|t| !t.is_empty())
}

/// Whether `part` meets everything in the `comp-filter` for it.
fn holds(filter: &Node, part: &Part) -> bool {
    filter.children.iter().all(|c| {
        let name = c.attribute("name").unwrap_or_default().to_ascii_uppercase();
        let absent = c.child(CALDAV, "is-not-defined").is_some();
        match c.name.as_str() {
            "comp-filter" => {
                let mut found = part.parts.iter().filter(|p| p.name == name);
                if absent {
                    found.next().is_none()
                } else {
                    found.any(|p| holds(c, p))
                }
            }
            "prop-filter" => {
                let mut found = part.lines.iter().filter(|l| l.name == name);
                if absent {
                    found.next().is_none()
                } else {
                    found.any(|l| line_holds(c, l))
                }
            }
            // Upstream has looked at the time, and `is-not-defined` belongs
            // to the filter around this one.
            _ => true,
        }
    })
}

fn line_holds(filter: &Node, line: &Line) -> bool {
    filter.children.iter().all(|c| match c.name.as_str() {
        "text-match" => says(c, &line.text()),
        "param-filter" => {
            let name = c.attribute("name").unwrap_or_default().to_ascii_uppercase();
            let value = line.param(&name);
            if c.child(CALDAV, "is-not-defined").is_some() {
                return value.is_none();
            }
            value.is_some_and(|v| c.child(CALDAV, "text-match").is_none_or(|m| says(m, v)))
        }
        _ => true,
    })
}

/// `text-match`: contains, whatever `match-type` says.
fn says(want: &Node, value: &str) -> bool {
    let found = match want.attribute("collation") {
        Some("i;octet") => value.contains(&want.text),
        Some("i;unicode-casemap") => value.to_lowercase().contains(&want.text.to_lowercase()),
        _ => value
            .to_ascii_lowercase()
            .contains(&want.text.to_ascii_lowercase()),
    };
    found != (want.attribute("negate-condition") == Some("yes"))
}

/// `answer` without the objects below `href` that are not `wanted`.
pub(super) async fn only(answer: Response, href: &str, wanted: &HashSet<String>) -> Response {
    if answer.status() != StatusCode::MULTI_STATUS {
        return answer;
    }
    let (mut parts, body) = answer.into_parts();
    let Ok(bytes) = axum::body::to_bytes(body, delegate::MAX_REWRITE_BODY).await else {
        return super::status(StatusCode::INTERNAL_SERVER_ERROR);
    };
    parts.headers.remove(header::CONTENT_LENGTH);
    let text = String::from_utf8_lossy(&bytes);
    Response::from_parts(parts, Body::from(kept(&text, href, wanted)))
}

fn kept(xml: &str, href: &str, wanted: &HashSet<String>) -> String {
    const OPEN: &str = "<D:response>";
    const CLOSE: &str = "</D:response>";
    let mut out = String::with_capacity(xml.len());
    let mut rest = xml;
    while let Some(start) = rest.find(OPEN) {
        let Some(len) = rest[start..].find(CLOSE) else {
            break;
        };
        let end = start + len + CLOSE.len();
        let block = &rest[start..end];
        let name = block
            .split_once("<D:href>")
            .and_then(|(_, b)| b.split_once("</D:href>"))
            .and_then(|(h, _)| h.trim().strip_prefix(href))
            .and_then(|n| urlencoding::decode(n).ok());
        out.push_str(&rest[..start]);
        if name.is_none_or(|n| wanted.contains(n.as_ref())) {
            out.push_str(block);
        }
        rest = &rest[end..];
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const ICS: &str = "BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nUID:a\r\nSUMMARY:Foo\\, Bar\r\n\
        ATTENDEE;PARTSTAT=ACCEPTED:mailto:q@x\r\nATTENDEE;PARTSTAT=DECLINED:mailto:r@x\r\n\
        END:VEVENT\r\nEND:VCALENDAR\r\n";

    fn asks(inner: &str) -> (bool, bool) {
        let xml = format!(
            "<c:comp-filter xmlns:c=\"{CALDAV}\" name=\"VCALENDAR\"><c:comp-filter \
             name=\"VEVENT\">{inner}</c:comp-filter></c:comp-filter>"
        );
        let filter = super::super::search::parse(xml.as_bytes()).unwrap();
        (
            beyond_upstream(&filter, 0),
            holds(&filter, &Part::read(ICS).unwrap()),
        )
    }

    // Regression: a query for one UID was answered with the whole calendar.
    // Each answer is the reference's (inplace/tests/nc-compat/test_calendar_query.py).
    #[test]
    fn a_query_finds_what_it_asks_for() {
        assert_eq!(asks(""), (false, true));
        assert!(!asks("<c:time-range start=\"20370101T000000Z\"/>").0);
        for (inner, found) in [
            (
                "<c:prop-filter name=\"UID\"><c:text-match>A</c:text-match></c:prop-filter>",
                true,
            ),
            (
                "<c:prop-filter name=\"UID\"><c:text-match collation=\"i;octet\">A</c:text-match></c:prop-filter>",
                false,
            ),
            (
                "<c:prop-filter name=\"SUMMARY\"><c:text-match>foo, b</c:text-match></c:prop-filter>",
                true,
            ),
            (
                "<c:prop-filter name=\"SUMMARY\"><c:text-match negate-condition=\"yes\">foo</c:text-match></c:prop-filter>",
                false,
            ),
            ("<c:prop-filter name=\"LOCATION\"/>", false),
            (
                "<c:prop-filter name=\"LOCATION\"><c:is-not-defined/></c:prop-filter>",
                true,
            ),
            ("<c:comp-filter name=\"VALARM\"/>", false),
            (
                "<c:prop-filter name=\"ATTENDEE\"><c:text-match>q@</c:text-match><c:param-filter \
              name=\"PARTSTAT\"><c:text-match>declined</c:text-match></c:param-filter></c:prop-filter>",
                false,
            ),
            (
                "<c:prop-filter name=\"ATTENDEE\"><c:text-match>r@</c:text-match><c:param-filter \
              name=\"PARTSTAT\"><c:text-match>declined</c:text-match></c:param-filter></c:prop-filter>",
                true,
            ),
        ] {
            assert_eq!(asks(inner), (true, found), "{inner}");
        }
    }

    #[test]
    fn an_answer_keeps_what_is_wanted() {
        let one = |n: &str| format!("<D:response><D:href>/c/{n}</D:href></D:response>");
        let xml = format!(
            "<D:multistatus>{}{}</D:multistatus>",
            one("a%20b.ics"),
            one("c.ics")
        );
        let wanted = HashSet::from(["a b.ics".to_owned()]);
        assert_eq!(
            kept(&xml, "/c/", &wanted),
            format!("<D:multistatus>{}</D:multistatus>", one("a%20b.ics"))
        );
    }
}
