//! The dashboard's `calendar` widget ("Upcoming events"), as Nextcloud's
//! Calendar app fills it.
//!
//! Every calendar the caller can read, enabled and not deleted, is
//! searched for the next two weeks. Each event (a UID) gives at most one
//! item: its first occurrence that starts now or later and is not
//! `STATUS:CANCELLED`, a recurring series expanded with its exceptions.
//! Items are sorted by start, cut to the limit; `sinceId` is the start
//! as a Unix timestamp, the icon a square in the calendar's colour.
//! Nextcloud ignores `sinceId` here, and so does the layer.
//!
//! Reads go through `CalendarUseCase::get_events_in_range`, which checks
//! the caller's read grant per calendar. Decision `nc-dashboard.md`.

use std::collections::HashMap;
use std::time::Instant;

use chrono::{DateTime, Duration, TimeZone, Utc};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::application::dtos::calendar_dto::CalendarEventDto;
use crate::application::ports::calendar_ports::CalendarUseCase;
use crate::common::di::AppState;
use crate::inplace::dav::calendar_settings;

/// Nextcloud searches `P14D` ahead.
const WINDOW_DAYS: i64 = 14;
/// How many occurrences of one series are looked at before giving up on
/// finding one that is not cancelled or overridden.
const MAX_OCCURRENCES: usize = 500;
/// How long the series of one request are expanded, all together. A series
/// is walked from its start; an ordinary one takes some milliseconds.
const EXPANDING: std::time::Duration = std::time::Duration::from_secs(1);

/// One candidate item before sorting.
#[derive(Debug, PartialEq)]
pub(super) struct Upcoming {
    pub title: String,
    pub uid: String,
    pub start: i64,
    pub color: Option<String>,
}

/// The widget's items, at most `limit`, soonest first.
pub(super) async fn items(
    state: &AppState,
    user: Uuid,
    base: &str,
    language: &str,
    now: i64,
    limit: usize,
) -> Vec<Value> {
    let found = upcoming(state, user, now).await;
    found
        .into_iter()
        .take(limit)
        .map(|u| {
            json!({
                "subtitle": super::dashboard::time_span(u.start, now, language),
                "title": u.title,
                "link": format!(
                    "{base}/apps/calendar/?objectId={}",
                    urlencoding::encode(&u.uid)
                ),
                "iconUrl": dot_icon(u.color.as_deref()),
                "overlayIconUrl": "",
                "sinceId": u.start.to_string(),
            })
        })
        .collect()
}

async fn upcoming(state: &AppState, user: Uuid, now: i64) -> Vec<Upcoming> {
    let Some(service) = state.calendar_use_case.as_ref() else {
        return Vec::new();
    };
    let calendars = match service.list_my_calendars(user).await {
        Ok(list) => list,
        Err(e) => {
            tracing::warn!(target: "oxicloud::inplace", error = %e, "listing calendars for the dashboard failed");
            return Vec::new();
        }
    };
    let Some(from) = Utc.timestamp_opt(now, 0).single() else {
        return Vec::new();
    };
    let to = from + Duration::days(WINDOW_DAYS);
    let ids: Vec<Uuid> = calendars
        .iter()
        .filter_map(|c| c.calendar.id.parse().ok())
        .collect();
    let settings = match state.db_pool.as_deref() {
        Some(pool) => calendar_settings::of(pool, user, &ids)
            .await
            .unwrap_or_default(),
        None => HashMap::new(),
    };
    let mut found = Vec::new();
    for cal in calendars {
        let cal = cal.calendar;
        let id = cal.id.parse::<Uuid>().ok();
        if id.is_some_and(|id| settings.get(&id).is_some_and(|s| !s.enabled)) {
            continue;
        }
        let events = match service.get_events_in_range(&cal.id, from, to, user).await {
            Ok(e) => e,
            Err(e) => {
                tracing::warn!(target: "oxicloud::inplace", error = %e, "reading events for the dashboard failed");
                continue;
            }
        };
        found.push((events, cal.color));
    }
    tokio::task::spawn_blocking(move || {
        let until = Instant::now() + EXPANDING;
        let mut out: Vec<Upcoming> = found
            .iter()
            .flat_map(|(events, color)| {
                first_occurrences(events, from, to, color.as_deref(), until)
            })
            .collect();
        out.sort_by_key(|u| u.start);
        out
    })
    .await
    .unwrap_or_default()
}

