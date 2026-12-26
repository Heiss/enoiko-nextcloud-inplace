//! What others see of a calendar's private and confidential entries, as on
//! Nextcloud ([decision](../../inplace/docs/decisions/nc-event-privacy.md)).
//!
//! iCalendar lets the owner say of an entry who should know about it
//! (`CLASS`). Upstream stores that and shows everybody everything. Here,
//! whoever has the calendar from somebody else
//!
//! * never sees a private entry;
//! * learns of a confidential one only when it is, unless they may write in
//!   the calendar;
//! * gets no reminders with a calendar they may only read.
//!
//! The seams are the calendar service's reads, so this holds for every door:
//! CalDAV, the web pages and the dashboard. Which entries it concerns is kept
//! by triggers (`inplace.nc_event_class`, layer schema step 216).

use std::collections::HashMap;

use sqlx::PgPool;
use uuid::Uuid;

use crate::application::dtos::calendar_dto::{CalendarEventDto, CalendarTodoDto};
use crate::application::ports::authorization_ports::AuthorizationEngine;
use crate::common::errors::{DomainError, ErrorKind};
use crate::domain::services::authorization::{Permission, Resource, Subject};
use crate::infrastructure::services::pg_acl_engine::PgAclEngine;

/// What stands for the title of a confidential entry.
const BUSY: &str = "Busy";

/// The lines that are left of a confidential entry, as measured.
const KEPT: [&str; 11] = [
    "UID",
    "CREATED",
    "DTSTART",
    "DTEND",
    "DURATION",
    "RRULE",
    "RDATE",
    "EXDATE",
    "RECURRENCE-ID",
    "CLASS",
    "SUMMARY",
];

tokio::task_local! {
    static VISITOR: ();
}

/// Run `f`, which reads a calendar in its owner's name, for somebody who has
/// only its public link. Streams have to be read to their end inside.
pub async fn for_visitor<F: Future>(f: F) -> F::Output {
    VISITOR.scope((), f).await
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Class {
    Private,
    Confidential,
}

/// How much of a calendar's entries somebody sees.
#[derive(Clone, Debug)]
pub enum Sight {
    /// Their own calendar.
    All,
    Shared {
        writes: bool,
        /// The entries that are not public, by their UID.
        classes: HashMap<String, Class>,
    },
}

/// Seam (`CalendarService`, `CalDavSyncCollectionService`), after the caller
/// has been found to read `calendar`.
pub async fn sight(
    engine: &PgAclEngine,
    calendar: &str,
    caller: Uuid,
) -> Result<Sight, DomainError> {
    let visitor = VISITOR.try_with(|()| ()).is_ok();
    if !super::schema::is_ready() {
        // Upstream's own tests; a public link does not exist without tables.
        return Ok(Sight::All);
    }
    let id = Uuid::parse_str(calendar)
        .map_err(|_| DomainError::new(ErrorKind::InvalidInput, "Calendar", "Invalid ID"))?;
    if !visitor && is_owner(engine, id, caller).await? {
        return Ok(Sight::All);
    }
    let writes = !visitor
        && engine
            .check(
                Subject::User(caller),
                Permission::Update,
                Resource::Calendar(id),
            )
            .await?;
    Ok(Sight::Shared {
        writes,
        classes: classes(engine.pool(), id).await?,
    })
}

/// Also whoever was made an owner beside the first one.
async fn is_owner(engine: &PgAclEngine, id: Uuid, caller: Uuid) -> Result<bool, DomainError> {
    // Not asked of the engine alone: it answers "no" to every change while
    // the server is read-only, and the owner still sees what is theirs.
    let owns: Option<bool> =
        sqlx::query_scalar("SELECT owner_id = $2 FROM caldav.calendars WHERE id = $1")
            .bind(id)
            .bind(caller)
            .fetch_optional(engine.pool())
            .await
            .map_err(db)?;
    if owns == Some(true) {
        return Ok(true);
    }
    engine
        .check(
            Subject::User(caller),
            Permission::Manage,
            Resource::Calendar(id),
        )
        .await
}

async fn classes(pool: &PgPool, id: Uuid) -> Result<HashMap<String, Class>, DomainError> {
    let rows: Vec<(String, String)> =
        sqlx::query_as("SELECT ical_uid, class FROM inplace.nc_event_class WHERE calendar_id = $1")
            .bind(id)
            .fetch_all(pool)
            .await
            .map_err(db)?;
    Ok(rows
        .into_iter()
        .map(|(uid, class)| {
            let class = match class.as_str() {
                "confidential" => Class::Confidential,
                _ => Class::Private,
            };
            (uid, class)
        })
        .collect())
}

fn db(e: sqlx::Error) -> DomainError {
    DomainError::internal_error("EventPrivacy", e.to_string())
}

impl Sight {
    /// Whether the entry `uid` is not to be seen at all.
    pub fn hides(&self, uid: &str) -> bool {
        matches!(self, Sight::Shared { classes, .. }
                 if classes.get(uid) == Some(&Class::Private))
    }

    /// `entry` as it is to be seen, if at all.
    pub fn of<T: Entry>(&self, mut entry: T) -> Option<T> {
        let Sight::Shared { writes, classes } = self else {
            return Some(entry);
        };
        match classes.get(entry.uid()) {
            Some(Class::Private) => return None,
            Some(Class::Confidential) if !writes => entry.blur(),
            _ if !writes => entry.silence(),
            _ => {}
        }
        Some(entry)
    }

    pub fn all<T: Entry>(&self, entries: Vec<T>) -> Vec<T> {
        if matches!(self, Sight::All) {
            return entries;
        }
        entries.into_iter().filter_map(|e| self.of(e)).collect()
    }

    pub fn stream<T: Entry + Send + 'static>(
        self,
        entries: futures::stream::BoxStream<'static, Result<T, DomainError>>,
    ) -> futures::stream::BoxStream<'static, Result<T, DomainError>> {
        use futures::StreamExt;
        if matches!(self, Sight::All) {
            return entries;
        }
        entries
            .filter_map(move |e| std::future::ready(e.map(|e| self.of(e)).transpose()))
            .boxed()
    }

    /// Whoever writes to an entry they do not see is told that its UID is
    /// taken, as on Nextcloud.
    pub fn may_replace(&self, ical: &str) -> Result<(), DomainError> {
        match uid_of(ical) {
            Some(uid) if self.hides(&uid) => Err(DomainError::new(
                ErrorKind::AlreadyExists,
                "CalendarObject",
                "Calendar object with uid already exists in this calendar collection.",
            )),
            _ => Ok(()),
        }
    }
}

