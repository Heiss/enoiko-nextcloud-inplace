//! The mails about an event: an invitation, a change, a cancellation or an
//! answer, worded as Nextcloud words them, with the event attached for the
//! recipient's calendar program.

use std::sync::Arc;

use axum::http::HeaderMap;
use chrono::{DateTime, Duration, TimeZone, Utc};
use lettre::message::{Mailbox, MultiPart, SinglePart, header::ContentType};
use lettre::transport::smtp::AsyncSmtpTransport;
use lettre::{AsyncTransport, Message as Letter, Tokio1Executor};
use uuid::Uuid;

use super::Account;
use super::ics::{Line, Part};
use super::itip::{Message, Method, moment};
use crate::application::ports::email_sender::{EmailMessage, EmailSendOutcome};
use crate::common::di::AppState;
use crate::common::errors::DomainError;
use crate::inplace::language::{self, phrase};

/// What a mail about an event has beside its text.
#[derive(Clone, Debug)]
pub struct Invitation {
    /// Where an answer goes; the mail itself comes from the server.
    pub reply_to: Option<(String, String)>,
    /// `REQUEST`, `CANCEL` or `REPLY`.
    pub method: &'static str,
    pub calendar: String,
}

pub(super) struct Mail {
    pub message: Message,
    pub to: String,
    /// The account behind the address.
    pub recipient: Option<Uuid>,
    /// The token to answer with.
    pub link: Option<String>,
}

/// When an event ends, if it does.
pub(super) fn end_of(object: &Part) -> Option<DateTime<Utc>> {
    let mut last = None;
    for event in object.events() {
        let end = match event.value("RRULE") {
            Some(rule) => {
                let until = rule
                    .split(';')
                    .find_map(|p| p.strip_prefix("UNTIL="))
                    .and_then(|u| at(&Line::new("UNTIL", u)))?;
                until + Duration::days(1)
            }
            None if event.line("RDATE").is_some() => return None,
            None => ends(event)?,
        };
        last = last.max(Some(end));
    }
    last
}

pub(super) fn is_over(object: &Part, now: DateTime<Utc>) -> bool {
    end_of(object).is_some_and(|end| end < now)
}

fn ends(event: &Part) -> Option<DateTime<Utc>> {
    if let Some(end) = event.line("DTEND") {
        return at(end);
    }
    let start = event.line("DTSTART")?;
    let all_day = moment(&start.value)?.1;
    Some(crate::inplace::ical::end_without_dtend(
        at(start)?,
        all_day,
        event.value("DURATION"),
    ))
}

/// The moment of a `DTSTART` or the like. A zone nobody knows counts as UTC.
pub(super) fn at(line: &Line) -> Option<DateTime<Utc>> {
    let (local, _) = moment(&line.value)?;
    match line
        .param("TZID")
        .and_then(|z| z.parse::<chrono_tz::Tz>().ok())
    {
        Some(zone) => zone
            .from_local_datetime(&local)
            .earliest()
            .map(|t| t.with_timezone(&Utc)),
        None => Some(local.and_utc()),
    }
}

/// `2027-01-10 10:00 – 11:00 (Europe/Berlin)`; the date alone when it is
/// about whole days.
fn when(event: &Part, l: &str) -> Option<String> {
    let start = event.line("DTSTART")?;
    let (from, all_day) = moment(&start.value)?;
    let length = ends(event)? - at(start)?;
    let to = from.checked_add_signed(length)?;
    let day = |d: chrono::NaiveDateTime| d.format("%Y-%m-%d").to_string();
    if all_day {
        let last = to - Duration::days(1);
        return Some(if last > from {
            format!("{} – {}", day(from), day(last))
        } else {
            day(from)
        });
    }
    let time = |t: chrono::NaiveDateTime| language::time_of_day(l, t.time());
    let end = if to.date() == from.date() {
        time(to)
    } else {
        format!("{} {}", day(to), time(to))
    };
    let zone = match start.param("TZID") {
        Some(zone) => format!(" ({zone})"),
        None if start.value.ends_with('Z') => " (UTC)".to_owned(),
        None => String::new(),
    };
    Some(format!("{} {} – {end}{zone}", day(from), time(from)))
}

/// The first dates of a series.
fn dates(event: &Part) -> Option<String> {
    event.line("RRULE")?;
    let mut text = String::new();
    for name in ["DTSTART", "RRULE", "RDATE", "EXDATE"] {
        for line in event.all(name) {
            text.push_str(name);
            if let Some(zone) = line.param("TZID") {
                text.push_str(&format!(";TZID={zone}"));
            }
            if name != "RRULE" && !line.value.contains('T') {
                text.push_str(";VALUE=DATE");
            }
            text.push_str(&format!(":{}\n", line.value));
        }
    }
    let set = text.trim_end().parse::<rrule::RRuleSet>().ok()?;
    let mut days: Vec<String> = set
        .into_iter()
        .take(4)
        .map(|d| d.format("%Y-%m-%d").to_string())
        .collect();
    if days.len() == 4 {
        days[3] = "…".into();
    }
    Some(days.join(", "))
}

