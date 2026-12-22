//! Subscribed web calendars (`webcal://…`): fetch the feed, keep its events.
//!
//! A subscription is an Enoiko calendar whose content comes from an address.
//! So it shows in Enoiko's own calendar, and a client that asks for the cached
//! copy (`super::dav::calendars`) syncs it like any other. A refresh writes
//! only what changed in the feed and removes what left it.
//!
//! The address comes from a user and the server fetches it, so the fetch must
//! not become a way into the server's own network: only public addresses are
//! connected to, checked on the resolved address of every hop. An operator
//! with a feed on the local network sets
//! `ENOIKO_NEXTCLOUD_ALLOW_LOCAL_FEEDS=true` (Nextcloud's
//! `allow_local_remote_servers`).
//!
//! Decision: `inplace/docs/decisions/nc-calendar-subscriptions.md`.

use std::collections::{BTreeMap, HashMap};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use chrono::{DateTime, Utc};
use reqwest::dns::{Addrs, Name, Resolve, Resolving};
use reqwest::{Client, Url, redirect};
use sqlx::PgPool;
use uuid::Uuid;

use crate::application::dtos::calendar_dto::CreateEventICalDto;
use crate::application::ports::calendar_ports::CalendarUseCase;
use crate::common::di::AppState;

/// The largest feed taken. A feed of many years of events is a few megabytes.
const MAX_FEED: usize = 32 * 1024 * 1024;
const TIMEOUT: Duration = Duration::from_secs(60);
const MAX_REDIRECTS: usize = 5;
/// Nextcloud's default when neither the client nor the operator says more.
const DEFAULT_RATE: chrono::Duration = chrono::Duration::days(1);
const MIN_RATE: chrono::Duration = chrono::Duration::minutes(15);
const MAX_RATE: chrono::Duration = chrono::Duration::days(30);
/// Feeds refreshed at the same time.
const PARALLEL: usize = 4;

#[derive(Debug, Clone, Default, sqlx::FromRow)]
pub struct Subscription {
    pub source: String,
    pub refresh_rate: Option<String>,
    pub calendar_order: i32,
    pub strip_todos: Option<bool>,
    pub strip_alarms: Option<bool>,
    pub strip_attachments: Option<bool>,
    #[sqlx(default)]
    pub modified_at: DateTime<Utc>,
}

const COLUMNS: &str = "source, refresh_rate, calendar_order, strip_todos, strip_alarms, \
                       strip_attachments, modified_at";

/// The subscriptions among the calendars `owner` owns.
pub async fn of(pool: &PgPool, owner: Uuid) -> Result<HashMap<Uuid, Subscription>, sqlx::Error> {
    #[derive(sqlx::FromRow)]
    struct Row {
        calendar_id: Uuid,
        #[sqlx(flatten)]
        s: Subscription,
    }
    let rows: Vec<Row> = sqlx::query_as(&format!(
        "SELECT s.calendar_id, {COLUMNS} FROM inplace.nc_subscriptions s
           JOIN caldav.calendars c ON c.id = s.calendar_id WHERE c.owner_id = $1"
    ))
    .bind(owner)
    .fetch_all(pool)
    .await?;
    Ok(rows.into_iter().map(|r| (r.calendar_id, r.s)).collect())
}

/// Write a subscription's settings; it is refreshed at the next opportunity.
pub async fn save(pool: &PgPool, calendar: Uuid, s: &Subscription) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO inplace.nc_subscriptions
                (calendar_id, source, refresh_rate, calendar_order, strip_todos, strip_alarms,
                 strip_attachments)
         VALUES ($1, $2, $3, $4, $5, $6, $7)
         ON CONFLICT (calendar_id) DO UPDATE SET
                source = EXCLUDED.source, refresh_rate = EXCLUDED.refresh_rate,
                calendar_order = EXCLUDED.calendar_order, strip_todos = EXCLUDED.strip_todos,
                strip_alarms = EXCLUDED.strip_alarms,
                strip_attachments = EXCLUDED.strip_attachments,
                modified_at = now(), next_refresh_at = now()",
    )
    .bind(calendar)
    .bind(&s.source)
    .bind(&s.refresh_rate)
    .bind(s.calendar_order)
    .bind(s.strip_todos)
    .bind(s.strip_alarms)
    .bind(s.strip_attachments)
    .execute(pool)
    .await?;
    Ok(())
}

// ───────────────────────────── refreshing ──────────────────────────

