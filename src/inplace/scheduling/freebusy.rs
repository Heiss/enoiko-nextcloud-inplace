//! When others are busy: `POST` of a `VFREEBUSY` request to the outbox
//! (RFC 6638 §5), which calendar programs show beside the attendees.
//!
//! As measured: whoever has an account can ask about every other one, and
//! learns when they are busy, not why.

use std::sync::Arc;

use axum::extract::Request;
use axum::http::{StatusCode, header};
use axum::response::Response;
use chrono::{DateTime, Duration, Utc};
use uuid::Uuid;

use super::ics::{Line, Part};
use super::{Account, mail};
use crate::application::ports::calendar_ports::CalendarUseCase;
use crate::common::di::AppState;
use crate::inplace::dav::calendar_settings;
use crate::inplace::dav::xml::escape;
use crate::inplace::upcoming;
use crate::interfaces::errors::AppError;

/// People one request may ask about, and the time it may be about.
const MOST: usize = 50;
const DAYS: i64 = 100;

type Busy = Vec<(DateTime<Utc>, DateTime<Utc>)>;

pub async fn outbox(
    state: &Arc<AppState>,
    caller: Uuid,
    req: Request,
) -> Result<Response, AppError> {
    let bad = |m: &str| AppError::bad_request(m);
    let pool = state
        .db_pool
        .as_deref()
        .ok_or_else(|| AppError::internal_error("There is no database"))?;
    let body = axum::body::to_bytes(req.into_body(), 256 * 1024)
        .await
        .map_err(|_| bad("The request is too large"))?;
    let object = Part::read(&String::from_utf8_lossy(&body))
        .ok_or_else(|| bad("The request body must be a valid iCalendar object"))?;
    let asked = object
        .parts
        .iter()
        .find(|p| p.name == "VFREEBUSY")
        .filter(|_| object.value("METHOD") == Some("REQUEST"))
        .ok_or_else(|| {
            AppError::new(
                StatusCode::NOT_IMPLEMENTED,
                "Only free-busy requests are supported here",
                "NotImplemented",
            )
        })?;
    let failed = |e: sqlx::Error| AppError::internal_error(e.to_string());
    let own = Account::load(pool, caller)
        .await
        .map_err(failed)?
        .map(|a| a.addresses())
        .unwrap_or_default();
    if !asked
        .line("ORGANIZER")
        .is_some_and(|o| own.contains(&o.who()))
    {
        tracing::info!(
            target: "audit",
            event = "nc_freebusy.rejected",
            reason = "not_own_address",
            caller_id = %caller,
            "👮🏻‍♂️ free-busy request in somebody else's name refused",
        );
        return Err(AppError::forbidden(
            "The organizer in the request did not match any of the addresses for the owner of this inbox",
        ));
    }
    let time = |name: &str| asked.line(name).and_then(mail::at);
    let (Some(from), Some(to)) = (time("DTSTART"), time("DTEND")) else {
        return Err(bad("DTSTART and DTEND are required"));
    };
    let to = to.min(from + Duration::days(DAYS));
    let mut out = String::from(
        "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<cal:schedule-response xmlns:d=\"DAV:\" \
         xmlns:cal=\"urn:ietf:params:xml:ns:caldav\">",
    );
    for who in asked.all("ATTENDEE").take(MOST) {
        let found = Account::of(pool, &who.who()).await.map_err(failed)?;
        let (status, data) = match found {
            None => ("3.7;Could not find principal", None),
            Some(account) => {
                let busy = busy(state, account.id, from, to).await?;
                ("2.0;Success", Some(answer(asked, who, &busy, (from, to))))
            }
        };
        out.push_str(&format!(
            "<cal:response><cal:recipient><d:href>{}</d:href></cal:recipient>\
             <cal:request-status>{status}</cal:request-status>",
            escape(&who.value)
        ));
        if let Some(data) = data {
            out.push_str(&format!(
                "<cal:calendar-data>{}</cal:calendar-data>",
                escape(&data)
            ));
        }
        out.push_str("</cal:response>");
    }
    out.push_str("</cal:schedule-response>");
    Response::builder()
        .header(header::CONTENT_TYPE, "application/xml; charset=utf-8")
        .body(axum::body::Body::from(out))
        .map_err(|e| AppError::internal_error(e.to_string()))
}

