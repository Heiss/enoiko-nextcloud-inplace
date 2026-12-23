//! One rule: its conditions, what they accept, and how they match.
//!
//! The nine conditions of Nextcloud 35.0.4 with their operators, the values
//! they take and the messages for the ones they refuse, all measured on the
//! reference (`inplace/tests/nc-compat/test_flow.py`).

use std::collections::HashSet;
use std::net::IpAddr;

use chrono::{DateTime, NaiveTime, TimeZone, Utc};
use chrono_tz::Tz;
use fancy_regex::Regex;
use serde::{Deserialize, Serialize};

/// Where the classes of the conditions live in Nextcloud.
pub const CHECK_PREFIX: &str = "OCA\\WorkflowEngine\\Check\\";

/// How often a pattern may backtrack on one value: a rule is evaluated for
/// every upload, and a user may write one.
const BACKTRACK_LIMIT: usize = 100_000;
/// Longer values are refused.
const MAX_VALUE: usize = 2048;

/// One condition, as Nextcloud stores and sends it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Check {
    pub class: String,
    pub operator: String,
    pub value: String,
}

/// What a rule looks at: one change to one file or folder.
#[derive(Debug, Default)]
pub struct Subject<'a> {
    pub name: &'a str,
    pub mime: &'a str,
    pub size: i64,
    /// Tags of the item and of every folder above it.
    pub tags: HashSet<i64>,
    pub groups: &'a [String],
    pub at: DateTime<Utc>,
    /// Empty when the change did not come with a request.
    pub request: Request,
}

/// The request that made the change.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Request {
    pub ip: String,
    pub url: String,
    pub agent: String,
    /// The name a COPY gives to what it makes; empty for a copy by the web
    /// UI, whose names are not in the request line.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub copy_to: Option<String>,
}

impl Request {
    /// Whether it made the file `name` by copying one. What it copied along
    /// with a folder does not count, as on Nextcloud.
    pub fn copies(&self, name: &str) -> bool {
        self.copy_to
            .as_ref()
            .is_some_and(|to| to.is_empty() || to == name)
    }

    /// Where the copied file is: `/alice/files/a.txt`.
    pub fn copied_from(&self) -> Option<String> {
        let (_, path) = self.url.split_once("/remote.php/dav/files/")?;
        let path = urlencoding::decode(path).ok()?;
        let (uid, rest) = path.split_once('/')?;
        let from = format!("/{uid}/files/{rest}");
        (!from.contains("$(") && !from.contains('`')).then_some(from)
    }
}

/// A condition ready to match.
#[derive(Debug)]
pub struct Matcher {
    negate: bool,
    test: Test,
}

