//! What an account sets for itself on a calendar it sees: whether it is
//! shown, where in the list, whether it counts as busy, and its time zone.
//!
//! Upstream acknowledges these properties and forgets them, so a client that
//! sorted or hid a calendar found it back in its old place. Measured on the
//! 35.0.4 reference: `oc:calendar-enabled` is answered (`0`) only while the
//! calendar is hidden, `calendar-order` and `schedule-calendar-transp`
//! always, `calendar-timezone` once it is set. Somebody a calendar is shared
//! with has settings of their own. Until they set them, order and time zone are
//! the owner's, and the calendar does not count as busy whatever the owner says.
//!
//! Decision: `inplace/docs/decisions/nc-calendar-settings.md`.

use std::collections::HashMap;

use sqlx::PgPool;
use uuid::Uuid;

use super::xml::{self, CALDAV, ICAL, OC, PropUpdate, Response, Value};
use crate::application::adapters::webdav_adapter::QualifiedName;

/// A `VTIMEZONE` with decades of rules is far smaller.
const MAX_TIMEZONE: usize = 64 * 1024;

#[derive(Clone, Debug, PartialEq, sqlx::FromRow)]
pub struct Settings {
    pub enabled: bool,
    pub position: Option<i32>,
    pub transparent: Option<bool>,
    pub timezone: Option<String>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            enabled: true,
            position: None,
            transparent: None,
            timezone: None,
        }
    }
}

impl Settings {
    /// Take over what a `PROPPATCH` sets or removes. `true` when any of it is
    /// a setting.
    pub fn apply(&mut self, updates: &[PropUpdate], body: &[u8]) -> bool {
        let mut touched = false;
        for (n, v) in updates {
            let v = v.as_deref().map(str::trim);
            match (n.namespace.as_str(), n.name.as_str()) {
                (OC, "calendar-enabled") => self.enabled = v != Some("0"),
                (ICAL, "calendar-order") => {
                    self.position = v.map(|v| v.parse().unwrap_or(0));
                }
                // Its value is an element.
                (CALDAV, "schedule-calendar-transp") => {
                    self.transparent = v.map(|_| xml::mentions(body, CALDAV, "transparent"));
                }
                (CALDAV, "calendar-timezone") => {
                    self.timezone = v
                        .filter(|v| !v.is_empty() && v.len() <= MAX_TIMEZONE)
                        .map(str::to_owned);
                }
                _ => continue,
            }
            touched = true;
        }
        touched
    }

    /// Answer a property, if it is one of these.
    pub fn answer(&self, r: &mut Response, n: &QualifiedName) -> bool {
        match (n.namespace.as_str(), n.name.as_str()) {
            (OC, "calendar-enabled") if self.enabled => r.missing(n),
            (OC, "calendar-enabled") => r.found(n, Value::Text("0".into())),
            (ICAL, "calendar-order") => {
                r.found(n, Value::Text(self.position.unwrap_or(0).to_string()))
            }
            (CALDAV, "schedule-calendar-transp") => {
                let value = if self.transparent == Some(true) {
                    "<cal:transparent/>"
                } else {
                    "<cal:opaque/>"
                };
                r.found(n, Value::Xml(value.into()));
            }
            (CALDAV, "calendar-timezone") => match &self.timezone {
                Some(z) => r.found(n, Value::Text(z.clone())),
                None => r.missing(n),
            },
            _ => return false,
        }
        true
    }
}

/// What holds for `user` on `calendars`; one that is missing has the defaults.
pub async fn of(
    pool: &PgPool,
    user: Uuid,
    calendars: &[Uuid],
) -> Result<HashMap<Uuid, Settings>, sqlx::Error> {
    #[derive(sqlx::FromRow)]
    struct Row {
        calendar_id: Uuid,
        #[sqlx(flatten)]
        settings: Settings,
    }
    let rows: Vec<Row> = sqlx::query_as(
        "SELECT c.id AS calendar_id, COALESCE(s.enabled, TRUE) AS enabled,
                COALESCE(s.position, o.position) AS position,
                COALESCE(s.transparent, c.owner_id <> $1) AS transparent,
                COALESCE(s.timezone, o.timezone) AS timezone
           FROM caldav.calendars c
           LEFT JOIN inplace.nc_calendar_settings s ON s.calendar_id = c.id AND s.user_id = $1
           LEFT JOIN inplace.nc_calendar_settings o
                  ON o.calendar_id = c.id AND o.user_id = c.owner_id
          WHERE c.id = ANY($2) AND (s.user_id IS NOT NULL OR c.owner_id <> $1)",
    )
    .bind(user)
    .bind(calendars)
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(|r| (r.calendar_id, r.settings))
        .collect())
}

/// What `user` set themselves, to change it.
pub async fn own(pool: &PgPool, calendar: Uuid, user: Uuid) -> Result<Settings, sqlx::Error> {
    let found = sqlx::query_as(
        "SELECT enabled, position, transparent, timezone
           FROM inplace.nc_calendar_settings WHERE calendar_id = $1 AND user_id = $2",
    )
    .bind(calendar)
    .bind(user)
    .fetch_optional(pool)
    .await?;
    Ok(found.unwrap_or_default())
}

pub async fn save(
    pool: &PgPool,
    calendar: Uuid,
    user: Uuid,
    s: &Settings,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO inplace.nc_calendar_settings
                (calendar_id, user_id, enabled, position, transparent, timezone)
         VALUES ($1, $2, $3, $4, $5, $6)
         ON CONFLICT (calendar_id, user_id) DO UPDATE
            SET enabled = $3, position = $4, transparent = $5, timezone = $6",
    )
    .bind(calendar)
    .bind(user)
    .bind(s.enabled)
    .bind(s.position)
    .bind(s.transparent)
    .bind(&s.timezone)
    .execute(pool)
    .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn patch(s: &mut Settings, op: &str, props: &str) -> bool {
        let body = format!(
            "<d:propertyupdate xmlns:d=\"DAV:\" xmlns:o=\"{OC}\" xmlns:a=\"{ICAL}\" \
             xmlns:c=\"{CALDAV}\"><d:{op}><d:prop>{props}</d:prop></d:{op}></d:propertyupdate>"
        );
        let updates = xml::proppatch(body.as_bytes()).unwrap();
        s.apply(&updates, body.as_bytes())
    }

    #[test]
    fn settings_are_read_from_a_proppatch_and_reset_by_removing_them() {
        let mut s = Settings::default();
        assert!(patch(
            &mut s,
            "set",
            "<o:calendar-enabled>0</o:calendar-enabled><a:calendar-order>7</a:calendar-order>\
             <c:schedule-calendar-transp><c:transparent/></c:schedule-calendar-transp>\
             <c:calendar-timezone>TZ</c:calendar-timezone>",
        ));
        let want = Settings {
            enabled: false,
            position: Some(7),
            transparent: Some(true),
            timezone: Some("TZ".into()),
        };
        assert_eq!(s, want);
        assert!(!patch(&mut s, "set", "<d:displayname>x</d:displayname>"));
        assert_eq!(s, want);
        assert!(patch(
            &mut s,
            "remove",
            "<o:calendar-enabled/><a:calendar-order/><c:schedule-calendar-transp/>\
             <c:calendar-timezone/>",
        ));
        assert_eq!(s, Settings::default());
    }
}