/// A name in a header or a sentence is one line.
fn one_line(text: &str) -> String {
    text.replace(char::is_control, " ").trim().to_owned()
}

fn person<'a>(line: &'a Line, account: Option<&'a str>) -> String {
    let name = account
        .or_else(|| line.param("CN"))
        .filter(|n| !n.trim().is_empty())
        .unwrap_or_else(|| {
            line.value
                .split_once(':')
                .map_or(line.value.as_str(), |(_, a)| a)
        });
    one_line(name)
}

fn text(
    message: &Message,
    sender: &str,
    link: Option<&str>,
    base: &str,
    l: &str,
) -> (String, String) {
    // The occurrence that was answered says more than the series.
    let event = message.object.events().next();
    let get = |name: &str| event.map(|e| e.text(name)).unwrap_or_default();
    let title = Some(one_line(&get("SUMMARY")))
        .filter(|t| !t.is_empty())
        .unwrap_or_else(|| phrase(l, "Untitled event").to_owned());
    let fill = |english: &str| {
        phrase(l, english)
            .replace("{person}", sender)
            .replace("{event}", &title)
    };
    let (subject, heading) = match message.method {
        Method::Request if message.new => (
            "Invitation: {event}",
            "{person} would like to invite you to \"{event}\"",
        ),
        Method::Request => (
            "Invitation updated: {event}",
            "{person} updated the event \"{event}\"",
        ),
        Method::Cancel => ("Cancelled: {event}", "\"{event}\" has been canceled"),
        Method::Reply => (
            "Re: {event}",
            match message.answers.first().map(|a| a.status.as_str()) {
                Some("ACCEPTED") => "{person} has accepted your invitation",
                Some("TENTATIVE") => "{person} has tentatively accepted your invitation",
                Some("DECLINED") => "{person} has declined your invitation",
                _ => "{person} has responded to your invitation",
            },
        ),
    };
    let mut rows = vec![("Title:", title.clone())];
    if let Some(event) = event {
        rows.extend(when(event, l).map(|w| ("When:", w)));
        rows.extend(dates(event).map(|d| ("Occurring:", d)));
    }
    if message.method != Method::Reply {
        for (label, name) in [
            ("Location:", "LOCATION"),
            ("Link:", "URL"),
            ("Description:", "DESCRIPTION"),
        ] {
            rows.push((label, get(name).trim().to_owned()));
        }
    }
    let mut body = format!("{}\n\n", fill(heading));
    for (label, value) in rows.into_iter().filter(|(_, v)| !v.is_empty()) {
        body.push_str(&format!("{} {value}\n", phrase(l, label)));
    }
    if let Some(token) = link {
        let to = |what: &str| format!("{base}/apps/dav/invitation/{what}/{token}");
        body.push_str(&format!(
            "\n{}: {}\n{}: {}\n\n{}\n",
            phrase(l, "Accept"),
            to("accept"),
            phrase(l, "Decline"),
            to("decline"),
            phrase(l, "More options at {link}").replace("{link}", &to("moreOptions")),
        ));
    }
    (fill(subject), body)
}

/// Send what a change has to tell, one mail each.
pub(super) async fn send(state: Arc<AppState>, sender: Account, mails: Vec<Mail>) {
    let Some(by) = state.email_sender.as_ref() else {
        return;
    };
    let pool = state.db_pool.as_deref();
    let none = HeaderMap::new();
    let own = language::of(pool, sender.id, &none).await;
    let base = state.core.config.base_url();
    let base = base.trim_end_matches('/');
    for mail in mails {
        // Somebody from outside is written to in the sender's language.
        let l = match mail.recipient {
            Some(id) => language::of(pool, id, &none).await,
            None => own,
        };
        let name = person(&mail.message.from, Some(&sender.name));
        let (subject, text_body) = text(&mail.message, &name, mail.link.as_deref(), base, l);
        let message = EmailMessage {
            to: mail.to,
            subject,
            text_body,
            html_body: None,
        };
        let invitation = Invitation {
            reply_to: (!sender.email.is_empty()).then(|| (name, sender.email.clone())),
            method: mail.message.method.name(),
            calendar: mail.message.object.write(),
        };
        if let Err(e) = by.send_invitation(message, invitation).await {
            tracing::warn!(target: "oxicloud::inplace", error = %e, sender = %sender.id,
                "a mail about an event could not be sent");
        }
    }
}

/// Seam (`SmtpEmailSender::send_invitation`): the text, and the event as the
/// part mail programs show buttons for.
pub async fn by_smtp(
    transport: &AsyncSmtpTransport<Tokio1Executor>,
    from: &Mailbox,
    message: EmailMessage,
    invitation: Invitation,
) -> Result<EmailSendOutcome, DomainError> {
    let fail = |e: String| DomainError::internal_error("SmtpEmailSender", e);
    let letter = letter(from, message, invitation).map_err(fail)?;
    let answer = transport
        .send(letter)
        .await
        .map_err(|e| fail(format!("send: {e}")))?;
    Ok(EmailSendOutcome {
        code: answer.code().into(),
        message: answer.first_line().unwrap_or_default().to_owned(),
    })
}

