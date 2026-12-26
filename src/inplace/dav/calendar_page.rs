//! The page behind a calendar's public link, `/apps/calendar/p/<token>`,
//! where Nextcloud's Calendar app has it: what is on in the next months, and
//! the address to subscribe to. Plain HTML from the server, like an album's
//! page (`super::album_page`).

use std::sync::Arc;

use axum::extract::{Path, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{Html, IntoResponse, Response};
use chrono::{DateTime, Duration, Utc};
use chrono_tz::Tz;

use super::public_calendars::{self, Published};
use super::xml::escape;
use crate::application::dtos::calendar_dto::CalendarEventDto;
use crate::application::ports::calendar_ports::CalendarUseCase;
use crate::common::di::AppState;
use crate::inplace::profile::Profile;
use crate::inplace::{event_privacy, upcoming};
use crate::interfaces::errors::AppError;

/// Where the Calendar app has public links; a view may follow the token.
pub const PATHS: [&str; 4] = [
    "/apps/calendar/p/{token}",
    "/apps/calendar/p/{token}/{*view}",
    "/apps/calendar/embed/{token}",
    "/apps/calendar/embed/{token}/{*view}",
];

const DAYS: i64 = 92;
/// A page is for looking at; everything is behind the address below.
const MOST: usize = 500;

const STYLE: &str = "
:root{color-scheme:light dark}
body{margin:0 auto;padding:1rem;max-width:44rem;font-family:system-ui,sans-serif}
h1{margin:0;font-size:1.5rem}
h2{margin:1.5rem 0 .25rem;font-size:1rem}
p{margin:.25rem 0 0}
ul{margin:0;padding:0;list-style:none}
li{display:flex;gap:1rem;padding:.35rem 0;overflow-wrap:anywhere}
li>span{flex:0 0 7rem;opacity:.7}
small{display:block;opacity:.7}";

/// Nothing but the page's own style. Nextcloud's page for embedding may
/// stand in any other.
fn policy(embedded: bool) -> &'static str {
    if embedded {
        "default-src 'none'; style-src 'unsafe-inline'; base-uri 'none'; form-action 'none'; \
         frame-ancestors *"
    } else {
        "default-src 'none'; style-src 'unsafe-inline'; base-uri 'none'; form-action 'none'; \
         frame-ancestors 'none'"
    }
}

pub async fn page(
    State(state): State<Arc<AppState>>,
    Path(at): Path<std::collections::HashMap<String, String>>,
    uri: axum::http::Uri,
) -> Response {
    let token = at.get("token").map(String::as_str).unwrap_or_default();
    // Several calendars can stand behind one address, joined by a dash.
    let mut body = String::new();
    let mut title = String::new();
    for token in token.split('-').take(20) {
        match content(&state, token).await {
            Ok((name, html)) => {
                if title.is_empty() {
                    title = name;
                }
                body.push_str(&html);
            }
            Err(e) if e.status_code == StatusCode::NOT_FOUND => {}
            Err(e) => return e.into_response(),
        }
    }
    let status = if body.is_empty() {
        title = "404".into();
        body = "<h1>404</h1><p>This calendar does not exist, or is no longer shared.</p>".into();
        StatusCode::NOT_FOUND
    } else {
        StatusCode::OK
    };
    let html = format!(
        "<!DOCTYPE html><html><head><meta charset=\"utf-8\">\
         <meta name=\"viewport\" content=\"width=device-width,initial-scale=1\">\
         <meta name=\"robots\" content=\"noindex\"><title>{}</title>\
         <style>{STYLE}</style></head><body>{body}</body></html>",
        escape(&title)
    );
    let mut r = (status, Html(html)).into_response();
    r.headers_mut().insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(policy(uri.path().contains("/calendar/embed/"))),
    );
    r
}

async fn content(state: &Arc<AppState>, token: &str) -> Result<(String, String), AppError> {
    let it = public_calendars::open(state, token).await?;
    let (Some(service), Some(pool)) = (state.calendar_use_case.as_ref(), state.db_pool.as_deref())
    else {
        return Err(AppError::not_found("Calendar not found"));
    };
    // What is on right now began before.
    let (from, to) = (
        Utc::now() - Duration::days(1),
        Utc::now() + Duration::days(DAYS),
    );
    let events = event_privacy::for_visitor(service.get_events_in_range(
        &it.calendar.id,
        from,
        to,
        it.owner(),
    ))
    .await?;
    // The times are the owner's.
    let zone = Profile::load(pool, it.owner())
        .await
        .map(|p| p.zone())
        .unwrap_or(Tz::UTC);
    let address = public_calendars::url(state, token);
    let listed = tokio::task::spawn_blocking(move || {
        let found = upcoming::all_occurrences(&events, from, to);
        let now = Utc::now();
        listed(
            found
                .into_iter()
                .filter(|(at, e)| *at + (e.end_time - e.start_time) > now)
                .take(MOST),
            zone,
        )
    })
    .await
    .unwrap_or_default();
    Ok((it.title(), format!("{}{listed}", top(&it, &address, zone))))
}

