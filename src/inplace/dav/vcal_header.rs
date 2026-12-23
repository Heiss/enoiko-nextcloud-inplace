//! The `VCALENDAR` header a client sent with a calendar object, kept.
//!
//! Nextcloud stores a calendar object as the client sent it, so a client
//! reads back its own `PRODID`, `CALSCALE` and `X-WR-*` lines. Upstream
//! stores the components and wraps them on the way out in a fixed header
//! (`PRODID:-//Enoiko//NONSGML Calendar//EN`), so those lines were lost.
//!
//! The layer keeps the header lines between `BEGIN:VCALENDAR` and the first
//! component per object, in `inplace.nc_calendar_object_headers` (layer
//! schema step 6), and puts them back in place of upstream's fixed header
//! in `GET` bodies and in the `calendar-data` of a multistatus. Components
//! are untouched: they are upstream's.

use std::collections::HashMap;

use sqlx::PgPool;
use uuid::Uuid;

/// The header upstream writes on every calendar body.
pub const UPSTREAM_HEADER: &str =
    "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//Enoiko//NONSGML Calendar//EN\r\n";

/// Headers longer than this are not kept (a header is a handful of lines).
const MAX_HEADER: usize = 8 * 1024;

/// The header block of an iCalendar body: `BEGIN:VCALENDAR` and the
/// property lines up to the first component, CRLF-terminated. `None` when
/// there is none, or when it is upstream's own.
pub fn capture(body: &[u8]) -> Option<String> {
    let text = std::str::from_utf8(body).ok()?;
    let mut lines = text.split('\n').map(|l| l.strip_suffix('\r').unwrap_or(l));
    let first = lines.by_ref().find(|l| !l.trim().is_empty())?;
    if !first.eq_ignore_ascii_case("BEGIN:VCALENDAR") {
        return None;
    }
    let mut out = String::from("BEGIN:VCALENDAR\r\n");
    let mut has_version = false;
    // A line may start with characters of several bytes.
    let starts = |line: &str, with: &str| {
        line.get(..with.len())
            .is_some_and(|l| l.eq_ignore_ascii_case(with))
    };
    for line in lines {
        if starts(line, "BEGIN:") || starts(line, "END:") {
            break;
        }
        if line.is_empty() {
            continue;
        }
        has_version |= starts(line, "VERSION:");
        out.push_str(line);
        out.push_str("\r\n");
        if out.len() > MAX_HEADER {
            return None;
        }
    }
    (has_version && out != UPSTREAM_HEADER).then_some(out)
}

/// Escape a header for XML character data.
pub(super) fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// Put `header` in place of upstream's in a plain iCalendar body.
pub fn restore_body(body: &str, header: &str) -> Option<String> {
    body.strip_prefix(UPSTREAM_HEADER)
        .map(|rest| format!("{header}{rest}"))
}

/// Put each object's header back into a multistatus. `name_of` maps a
/// `<href>` to the object name it addresses; `headers` is keyed by name.
pub fn restore_multistatus(
    xml: &str,
    headers: &HashMap<String, String>,
    name_of: impl Fn(&str) -> Option<String>,
) -> String {
    if headers.is_empty() {
        return xml.to_owned();
    }
    let mut out = String::with_capacity(xml.len());
    let mut rest = xml;
    while let Some(at) = find_response_start(rest) {
        out.push_str(&rest[..at]);
        rest = &rest[at..];
        let end = find_response_end(rest).unwrap_or(rest.len());
        let (block, tail) = rest.split_at(end);
        out.push_str(&restore_block(block, headers, &name_of));
        rest = tail;
    }
    out.push_str(rest);
    out
}

fn restore_block(
    block: &str,
    headers: &HashMap<String, String>,
    name_of: &impl Fn(&str) -> Option<String>,
) -> String {
    let header = href_of(block)
        .and_then(|h| name_of(&h))
        .and_then(|n| headers.get(&n));
    match header {
        Some(h) if block.contains(UPSTREAM_HEADER) => {
            block.replacen(UPSTREAM_HEADER, &xml_escape(h), 1)
        }
        _ => block.to_owned(),
    }
}

