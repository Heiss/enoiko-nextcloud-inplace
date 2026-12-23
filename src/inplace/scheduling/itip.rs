//! What a changed event has to tell other people, and what such a message
//! does to their copy (RFC 5546, RFC 6638). Nothing here reads or sends.
//!
//! The organizer's change is an invitation, an update or a cancellation for
//! each attendee; an attendee's change of their answer is a reply to the
//! organizer. Measured on the reference, see the decision
//! `nc-invitations.md`.

use std::collections::{HashMap, HashSet};

use chrono::{NaiveDate, NaiveDateTime};

use super::ics::{Line, Part};

/// More exceptions a series does not get by people's answers.
const MOST_EXCEPTIONS: usize = 500;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Method {
    Request,
    Cancel,
    Reply,
}

impl Method {
    pub fn name(self) -> &'static str {
        match self {
            Method::Request => "REQUEST",
            Method::Cancel => "CANCEL",
            Method::Reply => "REPLY",
        }
    }
}

/// An attendee's answer, for one occurrence or the whole series.
#[derive(Clone, Debug, PartialEq)]
pub struct Answer {
    pub occurrence: Option<Line>,
    pub status: String,
}

#[derive(Clone, Debug)]
pub struct Message {
    pub method: Method,
    /// The organizer's or the attendee's line.
    pub to: Line,
    /// The one of the sender.
    pub from: Line,
    /// What goes out, with its `METHOD`.
    pub object: Part,
    /// Worth a mail: new for them, or something they would want to know.
    pub important: bool,
    /// The recipient did not have the event so far.
    pub new: bool,
    /// Of a reply.
    pub answers: Vec<Answer>,
}

pub fn organizer(object: &Part) -> Option<&Line> {
    object.events().find_map(|e| e.line("ORGANIZER"))
}

fn attendee<'a>(event: &'a Part, who: &str) -> Option<&'a Line> {
    event.all("ATTENDEE").find(|l| l.who() == who)
}

/// Whether the server is to tell them, not the calendar program.
fn by_server(line: &Line) -> bool {
    line.param("SCHEDULE-AGENT")
        .is_none_or(|a| a.eq_ignore_ascii_case("SERVER"))
}

/// The messages of a change from `old` to `new` in the calendar of somebody
/// with the addresses `own`. `stamp` is now, as a `DTSTAMP`.
pub fn messages(
    old: Option<&Part>,
    new: Option<&Part>,
    own: &HashSet<String>,
    stamp: &str,
) -> Vec<Message> {
    let of = |object: Option<&Part>| object.and_then(organizer).cloned();
    let (before, after) = (of(old), of(new));
    let Some(lead) = after.clone().or_else(|| before.clone()) else {
        return Vec::new();
    };
    if !by_server(&lead) {
        return Vec::new();
    }
    if own.contains(&lead.who()) {
        // An event taken over from somebody else was not ours to change.
        let old = old.filter(|_| before.is_some_and(|b| own.contains(&b.who())));
        invitations(old, new.filter(|_| after.is_some()), &lead, own, stamp)
    } else {
        reply(old, new, &lead, own, stamp).into_iter().collect()
    }
}

fn invitations(
    old: Option<&Part>,
    new: Option<&Part>,
    lead: &Line,
    own: &HashSet<String>,
    stamp: &str,
) -> Vec<Message> {
    let mut people: Vec<Line> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for line in [new, old]
        .into_iter()
        .flatten()
        .flat_map(|o| o.events().flat_map(|e| e.all("ATTENDEE")))
    {
        if !own.contains(&line.who()) && seen.insert(line.who()) {
            people.push(line.clone());
        }
    }
    let mut out = Vec::new();
    for to in people.into_iter().filter(by_server) {
        let who = to.who();
        let before = old.and_then(|o| request(o, &who, stamp));
        let now = new.and_then(|o| request(o, &who, stamp));
        let forced = to
            .param("SCHEDULE-FORCE-SEND")
            .is_some_and(|f| f.eq_ignore_ascii_case("REQUEST"));
        let (method, object, important, first) = match (before, now) {
            (Some(before), None) if !is_cancelled(&before) => {
                let object = cancel(&before, new, &who, stamp);
                (Method::Cancel, object, true, false)
            }
            (Some(before), Some(now)) => {
                if !forced && same(&before, &now) {
                    continue;
                }
                let important = forced || gist(&before) != gist(&now);
                if is_cancelled(&now) && !is_cancelled(&before) {
                    (
                        Method::Cancel,
                        with_method(now, Method::Cancel),
                        true,
                        false,
                    )
                } else {
                    (Method::Request, now, important, false)
                }
            }
            (None, Some(now)) if !is_cancelled(&now) => (Method::Request, now, true, true),
            _ => continue,
        };
        out.push(Message {
            method,
            to,
            from: lead.clone(),
            object,
            important,
            new: first,
            answers: Vec::new(),
        });
    }
    out
}

