//! Calendar events without `DTEND`, or without `SUMMARY`.
//!
//! Both are optional in iCalendar (RFC 5545 §3.6.1) and Nextcloud accepts
//! them; phones send `DURATION` instead of `DTEND` for every repeating
//! event. Upstream refused such an event with 400, so it could be neither
//! synced nor imported. Only the indexed columns need a value: clients read
//! back the object they sent.

use chrono::{DateTime, Duration, Utc};

/// When an event without `DTEND` ends: after its `DURATION`; without one,
/// at the end of the day (all-day) or at once.
pub fn end_without_dtend(
    start: DateTime<Utc>,
    all_day: bool,
    duration: Option<&str>,
) -> DateTime<Utc> {
    let default = if all_day {
        Duration::days(1)
    } else {
        Duration::zero()
    };
    duration
        .and_then(parse_duration)
        .filter(|d| *d >= Duration::zero())
        .and_then(|d| start.checked_add_signed(d))
        .or_else(|| start.checked_add_signed(default))
        .unwrap_or(start)
}

/// `P2W`, `P1DT2H`, `PT1H30M`, `-PT15M` (RFC 5545 §3.3.6).
pub(super) fn parse_duration(value: &str) -> Option<Duration> {
    let value = value.trim();
    let (negative, value) = match value.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, value.strip_prefix('+').unwrap_or(value)),
    };
    let mut seconds: i64 = 0;
    let mut number = String::new();
    let mut parts = 0;
    let mut in_time = false;
    for c in value.strip_prefix('P')?.chars() {
        let unit = match c {
            '0'..='9' => {
                number.push(c);
                continue;
            }
            'T' if number.is_empty() && !in_time => {
                in_time = true;
                continue;
            }
            'W' if !in_time => 7 * 86_400,
            'D' if !in_time => 86_400,
            'H' if in_time => 3600,
            'M' if in_time => 60,
            'S' if in_time => 1,
            _ => return None,
        };
        let n: i64 = number.parse().ok()?;
        seconds = seconds.checked_add(n.checked_mul(unit)?)?;
        number.clear();
        parts += 1;
    }
    if parts == 0 || !number.is_empty() {
        return None;
    }
    Duration::try_seconds(if negative { -seconds } else { seconds })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::entities::calendar_event::CalendarEvent;

    #[test]
    fn durations() {
        let secs = |s: &str| parse_duration(s).map(|d| d.num_seconds());
        assert_eq!(secs("PT1H30M"), Some(5400));
        assert_eq!(secs("P1DT2H"), Some(93_600));
        assert_eq!(secs("P2W"), Some(1_209_600));
        assert_eq!(secs("-PT15M"), Some(-900));
        for bad in ["", "P", "PT", "1H", "P1", "P1H", "PT99999999999999999999S"] {
            assert_eq!(secs(bad), None, "{bad}");
        }
    }

    // Caught by the importer suite: an event a phone had stored in Nextcloud
    // was refused with "Missing DTEND", one without a title with "Missing
    // SUMMARY". The seam is in `CalendarEvent::from_ical`.
    #[test]
    fn events_may_omit_end_and_title() {
        let event = |props: &str| {
            let body = format!(
                "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:a\r\n{props}\r\n\
                 END:VEVENT\r\nEND:VCALENDAR\r\n"
            );
            CalendarEvent::from_ical(uuid::Uuid::new_v4(), body).unwrap()
        };
        let hours = |e: &CalendarEvent| (*e.end_time() - *e.start_time()).num_hours();
        let e = event("DTSTART:20260501T120000Z\r\nDURATION:PT1H\r\nSUMMARY:x");
        assert_eq!(hours(&e), 1);
        let e = event("DTSTART;VALUE=DATE:20260501");
        assert_eq!((hours(&e), e.summary()), (24, ""));
        let e = event("DTSTART:20260501T120000Z");
        assert_eq!(hours(&e), 0);
    }
}