/// One item per UID: its first occurrence in `[from, to)` that is not
/// cancelled.
pub(super) fn first_occurrences(
    events: &[CalendarEventDto],
    from: DateTime<Utc>,
    to: DateTime<Utc>,
    color: Option<&str>,
    until: Instant,
) -> Vec<Upcoming> {
    let mut by_uid: HashMap<&str, Vec<&CalendarEventDto>> = HashMap::new();
    for e in events {
        by_uid.entry(e.ical_uid.as_str()).or_default().push(e);
    }
    let mut out = Vec::new();
    for (uid, rows) in by_uid {
        if let Some((at, row)) = in_window(&rows, from, to, until)
            .into_iter()
            .min_by_key(|(at, _)| *at)
        {
            out.push(Upcoming {
                title: row.summary.clone(),
                uid: uid.to_owned(),
                start: at.timestamp(),
                color: color.map(str::to_owned),
            });
        }
    }
    out
}

/// Every occurrence of the event `rows` make up that starts in `[from, to)`
/// and is not cancelled, with the row that says what it is.
fn in_window<'a>(
    rows: &[&'a CalendarEventDto],
    from: DateTime<Utc>,
    to: DateTime<Utc>,
    until: Instant,
) -> Vec<(DateTime<Utc>, &'a CalendarEventDto)> {
    let overridden: Vec<DateTime<Utc>> = rows.iter().filter_map(|r| r.recurrence_id).collect();
    let mut starts = Vec::new();
    for &row in rows {
        // Measured: an event without a `SUMMARY` line is left out, one
        // with an empty title is listed with it.
        if cancelled(&row.ical_data) || event_property(&row.ical_data, "SUMMARY").is_none() {
            continue;
        }
        match (&row.rrule, row.recurrence_id) {
            (Some(_), None) => starts.extend(
                occurrences(row, from, to, until)
                    .into_iter()
                    .filter(|at| !overridden.contains(at))
                    .map(|at| (at, row)),
            ),
            _ => starts.push((row.start_time, row)),
        }
    }
    starts.retain(|(at, _)| *at >= from && *at < to);
    starts
}

/// The occurrences of all `events` in `[from, to)`, soonest first.
pub(super) fn all_occurrences(
    events: &[CalendarEventDto],
    from: DateTime<Utc>,
    to: DateTime<Utc>,
) -> Vec<(DateTime<Utc>, &CalendarEventDto)> {
    let until = Instant::now() + EXPANDING;
    let mut by_uid: HashMap<&str, Vec<&CalendarEventDto>> = HashMap::new();
    for e in events {
        by_uid.entry(e.ical_uid.as_str()).or_default().push(e);
    }
    let mut out: Vec<_> = by_uid
        .values()
        .flat_map(|rows| in_window(rows, from, to, until))
        .collect();
    out.sort_by(|a, b| (a.0, &a.1.summary).cmp(&(b.0, &b.1.summary)));
    out
}

/// A recurring master's occurrences in `[from, to)`.
///
/// The series is read from the stored VEVENT (`DTSTART` with its time
/// zone, `RRULE`, `RDATE`, `EXDATE`). A `TZID` the expander does not know
/// falls back to the start in UTC, which can be an hour off across a
/// daylight-saving change but never drops the series.
fn occurrences(
    row: &CalendarEventDto,
    from: DateTime<Utc>,
    to: DateTime<Utc>,
    until: Instant,
) -> Vec<DateTime<Utc>> {
    let lines = series_lines(&row.ical_data);
    let utc_start = format!("DTSTART:{}", row.start_time.format("%Y%m%dT%H%M%SZ"));
    let rest: Vec<&String> = lines.iter().filter(|l| !is_prop(l, "DTSTART")).collect();
    let with = |dtstart: &str| {
        let mut text = dtstart.to_owned();
        for l in &rest {
            text.push('\n');
            text.push_str(l);
        }
        text.parse::<rrule::RRuleSet>().ok()
    };
    let set = lines
        .iter()
        .find(|l| is_prop(l, "DTSTART"))
        .and_then(|d| with(d))
        .or_else(|| with(&utc_start));
    let Some(set) = set else {
        return Vec::new();
    };
    let set = set.limit();
    set.into_iter()
        .take_while(|_| Instant::now() < until)
        .map(|d| d.with_timezone(&Utc))
        .skip_while(|d| *d < from)
        .take_while(|d| *d < to)
        .take(MAX_OCCURRENCES)
        .collect()
}