fn is_cancelled(object: &Part) -> bool {
    object.events().all(|e| {
        e.value("STATUS")
            .is_some_and(|s| s.eq_ignore_ascii_case("CANCELLED"))
    })
}

fn with_method(mut object: Part, method: Method) -> Part {
    object.set(Line::new("METHOD", method.name()));
    object
}

/// The event as `who` is to get it: the parts of the series they are invited
/// to, without what is the organizer's own. `None`: they are not invited.
fn request(object: &Part, who: &str, stamp: &str) -> Option<Part> {
    let mut left_out: Vec<Line> = Vec::new();
    let mut out = Part {
        name: object.name.clone(),
        lines: object.lines.clone(),
        parts: Vec::new(),
    };
    for part in &object.parts {
        if part.name == "VTIMEZONE" {
            out.parts.push(part.clone());
        }
        if part.name != "VEVENT" {
            continue;
        }
        if attendee(part, who).is_none() {
            left_out.extend(part.line("RECURRENCE-ID").cloned());
            continue;
        }
        let mut event = part.clone();
        event.parts.retain(|p| p.name != "VALARM");
        for line in &mut event.lines {
            if matches!(line.name.as_str(), "ATTENDEE" | "ORGANIZER") {
                line.params.retain(|(k, _)| !k.starts_with("SCHEDULE-"));
            }
        }
        if event.line("DTSTAMP").is_none() {
            event.lines.push(Line::new("DTSTAMP", stamp));
        }
        if event.line("SEQUENCE").is_none() {
            event.lines.push(Line::new("SEQUENCE", "0"));
        }
        out.parts.push(event);
    }
    out.events().next()?;
    // Occurrences somebody is not invited to are none of theirs.
    if let Some(series) = out.events_mut().find(|e| e.occurrence().is_none()) {
        for mut line in left_out {
            line.name = "EXDATE".to_owned();
            line.drop_param("RANGE");
            series.lines.push(line);
        }
    }
    Some(with_method(out, Method::Request))
}

fn cancel(before: &Part, new: Option<&Part>, who: &str, stamp: &str) -> Part {
    let latest = new.and_then(|n| {
        n.events()
            .filter_map(|e| e.value("SEQUENCE")?.parse::<u32>().ok())
            .max()
    });
    let mut out = before.clone();
    for event in out.events_mut() {
        let next = event
            .value("SEQUENCE")
            .and_then(|s| s.parse::<u32>().ok())
            .unwrap_or(0)
            .saturating_add(1);
        event.lines.retain(|l| match l.name.as_str() {
            "UID" | "RECURRENCE-ID" | "DTSTART" | "DTEND" | "DURATION" | "RRULE" | "RDATE"
            | "EXDATE" | "SUMMARY" | "LOCATION" | "DESCRIPTION" | "ORGANIZER" => true,
            "ATTENDEE" => l.who() == who,
            _ => false,
        });
        event.lines.extend([
            Line::new("DTSTAMP", stamp),
            Line::new("SEQUENCE", latest.unwrap_or(0).max(next).to_string()),
            Line::new("STATUS", "CANCELLED"),
        ]);
    }
    with_method(out, Method::Cancel)
}

/// What somebody would want to know of a change.
fn gist(object: &Part) -> Vec<Vec<String>> {
    const TELLING: [&str; 11] = [
        "RECURRENCE-ID",
        "DTSTART",
        "DTEND",
        "DURATION",
        "RRULE",
        "RDATE",
        "EXDATE",
        "STATUS",
        "SUMMARY",
        "LOCATION",
        "DESCRIPTION",
    ];
    let mut events: Vec<Vec<String>> = object
        .events()
        .map(|e| {
            let mut lines: Vec<String> = e
                .lines
                .iter()
                .filter(|l| TELLING.contains(&l.name.as_str()) && !l.value.is_empty())
                .map(|l| format!("{};{:?}:{}", l.name, l.param("TZID"), l.value))
                .collect();
            lines.sort();
            lines
        })
        .collect();
    events.sort();
    events
}