fn top(it: &Published, address: &str, zone: Tz) -> String {
    let rest = address.split_once("://").map_or(address, |(_, rest)| rest);
    format!(
        "<h1>{}</h1><p><a href=\"webcal://{}?export\">Subscribe</a> · \
         <a href=\"{}?export\">Download</a></p><small>{}</small>",
        escape(&it.title()),
        escape(rest),
        escape(address),
        escape(zone.name()),
    )
}

fn listed<'a>(
    found: impl Iterator<Item = (DateTime<Utc>, &'a CalendarEventDto)>,
    zone: Tz,
) -> String {
    let mut out = String::new();
    let mut day = None;
    for (at, event) in found {
        // An event of whole days has no time zone.
        let (start, end) = if event.all_day {
            (
                at.naive_utc(),
                (at + (event.end_time - event.start_time)).naive_utc(),
            )
        } else {
            let end = at + (event.end_time - event.start_time);
            (
                at.with_timezone(&zone).naive_local(),
                end.with_timezone(&zone).naive_local(),
            )
        };
        if day != Some(start.date()) {
            if day.is_some() {
                out.push_str("</ul>");
            }
            day = Some(start.date());
            out.push_str(&format!("<h2>{}</h2><ul>", start.format("%a, %Y-%m-%d")));
        }
        let time = if event.all_day {
            // The end is the day after the last one.
            let last = end.date().pred_opt().unwrap_or(end.date());
            if last > start.date() {
                format!("– {}", last.format("%Y-%m-%d"))
            } else {
                String::new()
            }
        } else {
            format!("{} – {}", start.format("%H:%M"), end.format("%H:%M"))
        };
        let place = event
            .location
            .as_deref()
            .filter(|l| !l.is_empty())
            .map_or_else(String::new, |l| format!("<small>{}</small>", escape(l)));
        out.push_str(&format!(
            "<li><span>{time}</span><div>{}{place}</div></li>",
            escape(&event.summary)
        ));
    }
    if day.is_some() {
        out.push_str("</ul>");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn event(summary: &str, all_day: bool, hours: i64) -> CalendarEventDto {
        let start = Utc.with_ymd_and_hms(2027, 1, 1, 23, 30, 0).unwrap();
        let start = if all_day {
            start - Duration::minutes(23 * 60 + 30)
        } else {
            start
        };
        CalendarEventDto {
            id: "1".into(),
            calendar_id: "1".into(),
            summary: summary.into(),
            description: None,
            location: Some("<b>".into()),
            start_time: start,
            end_time: start + Duration::hours(hours),
            all_day,
            rrule: None,
            ical_uid: "1".into(),
            recurrence_id: None,
            ical_data: String::new(),
            created_at: start,
            updated_at: start,
        }
    }

    /// What people write is text, and an hour is the owner's while a day is
    /// everyone's.
    #[test]
    fn events_are_listed_by_day() {
        let (a, b, c) = (
            event("<script>", false, 1),
            event("Fair", true, 48),
            event("Day", true, 24),
        );
        let zone = chrono_tz::Europe::Berlin;
        let html = listed([(a.start_time, &a)].into_iter(), zone);
        assert_eq!(
            html,
            "<h2>Sat, 2027-01-02</h2><ul><li><span>00:30 – 01:30</span>\
             <div>&lt;script&gt;<small>&lt;b&gt;</small></div></li></ul>"
        );
        let html = listed([(b.start_time, &b), (c.start_time, &c)].into_iter(), zone);
        assert_eq!(
            html.matches("<h2>Fri, 2027-01-01</h2>").count(),
            1,
            "{html}"
        );
        assert!(
            html.contains("<span>– 2027-01-02</span><div>Fair"),
            "{html}"
        );
        assert!(html.contains("<span></span><div>Day"), "{html}");
    }
}