/// Refresh every subscription whose time has come.
pub(super) async fn refresh_due(state: &AppState, pool: &PgPool) -> Result<(), sqlx::Error> {
    use futures::StreamExt;
    let due: Vec<Uuid> = sqlx::query_scalar(
        "SELECT calendar_id FROM inplace.nc_subscriptions
          WHERE next_refresh_at <= now() ORDER BY next_refresh_at LIMIT 200",
    )
    .fetch_all(pool)
    .await?;
    futures::stream::iter(due)
        .for_each_concurrent(PARALLEL, |id| refresh(state, pool, id))
        .await;
    Ok(())
}

/// Refresh one subscription, unless somebody else just does.
pub async fn refresh(state: &AppState, pool: &PgPool, calendar: Uuid) {
    // Taking the turn and setting the next one is one statement, so two
    // servers never refresh the same calendar at once.
    let s: Option<Subscription> = match sqlx::query_as(&format!(
        "UPDATE inplace.nc_subscriptions SET next_refresh_at = now() + interval '1 hour'
          WHERE calendar_id = $1 AND next_refresh_at <= now() RETURNING {COLUMNS}"
    ))
    .bind(calendar)
    .fetch_optional(pool)
    .await
    {
        Ok(s) => s,
        Err(e) => {
            tracing::warn!(target: "oxicloud::inplace", error = %e, "subscription not read");
            return;
        }
    };
    let Some(s) = s else { return };
    let result = async {
        let feed = fetch(&s.source).await?;
        let objects = split(&feed, &s)?;
        store(state, pool, calendar, objects).await
    }
    .await;
    // After an error: in an hour (set above), or at the usual rate when
    // that is sooner. The events of the last good refresh stay.
    let (error, next) = match &result {
        Ok(()) => (None, rate(&s)),
        Err(e) => {
            tracing::warn!(target: "oxicloud::inplace", calendar_id = %calendar, error = %e,
                "calendar subscription not refreshed");
            (Some(e.as_str()), rate(&s).min(chrono::Duration::hours(1)))
        }
    };
    // Not when its settings were changed meanwhile: that asked for another.
    let done = sqlx::query(
        "UPDATE inplace.nc_subscriptions SET last_error = $2, next_refresh_at = $3
          WHERE calendar_id = $1 AND modified_at = $4",
    )
    .bind(calendar)
    .bind(error)
    .bind(Utc::now() + next)
    .bind(s.modified_at)
    .execute(pool)
    .await;
    if let Err(e) = done {
        tracing::warn!(target: "oxicloud::inplace", error = %e, "subscription not updated");
    }
}

fn rate(s: &Subscription) -> chrono::Duration {
    s.refresh_rate
        .as_deref()
        .and_then(super::ical::parse_duration)
        .unwrap_or(DEFAULT_RATE)
        .clamp(MIN_RATE, MAX_RATE)
}

/// Bring the calendar to `objects` (UID → iCalendar text).
async fn store(
    state: &AppState,
    pool: &PgPool,
    calendar: Uuid,
    objects: BTreeMap<String, String>,
) -> Result<(), String> {
    let db = |e: sqlx::Error| format!("database: {e}");
    let service = state.calendar_use_case.as_ref().ok_or("no calendars")?;
    let owner: Option<Uuid> =
        sqlx::query_scalar("SELECT owner_id FROM caldav.calendars WHERE id = $1")
            .bind(calendar)
            .fetch_optional(pool)
            .await
            .map_err(db)?;
    let Some(owner) = owner else { return Ok(()) };
    let known: HashMap<String, String> = sqlx::query_as::<_, (String, String)>(
        "SELECT uid, hash FROM inplace.nc_subscription_objects WHERE calendar_id = $1",
    )
    .bind(calendar)
    .fetch_all(pool)
    .await
    .map_err(db)?
    .into_iter()
    .collect();

    let mut refused = 0;
    let id = calendar.to_string();
    for (uid, ical_data) in &objects {
        let hash = blake3::hash(ical_data.as_bytes()).to_hex().to_string();
        if known.get(uid) == Some(&hash) {
            continue;
        }
        let dto = CreateEventICalDto {
            calendar_id: id.clone(),
            ical_data: ical_data.clone(),
        };
        // One event Enoiko cannot read must not cost the rest of the feed.
        // It is remembered too, else every refresh would try it again.
        if let Err(e) = service.upsert_ical_objects(dto, owner).await {
            refused += 1;
            tracing::debug!(target: "oxicloud::inplace", calendar_id = %calendar, error = %e,
                "event of a subscription refused");
        }
        sqlx::query(
            "INSERT INTO inplace.nc_subscription_objects (calendar_id, uid, hash)
             VALUES ($1, $2, $3)
             ON CONFLICT (calendar_id, uid) DO UPDATE SET hash = EXCLUDED.hash",
        )
        .bind(calendar)
        .bind(uid)
        .bind(&hash)
        .execute(pool)
        .await
        .map_err(db)?;
    }
    if refused > 0 {
        tracing::warn!(target: "oxicloud::inplace", calendar_id = %calendar, refused,
            "some events of a calendar subscription could not be read");
    }
    for uid in known.keys().filter(|u| !objects.contains_key(*u)) {
        if let Some(object) = service
            .get_object_by_ical_uid(&id, uid, owner)
            .await
            .map_err(|e| e.to_string())?
        {
            service
                .delete_object(&object, owner)
                .await
                .map_err(|e| e.to_string())?;
        }
        sqlx::query(
            "DELETE FROM inplace.nc_subscription_objects WHERE calendar_id = $1 AND uid = $2",
        )
        .bind(calendar)
        .bind(uid)
        .execute(pool)
        .await
        .map_err(db)?;
    }
    Ok(())
}