fn same(a: &Part, b: &Part) -> bool {
    let bare = |object: &Part| {
        let mut events: Vec<Part> = object.events().cloned().collect();
        for e in &mut events {
            for name in ["DTSTAMP", "LAST-MODIFIED"] {
                e.drop(name);
            }
        }
        events
    };
    bare(a) == bare(b)
}

fn answer_of(event: &Part, own: &HashSet<String>) -> Option<(Line, String)> {
    let line = event.all("ATTENDEE").find(|l| own.contains(&l.who()))?;
    let status = line.param("PARTSTAT").unwrap_or("NEEDS-ACTION");
    Some((line.clone(), status.to_ascii_uppercase()))
}

fn reply(
    old: Option<&Part>,
    new: Option<&Part>,
    lead: &Line,
    own: &HashSet<String>,
    stamp: &str,
) -> Option<Message> {
    const OPEN: &str = "NEEDS-ACTION";
    let mut before: HashMap<Option<String>, String> = HashMap::new();
    let mut skipped: HashSet<&str> = HashSet::new();
    for event in old.into_iter().flat_map(|o| o.events()) {
        if let Some((_, status)) = answer_of(event, own) {
            before.insert(event.occurrence().map(str::to_owned), status);
        }
        skipped.extend(event.all("EXDATE").flat_map(|l| l.value.split(',')));
    }
    let mut from: Option<Line> = None;
    let mut events: Vec<Part> = Vec::new();
    let mut answers: Vec<Answer> = Vec::new();
    let mut add = |event: &Part, me: &Line, occurrence: Option<Line>, status: &str| {
        let mut part = Part {
            name: "VEVENT".into(),
            ..Part::default()
        };
        for l in &event.lines {
            let wanted = ["UID", "SEQUENCE", "DTSTART", "DTEND", "DURATION", "SUMMARY"];
            if wanted.contains(&l.name.as_str()) {
                part.lines.push(l.clone());
            }
        }
        part.set(Line::new("DTSTAMP", stamp));
        part.lines.extend(occurrence.clone());
        let mut to = lead.clone();
        to.params.retain(|(k, _)| k == "CN");
        part.lines.push(to);
        let mut me = me.clone();
        me.params.retain(|(k, _)| k == "CN");
        me.set_param("PARTSTAT", status);
        part.lines.push(me.clone());
        events.push(part);
        answers.push(Answer {
            occurrence,
            status: status.to_owned(),
        });
        from.get_or_insert(me);
    };
    match new {
        Some(new) => {
            for event in new.events() {
                let Some((me, status)) = answer_of(event, own) else {
                    continue;
                };
                let id = event.occurrence().map(str::to_owned);
                let was = before
                    .get(&id)
                    .or_else(|| before.get(&None))
                    .map_or(OPEN, String::as_str);
                if status != was {
                    add(event, &me, event.line("RECURRENCE-ID").cloned(), &status);
                }
                // An occurrence taken out of the own copy is declined.
                if old.is_none() || event.occurrence().is_some() {
                    continue;
                }
                for line in event.all("EXDATE") {
                    for value in line.value.split(',').filter(|v| !skipped.contains(v)) {
                        let mut id = line.clone();
                        id.name = "RECURRENCE-ID".into();
                        id.value = value.to_owned();
                        add(event, &me, Some(id), "DECLINED");
                    }
                }
            }
        }
        None => {
            for event in old?.events() {
                let off = event
                    .value("STATUS")
                    .is_some_and(|s| s.eq_ignore_ascii_case("CANCELLED"));
                match answer_of(event, own) {
                    Some((me, status)) if !off && status != "DECLINED" => {
                        add(event, &me, event.line("RECURRENCE-ID").cloned(), "DECLINED");
                    }
                    _ => {}
                }
            }
        }
    }
    let from = from?;
    let source = new.or(old)?;
    let mut object = Part {
        name: "VCALENDAR".into(),
        lines: source
            .lines
            .iter()
            .filter(|l| matches!(l.name.as_str(), "VERSION" | "PRODID" | "CALSCALE"))
            .cloned()
            .collect(),
        parts: source
            .parts
            .iter()
            .filter(|p| p.name == "VTIMEZONE")
            .cloned()
            .collect(),
    };
    object.parts.extend(events);
    Some(Message {
        method: Method::Reply,
        to: lead.clone(),
        from,
        object: with_method(object, Method::Reply),
        important: true,
        new: false,
        answers,
    })
}