/// An event or a task.
pub trait Entry {
    fn uid(&self) -> &str;
    /// Leave only when it is.
    fn blur(&mut self);
    /// Without its reminders.
    fn silence(&mut self);
}

impl Entry for CalendarEventDto {
    fn uid(&self) -> &str {
        &self.ical_uid
    }

    fn blur(&mut self) {
        self.summary = BUSY.to_owned();
        self.description = None;
        self.location = None;
        self.ical_data = blurred(&self.ical_data);
    }

    fn silence(&mut self) {
        if let Some(quiet) = silenced(&self.ical_data) {
            self.ical_data = quiet;
        }
    }
}

impl Entry for CalendarTodoDto {
    fn uid(&self) -> &str {
        &self.ical_uid
    }

    fn blur(&mut self) {
        self.summary = Some(BUSY.to_owned());
        self.description = None;
        self.location = None;
        self.status = None;
        self.percent_complete = None;
        self.priority = None;
        self.due_time = None;
        self.completed_at = None;
        self.ical_data = blurred(&self.ical_data);
    }

    fn silence(&mut self) {
        if let Some(quiet) = silenced(&self.ical_data) {
            self.ical_data = quiet;
        }
    }
}

/// The name of a property line.
fn name(line: &str) -> &str {
    line.split([':', ';']).next().unwrap_or(line)
}

fn uid_of(ical: &str) -> Option<String> {
    let mut lines = ical
        .lines()
        .skip_while(|l| !name(l).eq_ignore_ascii_case("UID"));
    let first = lines.next()?;
    let mut uid = first.split_once(':')?.1.to_owned();
    for more in lines.take_while(|l| l.starts_with([' ', '\t'])) {
        uid.push_str(&more[1..]);
    }
    Some(uid.trim().to_owned())
}

