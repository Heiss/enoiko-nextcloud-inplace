//! Calendars and address books others share with the caller.
//!
//! Nextcloud lists them in the recipient's own home as
//! `<owner's uri>_shared_by_<owner's uid>`, with the owner's name behind the
//! collection's. A recipient names and colours a calendar for themselves, and
//! `DELETE` takes it out of their home only.
//!
//! Decision: `inplace/docs/decisions/nc-shared-collections.md`.

use std::collections::HashMap;

use axum::{extract::Request, http::StatusCode, response::Response};
use sqlx::PgPool;
use uuid::Uuid;

use super::uris::Kind;
use super::webcal::{failed, read, text};
use super::xml::{self, DAV, ICAL, OC, Value};
use crate::application::adapters::webdav_adapter::QualifiedName;

/// A collection someone else shares with the caller, as Nextcloud shows it.
#[derive(Clone, Debug, sqlx::FromRow)]
pub struct Shared {
    id: Uuid,
    owner_uri: String,
    pub owner_uid: String,
    owner_name: String,
    /// The recipient's own name and colour for it.
    own_name: Option<String>,
    pub own_color: Option<String>,
    /// The recipient unsubscribed, and it was not shared with them anew since.
    left: bool,
}

impl Shared {
    fn uri(&self) -> String {
        format!("{}_shared_by_{}", self.owner_uri, self.owner_uid)
    }

    /// The name its recipient sees; `name` is the owner's.
    pub fn name(&self, name: &str) -> String {
        self.own_name
            .clone()
            .unwrap_or_else(|| format!("{name} ({})", self.owner_name))
    }
}

/// Of `ids`, those that belong to somebody else.
async fn shared(
    pool: &PgPool,
    kind: Kind,
    caller: Uuid,
    ids: &[Uuid],
) -> Result<HashMap<Uuid, Shared>, sqlx::Error> {
    let rows: Vec<Shared> = sqlx::query_as(sql(kind))
        .bind(caller)
        .bind(ids)
        .fetch_all(pool)
        .await?;
    Ok(rows.into_iter().map(|s| (s.id, s)).collect())
}

/// Give what others share among `ids` its URI in `mapped`, and say which of
/// those the caller has left.
pub async fn add(
    pool: &PgPool,
    kind: Kind,
    caller: Uuid,
    ids: &[Uuid],
    mapped: &mut HashMap<Uuid, String>,
) -> Result<HashMap<Uuid, Shared>, sqlx::Error> {
    // The caller's own are nearly always all there is.
    if ids.iter().all(|id| mapped.contains_key(id)) {
        return Ok(HashMap::new());
    }
    let found = shared(pool, kind, caller, ids).await?;
    mapped.extend(found.iter().map(|(id, s)| (*id, s.uri())));
    Ok(found)
}

pub fn has_left(shared: &HashMap<Uuid, Shared>, id: &str) -> bool {
    id.parse()
        .is_ok_and(|id: Uuid| shared.get(&id).is_some_and(|s| s.left))
}

/// The calendar of somebody else's that has this URI in `user`'s home once it
/// is shared with them. For the importer: whether it is, is not asked.
pub async fn shared_as(pool: &PgPool, user: Uuid, uri: &str) -> Result<Option<Uuid>, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT m.calendar_id
           FROM inplace.nc_calendars m
           JOIN inplace.nc_uids n ON n.user_id = m.owner_id
          WHERE m.owner_id <> $1 AND m.uri || '_shared_by_' || n.nc_uid = $2",
    )
    .bind(user)
    .bind(uri)
    .fetch_optional(pool)
    .await
}

/// The recipient's own name or colour for a calendar; `None` leaves it.
pub async fn customise(
    pool: &PgPool,
    calendar: Uuid,
    user: Uuid,
    name: Option<&str>,
    color: Option<&str>,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO inplace.nc_calendar_recipients AS r (calendar_id, user_id, name, color)
         VALUES ($1, $2, $3, $4)
         ON CONFLICT (calendar_id, user_id) DO UPDATE
            SET name = COALESCE($3, r.name), color = COALESCE($4, r.color)",
    )
    .bind(calendar)
    .bind(user)
    .bind(name)
    .bind(color)
    .execute(pool)
    .await?;
    Ok(())
}

/// The recipient no longer wants a calendar shared with them. The grant
/// stays, as when they remove a shared folder; shared with them anew, the
/// calendar comes back.
pub async fn leave(pool: &PgPool, calendar: Uuid, user: Uuid) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO inplace.nc_calendar_recipients (calendar_id, user_id, left_at)
         VALUES ($1, $2, now())
         ON CONFLICT (calendar_id, user_id) DO UPDATE SET left_at = now()",
    )
    .bind(calendar)
    .bind(user)
    .execute(pool)
    .await?;
    Ok(())
}