// ───────────────────────────── the feed ────────────────────────────

/// Cut a feed into one iCalendar text per UID, without what the
/// subscription strips. Works on lines, so everything else stays as sent.
fn split(feed: &str, s: &Subscription) -> Result<BTreeMap<String, String>, String> {
    // Like Nextcloud, strip unless told not to.
    let strip_todos = s.strip_todos.unwrap_or(true);
    let strip_alarms = s.strip_alarms.unwrap_or(true);
    let strip_attachments = s.strip_attachments.unwrap_or(true);

    let mut zones: BTreeMap<String, String> = BTreeMap::new();
    let mut parts: BTreeMap<String, String> = BTreeMap::new();
    let mut stack: Vec<String> = Vec::new();
    let mut seen_calendar = false;
    // The component being read, its UID or TZID, and how deep an alarm is.
    let mut text = String::new();
    let mut id = String::new();
    let mut skip_from: Option<usize> = None;

    for line in content_lines(feed) {
        let name = property(&line);
        let value = || line.split_once(':').map_or("", |(_, v)| v).trim();
        match name.as_str() {
            "BEGIN" => {
                let component = value().to_ascii_uppercase();
                if stack.is_empty() {
                    if component != "VCALENDAR" {
                        return Err("not a calendar".into());
                    }
                    seen_calendar = true;
                } else if stack.len() == 1 {
                    text.clear();
                    id.clear();
                }
                if component == "VALARM" && strip_alarms && skip_from.is_none() {
                    skip_from = Some(stack.len());
                }
                stack.push(component);
            }
            "END" => {
                let component = stack.pop().ok_or("calendar ends before it begins")?;
                if component != value().to_ascii_uppercase() {
                    return Err("calendar is cut short or damaged".into());
                }
                if skip_from == Some(stack.len()) {
                    skip_from = None;
                    continue;
                }
                if stack.len() == 1 {
                    push_line(&mut text, &line);
                    match component.as_str() {
                        "VTIMEZONE" => {
                            zones.insert(id.clone(), text.clone());
                        }
                        "VEVENT" | "VTODO" if component == "VEVENT" || !strip_todos => {
                            if id.is_empty() {
                                id = format!(
                                    "{}@feed",
                                    &blake3::hash(text.as_bytes()).to_hex()[..32]
                                );
                                let at = text.find('\n').map_or(text.len(), |i| i + 1);
                                text.insert_str(at, &format!("UID:{id}\r\n"));
                            }
                            parts.entry(id.clone()).or_default().push_str(&text);
                        }
                        _ => {}
                    }
                    continue;
                }
            }
            "UID" if stack.len() == 2 => id = value().to_owned(),
            "TZID" if stack.len() == 2 && stack[1] == "VTIMEZONE" => id = value().to_owned(),
            "ATTACH" if strip_attachments => continue,
            _ => {}
        }
        if stack.len() >= 2 && skip_from.is_none() {
            push_line(&mut text, &line);
        }
    }
    if !seen_calendar {
        return Err("not a calendar".into());
    }
    if !stack.is_empty() {
        // Taking half a feed for the whole would delete the other half.
        return Err("calendar is cut short or damaged".into());
    }

    Ok(parts
        .into_iter()
        .map(|(uid, components)| {
            let mut out = String::from(
                "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//Enoiko//Subscription//EN\r\n",
            );
            for (tzid, zone) in &zones {
                if uses_zone(&components, tzid) {
                    out.push_str(zone);
                }
            }
            out.push_str(&components);
            out.push_str("END:VCALENDAR\r\n");
            (uid, out)
        })
        .collect())
}