/// Copy `ical` without what `drop` says of its lines: the enclosing
/// components, and the line's name. A folded line goes with its first part.
fn without(ical: &str, mut drop: impl FnMut(&[&str], &str) -> bool) -> String {
    let mut out = String::with_capacity(ical.len());
    let mut within: Vec<&str> = Vec::new();
    let mut dropped = false;
    for line in ical.split_inclusive('\n') {
        if !line.starts_with([' ', '\t']) {
            let bare = line.trim_end();
            let of = |word: &str| {
                bare.get(..word.len())
                    .filter(|b| b.eq_ignore_ascii_case(word))
                    .map(|_| &bare[word.len()..])
            };
            if let Some(component) = of("BEGIN:") {
                within.push(component);
            }
            dropped = drop(&within, name(bare));
            if of("END:").is_some() {
                within.pop();
            }
        }
        if !dropped {
            out.push_str(line);
        }
    }
    out
}

fn is_entry(component: &str) -> bool {
    ["VEVENT", "VTODO", "VJOURNAL"]
        .iter()
        .any(|c| component.eq_ignore_ascii_case(c))
}

fn blurred(ical: &str) -> String {
    let left = without(ical, |within, name| {
        let Some(at) = within.iter().position(|c| is_entry(c)) else {
            return false;
        };
        within.len() > at + 1
            || !(KEPT.iter().any(|k| name.eq_ignore_ascii_case(k))
                || name.eq_ignore_ascii_case("BEGIN")
                || name.eq_ignore_ascii_case("END"))
    });
    // The title, whatever its length, and wherever it stood.
    let mut out = String::with_capacity(left.len());
    let mut in_title = false;
    for line in left.split_inclusive('\n') {
        let folded = line.starts_with([' ', '\t']);
        if in_title && folded {
            continue;
        }
        in_title = !folded && name(line.trim_end()).eq_ignore_ascii_case("SUMMARY");
        if in_title {
            out.push_str("SUMMARY:");
            out.push_str(BUSY);
            out.push_str(if line.ends_with("\r\n") { "\r\n" } else { "\n" });
        } else {
            out.push_str(line);
        }
    }
    out
}

fn silenced(ical: &str) -> Option<String> {
    ical.to_ascii_uppercase().contains("BEGIN:VALARM").then(|| {
        without(ical, |within, _| {
            within.iter().any(|c| c.eq_ignore_ascii_case("VALARM"))
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const ICAL: &str = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VTIMEZONE\r\nTZID:X\r\n\
        BEGIN:STANDARD\r\nDTSTART:19701025T030000\r\nEND:STANDARD\r\nEND:VTIMEZONE\r\n\
        BEGIN:VEVENT\r\nUID:a-very-long-\r\n one\r\nDTSTAMP:20261223T100000Z\r\n\
        SUMMARY;LANGUAGE=en:Doctor\r\n  at noon\r\nCLASS:CONFIDENTIAL\r\n\
        DTSTART;TZID=X:20270101T100000\r\nDURATION:PT1H\r\nDESCRIPTION:about\r\n  BEGIN:it\r\n\
        X-NOTE:x\r\nBEGIN:VALARM\r\nTRIGGER:-PT5M\r\nSUMMARY:Doctor!\r\nEND:VALARM\r\n\
        END:VEVENT\r\nEND:VCALENDAR\r\n";

    /// As measured on the 35.0.4 reference. Regression it would catch:
    /// recipients of a shared calendar read what its owner marked as
    /// confidential.
    #[test]
    fn a_confidential_entry_says_only_when_it_is() {
        assert_eq!(
            blurred(ICAL),
            "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VTIMEZONE\r\nTZID:X\r\n\
             BEGIN:STANDARD\r\nDTSTART:19701025T030000\r\nEND:STANDARD\r\nEND:VTIMEZONE\r\n\
             BEGIN:VEVENT\r\nUID:a-very-long-\r\n one\r\nSUMMARY:Busy\r\nCLASS:CONFIDENTIAL\r\n\
             DTSTART;TZID=X:20270101T100000\r\nDURATION:PT1H\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n"
        );
    }

    #[test]
    fn reminders_are_the_owners() {
        let quiet = silenced(ICAL).unwrap();
        assert!(!quiet.contains("VALARM") && !quiet.contains("Doctor!"));
        assert!(quiet.contains("DESCRIPTION:about\r\n  BEGIN:it\r\nX-NOTE:x\r\nEND:VEVENT"));
        assert_eq!(silenced(&quiet), None);
    }

    #[test]
    fn a_folded_uid_is_one() {
        assert_eq!(uid_of(ICAL).as_deref(), Some("a-very-long-one"));
        assert_eq!(uid_of("BEGIN:VCALENDAR\nEND:VCALENDAR\n"), None);
    }
}