fn stamp(t: DateTime<Utc>) -> String {
    t.format("%Y%m%dT%H%M%SZ").to_string()
}

fn answer(
    asked: &Part,
    who: &Line,
    busy: &Busy,
    (from, to): (DateTime<Utc>, DateTime<Utc>),
) -> String {
    let mut part = Part {
        name: "VFREEBUSY".into(),
        ..Part::default()
    };
    part.lines = vec![
        Line::new("DTSTART", stamp(from)),
        Line::new("DTEND", stamp(to)),
        Line::new("DTSTAMP", stamp(Utc::now())),
    ];
    for (a, b) in busy {
        let line = Line::new("FREEBUSY", format!("{}/{}", stamp(*a), stamp(*b)));
        part.lines.push(line);
    }
    part.lines.push(who.clone());
    for name in ["UID", "ORGANIZER"] {
        part.lines.extend(asked.line(name).cloned());
    }
    Part {
        name: "VCALENDAR".into(),
        lines: vec![
            Line::new("VERSION", "2.0"),
            Line::new("PRODID", "-//Enoiko//NONSGML Calendar//EN"),
            Line::new("METHOD", "REPLY"),
        ],
        parts: vec![part],
    }
    .write()
}

/// When `user` is busy in `[from, to)`, by their own calendars that count.
async fn busy(
    state: &AppState,
    user: Uuid,
    from: DateTime<Utc>,
    to: DateTime<Utc>,
) -> Result<Busy, AppError> {
    let (Some(service), Some(pool)) = (state.calendar_use_case.as_ref(), state.db_pool.as_deref())
    else {
        return Ok(Vec::new());
    };
    let calendars = service.list_my_calendars(user).await?;
    let own: Vec<Uuid> = calendars
        .iter()
        .filter(|c| c.calendar.owner_id == user.to_string())
        .filter_map(|c| c.calendar.id.parse().ok())
        .collect();
    let settings = calendar_settings::of(pool, user, &own)
        .await
        .map_err(|e| AppError::internal_error(e.to_string()))?;
    let mut events = Vec::new();
    for id in own {
        if settings
            .get(&id)
            .is_some_and(|s| s.transparent == Some(true))
        {
            continue;
        }
        events.extend(
            service
                .get_events_in_range(&id.to_string(), from, to, user)
                .await?,
        );
    }
    tokio::task::spawn_blocking(move || {
        // What is on at `from` began before.
        let early = from - Duration::days(31);
        let mut out: Busy = upcoming::all_occurrences(&events, early, to)
            .into_iter()
            .filter(|(_, e)| !is_free(&e.ical_data))
            .map(|(at, e)| (at.max(from), (at + (e.end_time - e.start_time)).min(to)))
            .filter(|(a, b)| a < b)
            .collect();
        out.sort();
        merged(out)
    })
    .await
    .map_err(|e| AppError::internal_error(e.to_string()))
}

fn is_free(ical: &str) -> bool {
    Part::joined(&[ical.to_owned()]).is_some_and(|o| {
        o.events().any(|e| {
            e.value("TRANSP")
                .is_some_and(|t| t.eq_ignore_ascii_case("TRANSPARENT"))
        })
    })
}

fn merged(times: Busy) -> Busy {
    let mut out: Busy = Vec::new();
    for (a, b) in times {
        match out.last_mut() {
            Some(last) if a <= last.1 => last.1 = last.1.max(b),
            _ => out.push((a, b)),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times_that_touch_are_one() {
        let t = |h: i64| DateTime::from_timestamp(h * 3600, 0).unwrap();
        assert_eq!(
            merged(vec![(t(1), t(3)), (t(2), t(4)), (t(4), t(5)), (t(6), t(7))]),
            vec![(t(1), t(5)), (t(6), t(7))]
        );
    }
}