#[derive(Debug)]
enum Test {
    Text(Field, Text),
    /// In bytes.
    Below(i64),
    Above(i64),
    Tag(i64),
    Net(IpAddr, u8),
    Hours((NaiveTime, Tz), (NaiveTime, Tz)),
    Group(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Field {
    Name,
    Mime,
    Url,
    Agent,
}

#[derive(Debug)]
enum Text {
    Is(String),
    Matches(Box<Regex>),
}

impl Check {
    /// The class without its namespace: `FileName`.
    pub fn kind(&self) -> &str {
        self.class
            .trim_start_matches('\\')
            .strip_prefix(CHECK_PREFIX)
            .unwrap_or(&self.class)
    }

    /// The condition, or Nextcloud's words for what is wrong with it. That
    /// a tag or group exists is for the caller to check.
    pub fn compile(&self) -> Result<Matcher, &'static str> {
        const OPERATOR: &str = "The given operator is invalid";
        if self.value.len() > MAX_VALUE {
            return Err("The provided check value is too long");
        }
        let (negate, operator) = match self.operator.strip_prefix('!') {
            Some(rest) => (true, rest),
            None => (false, self.operator.as_str()),
        };
        let test = match (self.kind(), operator) {
            ("FileName", "is" | "matches") => self.text(Field::Name, operator)?,
            ("FileMimeType", "is" | "matches") => self.text(Field::Mime, operator)?,
            ("RequestURL", "is" | "matches") => self.text(Field::Url, operator)?,
            ("RequestUserAgent", "is" | "matches") => self.text(Field::Agent, operator)?,
            ("FileSize", "less") => Test::Below(bytes(&self.value)?),
            ("FileSize", "greater") => Test::Above(bytes(&self.value)?),
            ("FileSystemTags", "is") => Test::Tag(
                self.value
                    .parse()
                    .map_err(|_| "The given tag id is invalid")?,
            ),
            ("RequestRemoteAddress", "matchesIPv4") => net(&self.value, false)?,
            ("RequestRemoteAddress", "matchesIPv6") => net(&self.value, true)?,
            ("RequestTime", "in") => hours(&self.value)?,
            ("UserGroupMembership", "is") => Test::Group(self.value.clone()),
            (
                "FileName"
                | "FileMimeType"
                | "RequestURL"
                | "RequestUserAgent"
                | "FileSize"
                | "FileSystemTags"
                | "RequestRemoteAddress"
                | "RequestTime"
                | "UserGroupMembership",
                _,
            ) => return Err(OPERATOR),
            _ => return Err("The given check does not exist"),
        };
        Ok(Matcher { negate, test })
    }

    fn text(&self, field: Field, operator: &str) -> Result<Test, &'static str> {
        Ok(Test::Text(
            field,
            if operator == "matches" {
                Text::Matches(Box::new(
                    pattern(&self.value).ok_or("The given regular expression is invalid")?,
                ))
            } else {
                Text::Is(self.value.clone())
            },
        ))
    }
}

impl Matcher {
    pub fn matches(&self, s: &Subject<'_>) -> bool {
        self.test.holds(s) != self.negate
    }

    /// Whether it asks about the request, which has to be noted then.
    pub fn needs_request(&self) -> bool {
        matches!(
            self.test,
            Test::Text(Field::Url | Field::Agent, _) | Test::Net(..)
        )
    }

    pub fn needs_tags(&self) -> bool {
        matches!(self.test, Test::Tag(_))
    }

    pub fn needs_groups(&self) -> bool {
        matches!(self.test, Test::Group(_))
    }

    pub fn needs_size(&self) -> bool {
        matches!(self.test, Test::Below(_) | Test::Above(_))
    }
}

impl Test {
    fn holds(&self, s: &Subject<'_>) -> bool {
        match self {
            Test::Text(field, text) => {
                let actual = match field {
                    Field::Name => s.name,
                    Field::Mime => s.mime,
                    Field::Url => &s.request.url,
                    Field::Agent => &s.request.agent,
                };
                match text {
                    Text::Matches(re) => re.is_match(actual).unwrap_or(false),
                    Text::Is(value) => is(*field, value, actual),
                }
            }
            Test::Below(n) => s.size < *n,
            Test::Above(n) => s.size > *n,
            Test::Tag(id) => s.tags.contains(id),
            Test::Net(net, bits) => s
                .request
                .ip
                .parse::<IpAddr>()
                .is_ok_and(|ip| within(ip.to_canonical(), *net, *bits)),
            Test::Hours(start, end) => {
                let (start, end) = (today(s.at, start), today(s.at, end));
                if start <= end {
                    start <= s.at && s.at <= end
                } else {
                    s.at <= end || start <= s.at
                }
            }
            Test::Group(name) => s.groups.iter().any(|g| g == name),
        }
    }
}