/// The unfolded `DTSTART`, `RRULE`, `RDATE` and `EXDATE` lines of the
/// first VEVENT, outside any nested component.
fn series_lines(ical: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut depth = 0usize;
    let mut in_event = false;
    for line in unfold(ical) {
        let upper = line.to_ascii_uppercase();
        if upper == "BEGIN:VEVENT" && !in_event {
            in_event = true;
            continue;
        }
        if !in_event {
            continue;
        }
        if upper.starts_with("BEGIN:") {
            depth += 1;
        } else if upper.starts_with("END:") {
            if depth == 0 {
                break;
            }
            depth -= 1;
        } else if depth == 0
            && ["DTSTART", "RRULE", "RDATE", "EXDATE"]
                .iter()
                .any(|p| is_prop(&line, p))
        {
            out.push(line);
        }
    }
    out
}

/// A property of the first VEVENT itself, not of an alarm in it.
fn event_property(ical: &str, name: &str) -> Option<String> {
    let mut depth = 0usize;
    let mut in_event = false;
    for line in unfold(ical) {
        let upper = line.to_ascii_uppercase();
        if upper == "BEGIN:VEVENT" && !in_event {
            in_event = true;
        } else if in_event && upper.starts_with("BEGIN:") {
            depth += 1;
        } else if in_event && upper.starts_with("END:") {
            depth = depth.checked_sub(1)?;
        } else if in_event && depth == 0 && is_prop(&line, name) {
            return line.split_once(':').map(|(_, v)| v.trim().to_owned());
        }
    }
    None
}

fn cancelled(ical: &str) -> bool {
    event_property(ical, "STATUS").is_some_and(|v| v.eq_ignore_ascii_case("CANCELLED"))
}

fn is_prop(line: &str, name: &str) -> bool {
    let head = line.split([':', ';']).next().unwrap_or("");
    head.eq_ignore_ascii_case(name)
}

fn unfold(ical: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for raw in ical.split('\n') {
        let raw = raw.strip_suffix('\r').unwrap_or(raw);
        if let Some(cont) = raw.strip_prefix([' ', '\t'])
            && let Some(last) = out.last_mut()
        {
            last.push_str(cont);
            continue;
        }
        if !raw.is_empty() {
            out.push(raw.to_owned());
        }
    }
    out
}