/// Start of the next `<x:response>` (any prefix, or none).
pub(super) fn find_response_start(s: &str) -> Option<usize> {
    let mut from = 0;
    while let Some(i) = s[from..].find('<') {
        let at = from + i;
        let tag = &s[at + 1..];
        let name_end = tag.find(['>', ' ', '/']).unwrap_or(tag.len());
        let name = &tag[..name_end];
        if name == "response" || name.ends_with(":response") {
            return Some(at);
        }
        from = at + 1;
    }
    None
}

/// End (exclusive) of the `</x:response>` closing the block at 0.
pub(super) fn find_response_end(s: &str) -> Option<usize> {
    let mut from = 0;
    while let Some(i) = s[from..].find("</") {
        let at = from + i;
        let tag = &s[at + 2..];
        let close = tag.find('>')?;
        let name = &tag[..close];
        if name == "response" || name.ends_with(":response") {
            return Some(at + 2 + close + 1);
        }
        from = at + 2;
    }
    None
}

/// The text of the first `<x:href>` in a response block.
pub(super) fn href_of(block: &str) -> Option<String> {
    let mut from = 0;
    while let Some(i) = block[from..].find('<') {
        let at = from + i;
        let tag = &block[at + 1..];
        let close = tag.find('>')?;
        let name = &tag[..close];
        if name == "href" || name.ends_with(":href") {
            let text = &tag[close + 1..];
            let end = text.find('<')?;
            return Some(text[..end].trim().to_owned());
        }
        from = at + 1;
    }
    None
}

/// The object name an href addresses, given the calendar's href prefix.
pub fn object_name(href: &str, calendar_href: &str) -> Option<String> {
    let path = match href.split_once("://") {
        Some((_, rest)) => &rest[rest.find('/')?..],
        None => href,
    };
    let tail = path.strip_prefix(calendar_href)?;
    if tail.is_empty() || tail.contains('/') {
        return None;
    }
    urlencoding::decode(tail).ok().map(|s| s.into_owned())
}

// ───────────────────────────── storage ─────────────────────────────

pub async fn store(pool: &PgPool, calendar: Uuid, name: &str, header: Option<&str>) {
    let r = match header {
        Some(h) => {
            sqlx::query(
                "INSERT INTO inplace.nc_calendar_object_headers (calendar_id, name, header)
                 VALUES ($1, $2, $3)
                 ON CONFLICT (calendar_id, name) DO UPDATE SET header = EXCLUDED.header",
            )
            .bind(calendar)
            .bind(name)
            .bind(h)
            .execute(pool)
            .await
        }
        None => forget(pool, calendar, name).await,
    };
    if let Err(e) = r {
        // The object itself is stored; only its header falls back to
        // upstream's, as before this layer kept it.
        tracing::warn!(target: "oxicloud::inplace", calendar = %calendar, name, error = %e,
            "calendar header not kept");
    }
}

pub async fn forget(
    pool: &PgPool,
    calendar: Uuid,
    name: &str,
) -> Result<sqlx::postgres::PgQueryResult, sqlx::Error> {
    sqlx::query(
        "DELETE FROM inplace.nc_calendar_object_headers WHERE calendar_id = $1 AND name = $2",
    )
    .bind(calendar)
    .bind(name)
    .execute(pool)
    .await
}

pub async fn load(pool: &PgPool, calendar: Uuid, names: &[String]) -> HashMap<String, String> {
    if names.is_empty() {
        return HashMap::new();
    }
    sqlx::query_as::<_, (String, String)>(
        "SELECT name, header FROM inplace.nc_calendar_object_headers
          WHERE calendar_id = $1 AND name = ANY($2)",
    )
    .bind(calendar)
    .bind(names)
    .fetch_all(pool)
    .await
    .map(|rows| rows.into_iter().collect())
    .unwrap_or_else(|e| {
        tracing::warn!(target: "oxicloud::inplace", calendar = %calendar, error = %e,
            "calendar headers not loaded; upstream's header is served");
        HashMap::new()
    })
}