/// `is`, with the names Nextcloud's rule editor offers for a kind of client.
fn is(field: Field, value: &str, actual: &str) -> bool {
    let agent = |products: &[&str]| {
        actual
            .strip_prefix("Mozilla/5.0 (")
            .and_then(|rest| rest.split_once(") "))
            .is_some_and(|(_, product)| products.iter().any(|p| product.starts_with(p)))
    };
    match (field, value) {
        (Field::Name, _) => actual.to_lowercase() == value.to_lowercase(),
        (Field::Url, "webdav") => {
            let path = actual
                .split_once("://")
                .and_then(|(_, rest)| rest.find('/').map(|at| &rest[at..]))
                .unwrap_or(actual);
            ["/remote.php/webdav", "/remote.php/dav/files/", "/webdav"]
                .iter()
                .any(|p| path.starts_with(p))
        }
        (Field::Agent, "android") => {
            actual.starts_with("Mozilla/5.0 (Android)")
                && agent(&["ownCloud-android/", "Nextcloud-android/"])
        }
        (Field::Agent, "ios") => {
            actual.starts_with("Mozilla/5.0 (iOS)") && agent(&["ownCloud-iOS/", "Nextcloud-iOS/"])
        }
        (Field::Agent, "desktop") => agent(&["mirall/", "csyncoC/"]),
        (Field::Agent, "mail") => agent(&["Nextcloud-Outlook v"]),
        _ => actual == value,
    }
}

/// `5 MB`, `1kb`: a whole number and a unit, 1024 to the next one.
fn bytes(value: &str) -> Result<i64, &'static str> {
    const INVALID: &str = "The given file size is invalid";
    let digits = value.bytes().take_while(u8::is_ascii_digit).count();
    let (number, unit) = value.split_at(digits);
    let number: i64 = number.parse().map_err(|_| INVALID)?;
    let unit = unit.strip_prefix(' ').unwrap_or(unit).to_ascii_uppercase();
    let power = ["B", "KB", "MB", "GB", "TB"]
        .iter()
        .position(|u| *u == unit)
        .ok_or(INVALID)?;
    Ok(number.saturating_mul(1 << (10 * power)))
}

/// `10.0.0.0/8`.
fn net(value: &str, v6: bool) -> Result<Test, &'static str> {
    let (address, bits) = value
        .split_once('/')
        .ok_or("The given IP range is invalid")?;
    let family = if v6 {
        "The given IP range is not valid for IPv6"
    } else {
        "The given IP range is not valid for IPv4"
    };
    let address: IpAddr = address.parse().map_err(|_| family)?;
    let bits: u8 = bits.parse().map_err(|_| family)?;
    // Nextcloud takes no /0 of the IPv4 addresses.
    if address.is_ipv6() != v6 || bits > if v6 { 128 } else { 32 } || (bits == 0 && !v6) {
        return Err(family);
    }
    Ok(Test::Net(address, bits))
}

fn within(ip: IpAddr, net: IpAddr, bits: u8) -> bool {
    let same = |a: u128, b: u128, width: u32| {
        (a ^ b)
            .checked_shr(width - u32::from(bits))
            .is_none_or(|rest| rest == 0)
    };
    match (ip, net) {
        (IpAddr::V4(a), IpAddr::V4(b)) => same(u32::from(a).into(), u32::from(b).into(), 32),
        (IpAddr::V6(a), IpAddr::V6(b)) => same(a.into(), b.into(), 128),
        _ => false,
    }
}

/// `["09:00 Europe/Berlin","18:00 Europe/Berlin"]`, spelled just like that.
fn hours(value: &str) -> Result<Test, &'static str> {
    const INVALID: &str = "The given time span is invalid";
    let (start, end) = value
        .strip_prefix("[\"")
        .and_then(|v| v.strip_suffix("\"]"))
        .and_then(|v| v.split_once("\",\""))
        .ok_or(INVALID)?;
    let split = |side: &str| -> Result<(NaiveTime, String), &'static str> {
        let (time, zone) = side.split_once(' ').ok_or(INVALID)?;
        if time.len() != 5 || !zone.contains('/') || zone.contains(['\\', '"']) {
            return Err(INVALID);
        }
        let time = NaiveTime::parse_from_str(time, "%H:%M").map_err(|_| INVALID)?;
        Ok((time, zone.to_owned()))
    };
    let (start, end) = (split(start)?, split(end)?);
    let zone = |name: &str, wrong| name.parse::<Tz>().map_err(|_| wrong);
    Ok(Test::Hours(
        (start.0, zone(&start.1, "The given start time is invalid")?),
        (end.0, zone(&end.1, "The given end time is invalid")?),
    ))
}