fn sql(kind: Kind) -> &'static str {
    match kind {
        Kind::Calendar => {
            "SELECT c.id, COALESCE(m.uri, c.id::text) AS owner_uri,
                        COALESCE(n.nc_uid, o.username) AS owner_uid,
                        COALESCE(p.display_name, n.nc_uid, o.username) AS owner_name,
                        r.name AS own_name, r.color AS own_color,
                        r.left_at IS NOT NULL AND NOT EXISTS (
                            SELECT 1 FROM storage.role_grants g
                             WHERE g.subject_type = 'user' AND g.subject_id = $1
                               AND g.resource_type = 'calendar' AND g.resource_id = c.id
                               AND g.granted_at > r.left_at) AS \"left\"
                   FROM caldav.calendars c
                   JOIN auth.users o ON o.id = c.owner_id
                   LEFT JOIN inplace.nc_calendars m ON m.calendar_id = c.id
                   LEFT JOIN inplace.nc_uids n
                          ON n.user_id = o.id AND LOWER(n.nc_uid) = o.username
                   LEFT JOIN inplace.nc_profiles p ON p.user_id = o.id
                   LEFT JOIN inplace.nc_calendar_recipients r
                          ON r.calendar_id = c.id AND r.user_id = $1
                  WHERE c.id = ANY($2) AND c.owner_id <> $1"
        }
        Kind::AddressBook => {
            "SELECT b.id, COALESCE(m.uri, b.id::text) AS owner_uri,
                        COALESCE(n.nc_uid, o.username) AS owner_uid,
                        COALESCE(p.display_name, n.nc_uid, o.username) AS owner_name,
                        NULL::text AS own_name, NULL::text AS own_color, FALSE AS \"left\"
                   FROM carddav.address_books b
                   JOIN auth.users o ON o.id = b.owner_id
                   LEFT JOIN inplace.nc_address_books m ON m.address_book_id = b.id
                   LEFT JOIN inplace.nc_uids n
                          ON n.user_id = o.id AND LOWER(n.nc_uid) = o.username
                   LEFT JOIN inplace.nc_profiles p ON p.user_id = o.id
                  WHERE b.id = ANY($2) AND b.owner_id <> $1"
        }
    }
}
/// `oc:owner-principal`, which is no address but Nextcloud's internal name.
pub fn owner_principal(uid: &str) -> String {
    format!("principals/users/{uid}")
}

/// The properties that say whose a shared collection is, and whether it may
/// be written. `false`: `n` is none of them.
pub fn sharing_prop(
    r: &mut xml::Response,
    n: &QualifiedName,
    caller: &str,
    shared: Option<(&Shared, bool)>,
) -> bool {
    match (n.namespace.as_str(), n.name.as_str(), shared) {
        (DAV, "owner", None) => r.found(n, Value::href(&super::principal_href(caller))),
        (DAV, "owner", Some((s, _))) => {
            r.found(n, Value::href(&super::principal_href(&s.owner_uid)))
        }
        (OC, "owner-principal", Some((s, _))) => {
            r.found(n, Value::Text(owner_principal(&s.owner_uid)))
        }
        // `1`, or there and empty.
        (OC, "read-only", Some((_, writable))) => {
            r.found(n, Value::Text(if writable { "" } else { "1" }.into()))
        }
        _ => return false,
    }
    true
}

/// `PROPPATCH` on a shared calendar changes what its recipient sees. Whatever
/// else a client sets is acknowledged, as Nextcloud does, and not kept.
pub async fn proppatch(
    pool: &PgPool,
    caller: Uuid,
    calendar: Uuid,
    href: &str,
    req: Request,
) -> Response {
    let body = match read(req).await {
        Ok(b) => b,
        Err(r) => return r,
    };
    let Some(updates) = xml::proppatch(&body) else {
        return super::status(StatusCode::BAD_REQUEST);
    };
    let name = text(&updates, DAV, "displayname");
    let color = text(&updates, ICAL, "calendar-color");
    if (name.is_some() || color.is_some())
        && let Err(e) = customise(pool, calendar, caller, name.as_deref(), color.as_deref()).await
    {
        return failed("saving a recipient's calendar settings", &e);
    }
    let mut r = xml::Response::new(href);
    for (n, _) in &updates {
        r.found(n, Value::Empty);
    }
    super::multistatus_response(xml::multistatus(&[r]))
}

/// `DELETE` on a shared calendar.
pub async fn delete(pool: &PgPool, caller: Uuid, calendar: Uuid) -> Response {
    match leave(pool, calendar, caller).await {
        Ok(()) => super::status(StatusCode::NO_CONTENT),
        Err(e) => failed("leaving a shared calendar", &e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_shared_collection_is_named_after_its_owner() {
        // Pins what the move rehearsal found: shared calendars came under
        // their UUID, so phones dropped the one they knew.
        let mut s = Shared {
            id: Uuid::nil(),
            owner_uri: "work".into(),
            owner_uid: "Alice".into(),
            owner_name: "Alice Uppercase".into(),
            own_name: None,
            own_color: None,
            left: false,
        };
        assert_eq!(s.uri(), "work_shared_by_Alice");
        assert_eq!(s.name("Work"), "Work (Alice Uppercase)");
        s.own_name = Some("Mine".into());
        assert_eq!(s.name("Work"), "Mine");
    }
}