/// The recipient's copy after an invitation, an update or a cancellation.
/// `None`: nothing of theirs changes.
pub fn received(copy: Option<&Part>, message: &Message) -> Option<Part> {
    // Somebody else's event under the same UID stays as it is.
    if let Some(copy) = copy
        && organizer(copy).map(Line::who) != Some(message.from.who())
    {
        return None;
    }
    match message.method {
        Method::Request => {
            let mut out = message.object.clone();
            out.drop("METHOD");
            // Their own reminders are not the organizer's to take away.
            for event in out.events_mut() {
                let own = copy.and_then(|c| {
                    c.events()
                        .find(|e| e.occurrence() == event.occurrence())
                        .or_else(|| c.events().find(|e| e.occurrence().is_none()))
                });
                let alarms = own.into_iter().flat_map(|e| &e.parts);
                event
                    .parts
                    .extend(alarms.filter(|p| p.name == "VALARM").cloned());
            }
            Some(out)
        }
        Method::Cancel => {
            let mut out = copy?.clone();
            let whole = message.object.events().any(|e| e.occurrence().is_none());
            for event in out.events_mut() {
                let off = message
                    .object
                    .events()
                    .find(|m| whole || m.occurrence() == event.occurrence());
                if let Some(off) = off {
                    event.set(Line::new("STATUS", "CANCELLED"));
                    if let Some(n) = off.line("SEQUENCE") {
                        event.set(n.clone());
                    }
                }
            }
            Some(out)
        }
        Method::Reply => None,
    }
}

/// Enter what `who` answered into the organizer's copy; `false`: they are
/// not invited, or there is no such occurrence.
pub fn answered(object: &mut Part, who: &str, answers: &[Answer]) -> bool {
    let mut changed = false;
    for answer in answers {
        let has_series = object.events().any(|e| e.occurrence().is_none());
        if let Some(id) = &answer.occurrence
            && !object
                .events()
                .any(|e| e.occurrence() == Some(id.value.as_str()))
        {
            let Some(own) = exception(object, id) else {
                continue;
            };
            object.parts.push(own);
        }
        for event in object.events_mut() {
            let meant = match &answer.occurrence {
                Some(id) => event.occurrence() == Some(id.value.as_str()),
                None => !has_series || event.occurrence().is_none(),
            };
            if !meant {
                continue;
            }
            for line in &mut event.lines {
                if line.name == "ATTENDEE" && line.who() == who {
                    line.set_param("PARTSTAT", &answer.status);
                    line.drop_param("RSVP");
                    line.set_param("SCHEDULE-STATUS", "2.0");
                    changed = true;
                }
            }
        }
    }
    changed
}

/// One occurrence of a series as an event of its own.
fn exception(object: &Part, id: &Line) -> Option<Part> {
    if object.events().count() > MOST_EXCEPTIONS {
        return None;
    }
    let series = object.events().find(|e| e.occurrence().is_none())?;
    if series.line("RRULE").is_none() && series.line("RDATE").is_none() {
        return None;
    }
    let start = series.line("DTSTART")?;
    let at = moment(&id.value)?;
    if at.1 != moment(&start.value)?.1 {
        return None;
    }
    let mut event = series.clone();
    for name in ["RRULE", "RDATE", "EXDATE"] {
        event.drop(name);
    }
    if let Some(end) = series.line("DTEND") {
        if end.param("TZID") != start.param("TZID") {
            return None;
        }
        let long = moment(&end.value)?.0 - moment(&start.value)?.0;
        let mut end = id.clone();
        end.name = "DTEND".into();
        end.value = written(at.0.checked_add_signed(long)?, &id.value);
        event.set(end);
    }
    let mut start = id.clone();
    start.name = "DTSTART".into();
    event.set(start);
    event.lines.push(id.clone());
    Some(event)
}