/// That time of the day `now` is in the zone.
fn today(now: DateTime<Utc>, (time, zone): &(NaiveTime, Tz)) -> DateTime<Utc> {
    let local = now.with_timezone(zone).date_naive().and_time(*time);
    // A time the clocks skip counts as if they had not been changed.
    zone.from_local_datetime(&local)
        .earliest()
        .map_or_else(|| Utc.from_utc_datetime(&local), |t| t.with_timezone(&Utc))
}

/// A pattern as PHP writes it: `/^IMG_\d+/i`, with any delimiter.
fn pattern(value: &str) -> Option<Regex> {
    let open = value.chars().next()?;
    if open.is_alphanumeric() || open.is_whitespace() || open == '\\' {
        return None;
    }
    let close = match open {
        '(' => ')',
        '[' => ']',
        '{' => '}',
        '<' => '>',
        c => c,
    };
    let rest = &value[open.len_utf8()..];
    let at = rest.rfind(close)?;
    let (body, flags) = (&rest[..at], &rest[at + close.len_utf8()..]);
    let mut inline = String::new();
    for flag in flags.chars() {
        match flag {
            'i' | 'm' | 's' | 'x' => inline.push(flag),
            // UTF-8, and `$` only at the very end: both are so here.
            'u' | 'D' => {}
            _ => return None,
        }
    }
    // Only the delimiter itself needs its escape taken off.
    let body = if open.is_ascii_punctuation() && !"()[]{}^$.*+?|".contains(open) {
        body.replace(&format!("\\{open}"), &open.to_string())
    } else {
        body.to_owned()
    };
    let source = if inline.is_empty() {
        body
    } else {
        format!("(?{inline}){body}")
    };
    fancy_regex::RegexBuilder::new(&source)
        .backtrack_limit(BACKTRACK_LIMIT)
        .build()
        .ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn check(kind: &str, operator: &str, value: &str) -> Result<Matcher, &'static str> {
        Check {
            class: format!("{CHECK_PREFIX}{kind}"),
            operator: operator.into(),
            value: value.into(),
        }
        .compile()
    }

    fn holds(kind: &str, operator: &str, value: &str, s: &Subject<'_>) -> bool {
        check(kind, operator, value).unwrap().matches(s)
    }

    #[test]
    fn names_ignore_case_and_patterns_are_phps() {
        let s = Subject {
            name: "a.txt",
            ..Default::default()
        };
        assert!(holds("FileName", "is", "A.TXT", &s));
        assert!(!holds("FileName", "!is", "a.txt", &s));
        for yes in ["/^a/", "~^A\\.(txt|md)$~i", "/(?=a)a/", "{t$}", "#\\.txt#u"] {
            assert!(holds("FileName", "matches", yes, &s), "{yes}");
        }
        assert!(!holds("FileName", "matches", "/A/", &s));
        for bad in ["", "abc", "/abc", "/abc/q", "/a/e", "/(/"] {
            assert_eq!(
                check("FileName", "matches", bad).unwrap_err(),
                "The given regular expression is invalid",
                "{bad}"
            );
        }
    }

    #[test]
    fn sizes_have_a_unit() {
        let s = Subject {
            size: 1024,
            ..Default::default()
        };
        assert!(!holds("FileSize", "greater", "1 KB", &s));
        assert!(holds("FileSize", "!less", "1kb", &s));
        assert!(holds("FileSize", "less", "1 MB", &s));
        for bad in ["5", "0.5 KB", " 5 B", "abc", "-1 B", ""] {
            assert!(check("FileSize", "less", bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn addresses_match_their_own_family() {
        let from = |ip: &str| Subject {
            request: Request {
                ip: ip.into(),
                ..Default::default()
            },
            ..Default::default()
        };
        assert!(holds(
            "RequestRemoteAddress",
            "matchesIPv4",
            "172.17.5.5/16",
            &from("172.17.0.1")
        ));
        assert!(holds(
            "RequestRemoteAddress",
            "matchesIPv4",
            "0.0.0.0/1",
            &from("::ffff:1.2.3.4")
        ));
        assert!(!holds(
            "RequestRemoteAddress",
            "matchesIPv4",
            "10.0.0.0/8",
            &from("172.17.0.1")
        ));
        assert!(holds(
            "RequestRemoteAddress",
            "matchesIPv6",
            "2001:db8::/32",
            &from("2001:db8::7")
        ));
        assert!(!holds(
            "RequestRemoteAddress",
            "matchesIPv6",
            "::/0",
            &from("172.17.0.1")
        ));
        assert!(holds(
            "RequestRemoteAddress",
            "!matchesIPv4",
            "0.0.0.0/1",
            &from("")
        ));
        for bad in ["1.2.3.4", "0.0.0.0/0", "1.2.3.4/33", "::/1", "zz/8"] {
            assert!(
                check("RequestRemoteAddress", "matchesIPv4", bad).is_err(),
                "{bad}"
            );
        }
    }

    #[test]
    fn hours_may_span_midnight_and_need_a_zone() {
        // 22:30 in Berlin.
        let s = Subject {
            at: Utc.with_ymd_and_hms(2026, 1, 5, 21, 30, 0).unwrap(),
            ..Default::default()
        };
        for (span, expected) in [
            ("[\"22:00 Europe/Berlin\",\"23:00 Europe/Berlin\"]", true),
            ("[\"22:00 Europe/Berlin\",\"06:00 Europe/Berlin\"]", true),
            ("[\"23:00 Europe/Berlin\",\"06:00 Europe/Berlin\"]", false),
            ("[\"21:00 Etc/UTC\",\"22:00 Etc/UTC\"]", true),
        ] {
            assert_eq!(holds("RequestTime", "in", span, &s), expected, "{span}");
        }
        for bad in [
            "x",
            "[\"22:00 UTC\",\"23:00 UTC\"]",
            "[\"22:00 Etc/UTC\", \"23:00 Etc/UTC\"]",
            "[\"9:00 Etc/UTC\",\"10:00 Etc/UTC\"]",
            "[\"25:00 Etc/UTC\",\"26:00 Etc/UTC\"]",
        ] {
            assert_eq!(
                check("RequestTime", "in", bad).unwrap_err(),
                "The given time span is invalid",
                "{bad}"
            );
        }
    }

    #[test]
    fn clients_and_webdav_go_by_their_names() {
        let with = |agent: &str, url: &str| Subject {
            request: Request {
                agent: agent.into(),
                url: url.into(),
                ..Default::default()
            },
            ..Default::default()
        };
        let agent = |value: &str, ua: &str| holds("RequestUserAgent", "is", value, &with(ua, ""));
        assert!(agent(
            "android",
            "Mozilla/5.0 (Android) Nextcloud-android/3.29.0"
        ));
        assert!(!agent("android", "Mozilla/5.0 (Android) Nextcloud-Talk v1"));
        assert!(agent("ios", "Mozilla/5.0 (iOS) Nextcloud-iOS/4.0"));
        assert!(agent(
            "desktop",
            "Mozilla/5.0 (Linux) mirall/33.0.1git (Nextcloud, ubuntu)"
        ));
        assert!(!agent("desktop", "mirall/3.1"));
        assert!(agent("curl/8", "curl/8"));
        let url = |u: &str| holds("RequestURL", "is", "webdav", &with("", u));
        assert!(url("https://cloud.example/remote.php/dav/files/a/b.txt"));
        assert!(url("https://cloud.example/remote.php/webdav/b.txt"));
        assert!(!url(
            "https://cloud.example/remote.php/dav/uploads/a/1/.file"
        ));
    }

    #[test]
    fn unknown_operators_are_refused() {
        for kind in ["FileName", "FileSize", "RequestTime", "UserGroupMembership"] {
            assert_eq!(
                check(kind, "foo", "x").unwrap_err(),
                "The given operator is invalid"
            );
        }
        assert!(check("Nope", "is", "x").is_err());
    }
}