fn letter(from: &Mailbox, message: EmailMessage, invitation: Invitation) -> Result<Letter, String> {
    let to: Mailbox = message
        .to
        .parse()
        .map_err(|e| format!("invalid recipient '{}': {e}", message.to))?;
    let mut builder = Letter::builder()
        .from(from.clone())
        .to(to)
        .subject(message.subject);
    if let Some((name, address)) = invitation.reply_to
        && let Ok(address) = address.parse()
    {
        builder = builder.reply_to(Mailbox::new(Some(name), address));
    }
    let calendar = ContentType::parse(&format!(
        "text/calendar; method={}; charset=utf-8; name=event.ics",
        invitation.method
    ))
    .map_err(|e| e.to_string())?;
    builder
        .multipart(
            MultiPart::alternative()
                .singlepart(
                    SinglePart::builder()
                        .header(ContentType::TEXT_PLAIN)
                        .body(message.text_body),
                )
                .singlepart(
                    SinglePart::builder()
                        .header(calendar)
                        .body(invitation.calendar),
                ),
        )
        .map_err(|e| format!("build message: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn object(more: &str) -> Part {
        Part::read(&format!(
            "BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nUID:u\r\nSUMMARY:Plan\\nB\r\n{more}\
             ORGANIZER;CN=Alice:mailto:a@example.com\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n"
        ))
        .unwrap()
    }

    fn message(method: Method, object: Part) -> Message {
        let line = Line::new("ATTENDEE", "mailto:b@example.com");
        Message {
            method,
            to: line.clone(),
            from: line,
            object,
            important: true,
            new: true,
            answers: Vec::new(),
        }
    }

    #[test]
    fn it_says_when_in_one_line() {
        for (lines, says) in [
            (
                "DTSTART;TZID=Europe/Berlin:20270110T100000\r\nDTEND;TZID=Europe/Berlin:20270110T113000\r\n",
                "2027-01-10 10:00 – 11:30 (Europe/Berlin)",
            ),
            (
                "DTSTART:20270110T230000Z\r\nDURATION:PT2H\r\n",
                "2027-01-10 23:00 – 2027-01-11 01:00 (UTC)",
            ),
            ("DTSTART;VALUE=DATE:20270110\r\n", "2027-01-10"),
            (
                "DTSTART;VALUE=DATE:20270110\r\nDTEND;VALUE=DATE:20270113\r\n",
                "2027-01-10 – 2027-01-12",
            ),
        ] {
            let it = object(lines);
            assert_eq!(
                when(it.events().next().unwrap(), "de").as_deref(),
                Some(says)
            );
        }
        let daily = object("DTSTART:20270110T100000Z\r\nRRULE:FREQ=DAILY\r\n");
        assert_eq!(
            dates(daily.events().next().unwrap()).as_deref(),
            Some("2027-01-10, 2027-01-11, 2027-01-12, …")
        );
    }

    #[test]
    fn what_is_over_is_over() {
        let now = Utc.with_ymd_and_hms(2027, 1, 10, 12, 0, 0).unwrap();
        for (lines, over) in [
            (
                "DTSTART:20270110T100000Z\r\nDTEND:20270110T110000Z\r\n",
                true,
            ),
            (
                "DTSTART:20270110T100000Z\r\nDTEND:20270110T130000Z\r\n",
                false,
            ),
            ("DTSTART:20260110T100000Z\r\nRRULE:FREQ=DAILY\r\n", false),
            (
                "DTSTART:20260110T100000Z\r\nRRULE:FREQ=DAILY;UNTIL=20260210T000000Z\r\n",
                true,
            ),
        ] {
            assert_eq!(is_over(&object(lines), now), over, "{lines}");
        }
    }

    /// Security: a title or a name must not start a header of its own, and
    /// the event travels as a part of its own.
    #[test]
    fn the_letter_carries_the_event() {
        let it = message(Method::Request, object("DTSTART:20270110T100000Z\r\n"));
        let (subject, body) = text(&it, "Alice", Some("tok"), "https://cloud.example", "en");
        assert_eq!(subject, "Invitation: Plan B");
        assert!(body.contains("https://cloud.example/apps/dav/invitation/accept/tok\n"));
        let letter = letter(
            &"Cloud <cloud@example.com>".parse().unwrap(),
            EmailMessage {
                to: "b@example.com".into(),
                subject,
                text_body: body,
                html_body: None,
            },
            Invitation {
                reply_to: Some(("Ali\r\nBcc: x@example.com".into(), "a@example.com".into())),
                method: "REQUEST",
                calendar: it.object.write(),
            },
        )
        .unwrap();
        let raw = String::from_utf8(letter.formatted()).unwrap();
        assert!(raw.contains("text/calendar; method=REQUEST"));
        assert!(!raw.to_lowercase().contains("\r\nbcc:"));
    }
}