/// A date or a time as written, without its zone, and whether it is a date.
pub fn moment(value: &str) -> Option<(NaiveDateTime, bool)> {
    let v = value.trim().trim_end_matches('Z');
    if let Ok(t) = NaiveDateTime::parse_from_str(v, "%Y%m%dT%H%M%S") {
        return Some((t, false));
    }
    let day = NaiveDate::parse_from_str(v, "%Y%m%d").ok()?;
    Some((day.and_hms_opt(0, 0, 0)?, true))
}

/// `at` in the form `like` has.
fn written(at: NaiveDateTime, like: &str) -> String {
    match (like.contains('T'), like.ends_with('Z')) {
        (false, _) => at.format("%Y%m%d").to_string(),
        (true, true) => at.format("%Y%m%dT%H%M%SZ").to_string(),
        (true, false) => at.format("%Y%m%dT%H%M%S").to_string(),
    }
}

/// Note on the sender's own copy how a message went out.
pub fn note(object: &mut Part, message: &Message, status: &str) {
    let (name, who) = match message.method {
        Method::Reply => ("ORGANIZER", message.to.who()),
        _ => ("ATTENDEE", message.to.who()),
    };
    for line in object.events_mut().flat_map(|e| &mut e.lines) {
        if line.name == name && line.who() == who {
            line.drop_param("SCHEDULE-FORCE-SEND");
            line.set_param("SCHEDULE-STATUS", status);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALICE: &str = "mailto:alice@example.com";
    const BOB: &str = "mailto:bob@example.com";
    const NOW: &str = "20261223T120000Z";

    fn own(who: &str) -> HashSet<String> {
        HashSet::from([who.to_owned()])
    }

    fn event(more: &str) -> Part {
        Part::read(&format!(
            "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:u\r\nDTSTAMP:20261201T000000Z\r\n\
             DTSTART;TZID=Europe/Berlin:20270110T100000\r\nDTEND;TZID=Europe/Berlin:20270110T113000\r\n\
             SUMMARY:Plan\r\nORGANIZER;CN=Alice:{ALICE}\r\n\
             ATTENDEE;PARTSTAT=ACCEPTED:{ALICE}\r\n{more}BEGIN:VALARM\r\nTRIGGER:-PT5M\r\n\
             END:VALARM\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n"
        ))
        .unwrap()
    }

    fn invited(status: &str, more: &str) -> Part {
        event(&format!(
            "ATTENDEE;CN=Bob;RSVP=TRUE;PARTSTAT={status}:mailto:Bob@example.com\r\n{more}"
        ))
    }

    fn one(old: Option<&Part>, new: Option<&Part>, who: &str) -> Message {
        let mut all = messages(old, new, &own(who), NOW);
        assert_eq!(all.len(), 1);
        all.remove(0)
    }

    #[test]
    fn an_invitation_goes_out_without_the_organizers_reminders() {
        let new = invited("NEEDS-ACTION", "");
        let m = one(None, Some(&new), ALICE);
        assert_eq!(
            (m.method, m.important, m.new),
            (Method::Request, true, true)
        );
        let copy = received(None, &m).unwrap();
        let text = copy.write();
        assert!(
            text.contains("SEQUENCE:0") && !text.contains("VALARM") && !text.contains("METHOD")
        );
    }

    #[test]
    fn who_changes_nothing_writes_to_nobody() {
        let new = invited("ACCEPTED", "");
        assert!(messages(Some(&new), Some(&new), &own(ALICE), NOW).is_empty());
        assert!(messages(Some(&new), Some(&new), &own(BOB), NOW).is_empty());
        let mut client = new.clone();
        for l in client.events_mut().flat_map(|e| &mut e.lines) {
            if l.name == "ATTENDEE" {
                l.set_param("SCHEDULE-AGENT", "CLIENT");
            }
        }
        assert!(messages(None, Some(&client), &own(ALICE), NOW).is_empty());
    }

    #[test]
    fn an_update_keeps_the_recipients_reminder() {
        let old = invited("ACCEPTED", "");
        let mut new = old.clone();
        for e in new.events_mut() {
            e.set(Line::new("LOCATION", "Hall"));
        }
        let m = one(Some(&old), Some(&new), ALICE);
        assert_eq!(
            (m.method, m.important, m.new),
            (Method::Request, true, false)
        );
        assert!(received(Some(&old), &m).unwrap().write().contains("VALARM"));
    }

    #[test]
    fn whoever_is_taken_off_or_loses_the_event_gets_a_cancellation() {
        let old = invited("ACCEPTED", "SEQUENCE:3\r\n");
        for new in [None, Some(event("")), Some(event("SEQUENCE:9\r\n"))] {
            let m = one(Some(&old), new.as_ref(), ALICE);
            assert_eq!(m.method, Method::Cancel);
            let copy = received(Some(&old), &m).unwrap().write();
            assert!(copy.contains("STATUS:CANCELLED") && copy.contains("SUMMARY:Plan"));
            let n = if new.is_some_and(|n| n.write().contains("SEQUENCE:9")) {
                9
            } else {
                4
            };
            assert!(copy.contains(&format!("SEQUENCE:{n}\r\n")), "{copy}");
        }
    }

    /// Security: an invitation must not replace an event of the recipient's
    /// own, or of another organizer, that has the same UID.
    #[test]
    fn an_event_of_somebody_else_is_not_replaced() {
        let m = one(None, Some(&invited("NEEDS-ACTION", "")), ALICE);
        let theirs = Part::read(&event("").write().replace(ALICE, "mailto:eve@example.com"));
        assert_eq!(received(theirs.as_ref(), &m), None);
        let mut plain = event("");
        plain.events_mut().for_each(|e| e.drop("ORGANIZER"));
        assert_eq!(received(Some(&plain), &m), None);
    }

    #[test]
    fn an_answer_reaches_the_organizer() {
        let (old, new) = (invited("NEEDS-ACTION", ""), invited("ACCEPTED", ""));
        let m = one(Some(&old), Some(&new), BOB);
        assert_eq!((m.method, m.to.who().as_str()), (Method::Reply, ALICE));
        let mut copy = old.clone();
        assert!(answered(&mut copy, BOB, &m.answers));
        let line = attendee(copy.events().next().unwrap(), BOB).unwrap();
        assert_eq!(
            ["PARTSTAT", "RSVP", "SCHEDULE-STATUS"].map(|p| line.param(p)),
            [Some("ACCEPTED"), None, Some("2.0")]
        );
        assert!(!answered(&mut copy, "mailto:eve@example.com", &m.answers));
        // Deleting it declines, once, and not what is cancelled anyway.
        assert_eq!(one(Some(&new), None, BOB).answers[0].status, "DECLINED");
        for quiet in [
            invited("DECLINED", ""),
            invited("ACCEPTED", "STATUS:CANCELLED\r\n"),
        ] {
            assert!(messages(Some(&quiet), None, &own(BOB), NOW).is_empty());
        }
    }

    #[test]
    fn one_occurrence_is_declined_on_its_own() {
        let old = invited("ACCEPTED", "RRULE:FREQ=DAILY;COUNT=5\r\n");
        let new = invited(
            "ACCEPTED",
            "RRULE:FREQ=DAILY;COUNT=5\r\nEXDATE;TZID=Europe/Berlin:20270112T100000\r\n",
        );
        let m = one(Some(&old), Some(&new), BOB);
        let mut copy = old.clone();
        assert!(answered(&mut copy, BOB, &m.answers));
        let events: Vec<&Part> = copy.events().collect();
        assert_eq!(events.len(), 2);
        assert_eq!(
            attendee(events[0], BOB).unwrap().param("PARTSTAT"),
            Some("ACCEPTED")
        );
        assert_eq!(
            attendee(events[1], BOB).unwrap().param("PARTSTAT"),
            Some("DECLINED")
        );
        assert_eq!(events[1].value("DTEND"), Some("20270112T113000"));
        assert_eq!(events[1].line("RRULE"), None);
        // Not a series: there is no such occurrence.
        assert!(!answered(&mut invited("ACCEPTED", ""), BOB, &m.answers));
    }

    #[test]
    fn whoever_is_invited_to_one_occurrence_sees_only_that() {
        let series = event("RRULE:FREQ=DAILY;COUNT=5\r\n");
        let mut new = series.clone();
        let mut single = invited("NEEDS-ACTION", "").events().next().unwrap().clone();
        single
            .lines
            .push(Line::new("RECURRENCE-ID", "20270112T100000"));
        new.parts.push(single);
        let m = one(Some(&series), Some(&new), ALICE);
        assert_eq!((m.object.events().count(), m.new), (1, true));
    }
}