fn uses_zone(components: &str, tzid: &str) -> bool {
    components.contains(&format!("TZID={tzid}")) || components.contains(&format!("TZID=\"{tzid}\""))
}

/// The feed's lines with folded ones joined.
fn content_lines(feed: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for raw in feed.trim_start_matches('\u{feff}').split('\n') {
        let raw = raw.strip_suffix('\r').unwrap_or(raw);
        match (raw.strip_prefix([' ', '\t']), out.last_mut()) {
            (Some(more), Some(last)) => last.push_str(more),
            _ if raw.trim().is_empty() => {}
            _ => out.push(raw.to_owned()),
        }
    }
    out
}

/// Append a line, folded at 75 octets as RFC 5545 asks.
fn push_line(out: &mut String, line: &str) {
    let mut width = 0;
    for c in line.chars() {
        if width + c.len_utf8() > 74 {
            out.push_str("\r\n ");
            width = 1;
        }
        out.push(c);
        width += c.len_utf8();
    }
    out.push_str("\r\n");
}

/// A line's property name, upper case.
fn property(line: &str) -> String {
    let end = line.find([':', ';']).unwrap_or(line.len());
    line[..end].trim().to_ascii_uppercase()
}

// ───────────────────────────── the network ─────────────────────────

fn local_allowed() -> bool {
    static ALLOWED: OnceLock<bool> = OnceLock::new();
    *ALLOWED.get_or_init(|| {
        std::env::var("ENOIKO_NEXTCLOUD_ALLOW_LOCAL_FEEDS").is_ok_and(|v| v == "true" || v == "1")
    })
}

/// Whether an address is on the public internet.
fn is_public(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_public_v4(v4),
        IpAddr::V6(v6) => is_public_v6(v6),
    }
}

fn is_public_v4(ip: Ipv4Addr) -> bool {
    let [a, b, c, _] = ip.octets();
    !(a == 0
        || a == 10
        || a == 127
        || a >= 224 // multicast, reserved, broadcast
        || (a == 100 && (64..128).contains(&b)) // carrier-grade NAT
        || (a == 169 && b == 254)
        || (a == 172 && (16..32).contains(&b))
        || (a == 192 && b == 168)
        || (a == 192 && b == 0 && (c == 0 || c == 2))
        || (a == 198 && (b == 18 || b == 19 || (b == 51 && c == 100)))
        || (a == 203 && b == 0 && c == 113))
}

fn is_public_v6(ip: Ipv6Addr) -> bool {
    let s = ip.segments();
    let embedded = |hi: u16, lo: u16| {
        let ([a, b], [c, d]) = (hi.to_be_bytes(), lo.to_be_bytes());
        is_public_v4(Ipv4Addr::new(a, b, c, d))
    };
    match s {
        // IPv4 in IPv6 clothes: mapped, NAT64, 6to4.
        [0, 0, 0, 0, 0, 0xffff, hi, lo] | [0x64, 0xff9b, 0, 0, 0, 0, hi, lo] => embedded(hi, lo),
        [0x2002, hi, lo, ..] => embedded(hi, lo),
        // Documentation, and Teredo and other special blocks in 2001::/23.
        [0x2001, b, ..] if b < 0x200 || b == 0xdb8 => false,
        // Only 2000::/3 is global unicast.
        _ => s[0] & 0xe000 == 0x2000,
    }
}

/// Resolves names, and forgets addresses that are not public. Checking here
/// rather than before the request leaves no gap in which a name could be
/// pointed elsewhere.
struct PublicOnly;

impl Resolve for PublicOnly {
    fn resolve(&self, name: Name) -> Resolving {
        Box::pin(async move {
            let found = tokio::net::lookup_host((name.as_str(), 0)).await?;
            let allowed: Vec<SocketAddr> = found
                .filter(|a| local_allowed() || is_public(a.ip()))
                .collect();
            if allowed.is_empty() {
                return Err("no public address".into());
            }
            Ok(Box::new(allowed.into_iter()) as Addrs)
        })
    }
}