/// Nextcloud's `getCalendarDotIconUrl`: a 32×32 square in the colour,
/// `#0082c9` when the colour is not 3 or 6 hex digits.
pub(super) fn dot_icon(color: Option<&str>) -> String {
    let c = color.unwrap_or("").trim().trim_start_matches('#');
    let valid = matches!(c.len(), 3 | 6) && c.chars().all(|ch| ch.is_ascii_hexdigit());
    let fill = if valid {
        format!("#{c}")
    } else {
        "#0082c9".to_owned()
    };
    let svg = format!(
        r#"<svg height="32" width="32" viewBox="0 0 32 32" xmlns="http://www.w3.org/2000/svg"><rect width="100%" height="100%" fill="{fill}"/></svg>"#
    );
    format!("data:image/svg+xml,{}", urlencoding::encode(&svg))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(s: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(s).unwrap().with_timezone(&Utc)
    }

    fn soon() -> Instant {
        Instant::now() + EXPANDING
    }

    fn event(uid: &str, start: &str, body: &str, recurrence: Option<&str>) -> CalendarEventDto {
        CalendarEventDto {
            ical_uid: uid.into(),
            summary: uid.to_uppercase(),
            start_time: at(start),
            end_time: at(start) + Duration::hours(1),
            rrule: body.contains("RRULE").then(|| "x".into()),
            recurrence_id: recurrence.map(at),
            ical_data: format!(
                "BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nUID:{uid}\r\nSUMMARY:x\r\n{body}END:VEVENT\r\nEND:VCALENDAR\r\n"
            ),
            ..Default::default()
        }
    }

    /// Regression it would catch: a daily series started last week shown
    /// at its first instance (in the past) or not at all, instead of at
    /// its next one; a running event, a cancelled one or one past the two
    /// weeks shown.
    #[test]
    fn first_future_occurrence_per_event() {
        let now = at("2026-12-22T21:44:00Z");
        let to = now + Duration::days(WINDOW_DAYS);
        let events = vec![
            event(
                "daily",
                "2026-12-19T22:44:00Z",
                "DTSTART:20261219T224400Z\r\nRRULE:FREQ=DAILY\r\n",
                None,
            ),
            event(
                "running",
                "2026-12-22T21:14:00Z",
                "DTSTART:20261222T211400Z\r\n",
                None,
            ),
            event(
                "cancelled",
                "2026-12-23T10:00:00Z",
                "DTSTART:20261223T100000Z\r\nSTATUS:CANCELLED\r\n",
                None,
            ),
            event(
                "far",
                "2027-01-11T10:00:00Z",
                "DTSTART:20270111T100000Z\r\n",
                None,
            ),
            event(
                "soon",
                "2026-12-23T00:44:00Z",
                "DTSTART:20261223T004400Z\r\n",
                None,
            ),
        ];
        let mut got = first_occurrences(&events, now, to, Some("#00679e"), soon());
        got.sort_by_key(|u| u.start);
        let names: Vec<(&str, i64)> = got.iter().map(|u| (u.uid.as_str(), u.start)).collect();
        assert_eq!(
            names,
            [
                ("daily", at("2026-12-22T22:44:00Z").timestamp()),
                ("soon", at("2026-12-23T00:44:00Z").timestamp()),
            ]
        );
    }

    /// An exception replaces its slot: moved, it counts at its new time;
    /// cancelled, the series' next slot is shown. EXDATE and time zones
    /// are honoured.
    #[test]
    fn exceptions_exdates_and_time_zones() {
        let now = at("2026-12-22T08:00:00Z");
        let to = now + Duration::days(WINDOW_DAYS);
        let series = "DTSTART;TZID=Europe/Berlin:20261201T100000\r\nRRULE:FREQ=DAILY\r\n\
            EXDATE;TZID=Europe/Berlin:20261223T100000\r\n";
        let events = vec![
            event("s", "2026-12-01T09:00:00Z", series, None),
            event(
                "s",
                "2026-12-22T09:00:00Z",
                "DTSTART:20261222T090000Z\r\nSTATUS:CANCELLED\r\n",
                Some("2026-12-22T09:00:00Z"),
            ),
        ];
        let got = first_occurrences(&events, now, to, None, soon());
        // 22nd cancelled, 23rd excluded: the 24th at 10:00 Berlin.
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].start, at("2026-12-24T09:00:00Z").timestamp());

        let moved = vec![
            event("m", "2026-12-01T09:00:00Z", series, None),
            event(
                "m",
                "2026-12-22T07:30:00Z",
                "DTSTART:20261222T073000Z\r\n",
                Some("2026-12-22T09:00:00Z"),
            ),
        ];
        // Moved before now: the next regular slot, the 24th, since the
        // 23rd is excluded.
        let got = first_occurrences(&moved, now, to, None, soon());
        assert_eq!(got[0].start, at("2026-12-24T09:00:00Z").timestamp());
    }

    /// The time given is kept, whatever the series.
    #[test]
    fn a_long_series_ends_in_time() {
        let now = at("2026-12-22T08:00:00Z");
        let to = now + Duration::days(WINDOW_DAYS);
        let events = vec![event(
            "s",
            "1970-01-01T00:00:00Z",
            "DTSTART:19700101T000000Z\r\nRRULE:FREQ=SECONDLY\r\n",
            None,
        )];
        let begun = Instant::now();
        let until = begun + std::time::Duration::from_millis(100);
        assert_eq!(first_occurrences(&events, now, to, None, until), []);
        assert!(begun.elapsed().as_secs() < 5);
    }

    #[test]
    fn dot_icon_follows_nextcloud() {
        let red = dot_icon(Some("#ff0000"));
        assert!(red.starts_with("data:image/svg+xml,%3Csvg%20height%3D%2232%22"));
        assert!(red.contains("fill%3D%22%23ff0000%22"), "{red}");
        // #RRGGBBAA is not 3 or 6 digits: Nextcloud's default.
        assert!(dot_icon(Some("#ff0000ff")).contains("%230082c9"));
        assert!(dot_icon(None).contains("%230082c9"));
    }
}
