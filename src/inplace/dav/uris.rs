//! Nextcloud collection URIs (`personal`, `contacts`) ↔ Enoiko UUIDs.
//!
//! Tables `inplace.nc_calendars` / `inplace.nc_address_books`. A collection
//! without a row is addressed by its UUID, so calendars created in Enoiko's
//! own UI still show up, under their id.

use std::collections::HashMap;

use sqlx::PgPool;
use uuid::Uuid;

#[derive(Clone, Copy)]
pub enum Kind {
    Calendar,
    AddressBook,
}

impl Kind {
    // Constant SQL per kind — no identifier is ever built from input.
    fn list_sql(self) -> &'static str {
        match self {
            Kind::Calendar => {
                "SELECT calendar_id, uri FROM inplace.nc_calendars WHERE owner_id = $1"
            }
            Kind::AddressBook => {
                "SELECT address_book_id, uri FROM inplace.nc_address_books WHERE owner_id = $1"
            }
        }
    }
    fn insert_sql(self) -> &'static str {
        match self {
            Kind::Calendar => {
                "INSERT INTO inplace.nc_calendars (calendar_id, owner_id, uri) VALUES ($1, $2, $3) \
                 ON CONFLICT DO NOTHING"
            }
            Kind::AddressBook => {
                "INSERT INTO inplace.nc_address_books (address_book_id, owner_id, uri) \
                 VALUES ($1, $2, $3) ON CONFLICT DO NOTHING"
            }
        }
    }
}

/// id → uri for every mapped collection the account owns.
pub async fn list(
    pool: &PgPool,
    kind: Kind,
    owner: Uuid,
) -> Result<HashMap<Uuid, String>, sqlx::Error> {
    let rows: Vec<(Uuid, String)> = sqlx::query_as(kind.list_sql())
        .bind(owner)
        .fetch_all(pool)
        .await?;
    Ok(rows.into_iter().collect())
}

/// Record the URI of a collection. A URI already taken is left alone.
pub async fn insert(
    pool: &PgPool,
    kind: Kind,
    id: Uuid,
    owner: Uuid,
    uri: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query(kind.insert_sql())
        .bind(id)
        .bind(owner)
        .bind(uri)
        .execute(pool)
        .await?;
    Ok(())
}

/// The URI a collection is served under: its mapped URI, else its id.
pub fn uri_of(mapped: &HashMap<Uuid, String>, id: Uuid) -> String {
    mapped.get(&id).cloned().unwrap_or_else(|| id.to_string())
}

/// Resolve a URI among `candidates` (the collections the caller may see).
pub fn resolve(mapped: &HashMap<Uuid, String>, candidates: &[Uuid], uri: &str) -> Option<Uuid> {
    candidates
        .iter()
        .copied()
        .find(|id| uri_of(mapped, *id) == uri)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unmapped_collections_are_addressed_by_id() {
        let a = Uuid::new_v4();
        let b = Uuid::new_v4();
        let mapped = HashMap::from([(a, "personal".to_string())]);
        assert_eq!(resolve(&mapped, &[a, b], "personal"), Some(a));
        assert_eq!(resolve(&mapped, &[a, b], &b.to_string()), Some(b));
        // A mapped collection is no longer reachable by its id: one URI each.
        assert_eq!(resolve(&mapped, &[a, b], &a.to_string()), None);
        assert_eq!(resolve(&mapped, &[a, b], "contacts"), None);
    }
}