/// An address given as a number never reaches the resolver.
fn permitted(url: &Url) -> bool {
    let host_ok = match url.host() {
        Some(url::Host::Ipv4(ip)) => local_allowed() || is_public(ip.into()),
        Some(url::Host::Ipv6(ip)) => local_allowed() || is_public(ip.into()),
        Some(url::Host::Domain(_)) => true,
        None => false,
    };
    host_ok && matches!(url.scheme(), "http" | "https")
}

/// `webcal` is `https`, as Nextcloud reads it.
fn feed_url(source: &str) -> Option<Url> {
    let source = source.trim();
    let url = match source.split_once("://") {
        Some((s, rest))
            if s.eq_ignore_ascii_case("webcal") || s.eq_ignore_ascii_case("webcals") =>
        {
            Url::parse(&format!("https://{rest}"))
        }
        _ => Url::parse(source),
    };
    url.ok().filter(permitted)
}

fn client() -> Result<&'static Client, String> {
    static CLIENT: OnceLock<Result<Client, String>> = OnceLock::new();
    CLIENT
        .get_or_init(|| {
            Client::builder()
                .timeout(TIMEOUT)
                // A proxy would resolve names itself, past the check.
                .no_proxy()
                .dns_resolver(Arc::new(PublicOnly))
                .redirect(redirect::Policy::custom(|hop| {
                    if hop.previous().len() > MAX_REDIRECTS {
                        hop.error("too many redirects")
                    } else if permitted(hop.url()) {
                        hop.follow()
                    } else {
                        hop.error("redirected to an address that is not allowed")
                    }
                }))
                .user_agent("Enoiko")
                .build()
                .map_err(|e| e.to_string())
        })
        .as_ref()
        .map_err(Clone::clone)
}

async fn fetch(source: &str) -> Result<String, String> {
    let url = feed_url(source).ok_or("its address is not allowed")?;
    // The address may carry a password or a secret token: not into the log.
    let shown = |e: reqwest::Error| {
        let e = e.without_url();
        let cause = std::error::Error::source(&e).map_or(String::new(), |c| format!(": {c}"));
        format!("{e}{cause}")
    };
    let mut answer = client()?
        .get(url)
        .header(reqwest::header::ACCEPT, "text/calendar")
        .send()
        .await
        .and_then(reqwest::Response::error_for_status)
        .map_err(shown)?;
    let mut body = Vec::new();
    while let Some(chunk) = answer.chunk().await.map_err(shown)? {
        if body.len() + chunk.len() > MAX_FEED {
            return Err("larger than 32 MiB".into());
        }
        body.extend_from_slice(&chunk);
    }
    Ok(String::from_utf8_lossy(&body).into_owned())
}

/// A `subscribed-strip-*` property as a setting.
pub fn flag(value: Option<&str>) -> Option<bool> {
    // An empty element means yes; `0` and `false` mean no.
    value.map(|v| !matches!(v.trim(), "0" | "false"))
}

#[cfg(test)]
mod tests {
    use super::*;

    const FEED: &str = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:x\r\nX-WR-CALNAME:Feed\r\n\
        BEGIN:VTIMEZONE\r\nTZID:Europe/Berlin\r\nBEGIN:STANDARD\r\nDTSTART:19701025T030000\r\n\
        TZOFFSETFROM:+0200\r\nTZOFFSETTO:+0100\r\nEND:STANDARD\r\nEND:VTIMEZONE\r\n\
        BEGIN:VEVENT\r\nUID:one\r\nDTSTART;TZID=Europe/Berlin:20260310T090000\r\nSUMMARY:On\r\n e\r\n\
        ATTACH:http://x/a\r\nBEGIN:VALARM\r\nACTION:DISPLAY\r\nTRIGGER:-PT5M\r\nEND:VALARM\r\nEND:VEVENT\r\n\
        BEGIN:VEVENT\r\nUID:rec\r\nDTSTART:20260311T090000Z\r\nRRULE:FREQ=DAILY;COUNT=3\r\nEND:VEVENT\r\n\
        BEGIN:VEVENT\r\nUID:rec\r\nRECURRENCE-ID:20260312T090000Z\r\nDTSTART:20260312T110000Z\r\nEND:VEVENT\r\n\
        BEGIN:VEVENT\r\nDTSTART:20260313T090000Z\r\nSUMMARY:No id\r\nEND:VEVENT\r\n\
        BEGIN:VTODO\r\nUID:todo\r\nSUMMARY:Do\r\nEND:VTODO\r\nEND:VCALENDAR\r\n";