/// Every object name a multistatus addresses under `calendar_href`.
pub fn names_in(xml: &str, calendar_href: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = xml;
    while let Some(at) = find_response_start(rest) {
        rest = &rest[at..];
        let end = find_response_end(rest).unwrap_or(rest.len());
        if let Some(n) = href_of(&rest[..end]).and_then(|h| object_name(&h, calendar_href)) {
            out.push(n);
        }
        rest = &rest[end..];
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const CLIENT: &str = "BEGIN:VCALENDAR\nVERSION:2.0\nPRODID:-//nc-compat//EN\nX-WR-CALNAME:Home\nBEGIN:VEVENT\nUID:1\nEND:VEVENT\nEND:VCALENDAR\n";

    #[test]
    fn captures_the_lines_before_the_first_component() {
        assert_eq!(
            capture(CLIENT.as_bytes()).unwrap(),
            "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//nc-compat//EN\r\nX-WR-CALNAME:Home\r\n"
        );
        let named = CLIENT.replace("X-WR-CALNAME:Home", "äöü:€");
        assert!(capture(named.as_bytes()).unwrap().ends_with("äöü:€\r\n"));
        assert_eq!(capture(UPSTREAM_HEADER.as_bytes()), None);
        assert_eq!(capture(b"BEGIN:VCARD\nEND:VCARD"), None);
    }

    #[test]
    fn restores_a_get_body() {
        let body = format!("{UPSTREAM_HEADER}BEGIN:VEVENT\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n");
        let h = capture(CLIENT.as_bytes()).unwrap();
        assert!(
            restore_body(&body, &h)
                .unwrap()
                .contains("PRODID:-//nc-compat//EN")
        );
    }

    /// Each response gets its own object's header, and only that one.
    #[test]
    fn restores_per_response_in_a_multistatus() {
        let cal = "/remote.php/dav/calendars/bob/personal/";
        let resp = |name: &str| {
            format!(
                "<d:response><d:href>{cal}{name}</d:href><d:propstat><d:prop>\
                 <cal:calendar-data>{UPSTREAM_HEADER}BEGIN:VEVENT\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n\
                 </cal:calendar-data></d:prop></d:propstat></d:response>"
            )
        };
        let xml = format!(
            "<d:multistatus>{}{}</d:multistatus>",
            resp("a.ics"),
            resp("b%20c.ics")
        );
        assert_eq!(names_in(&xml, cal), ["a.ics", "b c.ics"]);
        let headers: HashMap<String, String> = [(
            "b c.ics".to_owned(),
            "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//x&y//EN\r\n".to_owned(),
        )]
        .into();
        let out = restore_multistatus(&xml, &headers, |h| object_name(h, cal));
        assert_eq!(
            out.matches("PRODID:-//Enoiko//NONSGML Calendar//EN")
                .count(),
            1
        );
        assert!(out.contains("PRODID:-//x&amp;y//EN"));
        assert!(out.find("x&amp;y").unwrap() > out.find("b%20c.ics").unwrap());
    }

    #[test]
    fn object_names_come_from_hrefs_under_the_calendar() {
        let cal = "/remote.php/dav/calendars/bob/personal/";
        assert_eq!(
            object_name("https://h/remote.php/dav/calendars/bob/personal/e.ics", cal).as_deref(),
            Some("e.ics")
        );
        assert_eq!(
            object_name("/remote.php/dav/calendars/bob/personal/", cal),
            None
        );
        assert_eq!(
            object_name("/remote.php/dav/calendars/bob/other/e.ics", cal),
            None
        );
    }
}