    #[test]
    fn a_feed_becomes_one_object_per_uid() {
        let got = split(FEED, &Subscription::default()).unwrap();
        assert_eq!(got.len(), 3, "{got:?}");
        let one = &got["one"];
        assert!(one.contains("SUMMARY:One\r\n"), "{one}");
        assert!(one.contains("BEGIN:VTIMEZONE"), "its time zone comes along");
        assert!(!one.contains("VALARM") && !one.contains("TRIGGER") && !one.contains("ATTACH"));
        assert_eq!(got["rec"].matches("BEGIN:VEVENT").count(), 2);
        assert!(!got["rec"].contains("VTIMEZONE"));
        let unnamed = got.keys().find(|k| k.ends_with("@feed")).unwrap();
        assert!(got[unnamed].contains(&format!("BEGIN:VEVENT\r\nUID:{unnamed}\r\n")));
        // The same feed gives the same made-up UID, or every refresh would
        // replace the event.
        assert_eq!(split(FEED, &Subscription::default()).unwrap(), got);
    }

    #[test]
    fn stripping_can_be_switched_off() {
        let keep = Subscription {
            strip_todos: Some(false),
            strip_alarms: Some(false),
            strip_attachments: Some(false),
            ..Default::default()
        };
        let got = split(FEED, &keep).unwrap();
        assert!(got.contains_key("todo"));
        assert!(got["one"].contains("BEGIN:VALARM") && got["one"].contains("ATTACH"));
    }

    // Half a feed taken for the whole would delete the other half's events.
    #[test]
    fn a_broken_feed_is_refused() {
        let s = Subscription::default();
        for bad in [
            "",
            "<html></html>",
            "BEGIN:VEVENT\r\nEND:VEVENT",
            &FEED[..FEED.len() - 60],
        ] {
            assert!(split(bad, &s).is_err(), "{bad:?}");
        }
        assert!(
            split("BEGIN:VCALENDAR\r\nEND:VCALENDAR", &s)
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn long_lines_are_folded_without_losing_anything() {
        let line = format!("SUMMARY:{}", "ä🎉".repeat(60));
        let mut out = String::new();
        push_line(&mut out, &line);
        assert!(out.split("\r\n").all(|l| l.len() <= 75));
        assert_eq!(content_lines(&out), [line]);
    }

    // Security: the server must not be a way into its own network.
    #[test]
    fn only_public_addresses_are_fetched() {
        for local in [
            "127.0.0.1",
            "10.1.2.3",
            "172.16.0.1",
            "172.31.255.1",
            "192.168.1.1",
            "169.254.169.254",
            "100.64.0.1",
            "0.0.0.0",
            "224.0.0.1",
            "255.255.255.255",
            "::1",
            "::",
            "fe80::1",
            "fd00::1",
            "::ffff:127.0.0.1",
            "::ffff:10.0.0.1",
            "64:ff9b::a00:1",
            "2002:7f00:1::",
            "2001:db8::1",
            "ff02::1",
        ] {
            assert!(!is_public(local.parse().unwrap()), "{local}");
        }
        for public in [
            "1.1.1.1",
            "172.32.0.1",
            "100.128.0.1",
            "2606:4700::1111",
            "::ffff:8.8.8.8",
        ] {
            assert!(is_public(public.parse().unwrap()), "{public}");
        }
        for bad in [
            "http://127.0.0.1/x",
            "http://2130706433/",
            "http://[::1]/",
            "file:///etc/passwd",
            "ftp://a/b",
            "x",
        ] {
            assert!(feed_url(bad).is_none(), "{bad}");
        }
        assert_eq!(
            feed_url("webcal://a.example/b?c").unwrap().as_str(),
            "https://a.example/b?c"
        );
    }

    #[test]
    fn refresh_rates_stay_reasonable() {
        let rate_of = |r: Option<&str>| {
            rate(&Subscription {
                refresh_rate: r.map(str::to_owned),
                ..Default::default()
            })
        };
        assert_eq!(rate_of(None), DEFAULT_RATE);
        assert_eq!(rate_of(Some("PT4H")), chrono::Duration::hours(4));
        assert_eq!(rate_of(Some("PT1S")), MIN_RATE);
        assert_eq!(rate_of(Some("nonsense")), DEFAULT_RATE);
    }
}
