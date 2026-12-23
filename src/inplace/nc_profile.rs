//! Display names of migrated Nextcloud accounts.
//!
//! Nextcloud shows an account by its display name (`Alice Uppercase`) in
//! OCS `cloud/user`, the DAV principal and `oc:owner-display-name`, and
//! falls back to the uid when none is set. Enoiko has no display names, so
//! the importer keeps them in `inplace.nc_profiles`.
//!
//! The Nextcloud auth middleware calls [`warm`] (one seam), which also
//! fills a cache keyed by the lowercased uid. That is what lets upstream's
//! synchronous PROPFIND writer, which only knows the owner's name, answer
//! [`display_name_for`] without a query of its own.

use std::sync::{Arc, LazyLock};
use std::time::Duration;

use sqlx::PgPool;
use uuid::Uuid;

/// user id → display name (`None`: no row). Same TTL as the uid cache.
static BY_USER: LazyLock<moka::sync::Cache<Uuid, Option<Arc<str>>>> = LazyLock::new(|| {
    moka::sync::Cache::builder()
        .max_capacity(100_000)
        .time_to_live(Duration::from_secs(60))
        .build()
});

/// lowercased uid → display name, for callers that only have the name.
static BY_UID: LazyLock<moka::sync::Cache<String, Arc<str>>> = LazyLock::new(|| {
    moka::sync::Cache::builder()
        .max_capacity(100_000)
        .time_to_live(Duration::from_secs(120))
        .build()
});

async fn lookup(pool: Option<&PgPool>, user_id: Uuid) -> Option<Arc<str>> {
    if let Some(hit) = BY_USER.get(&user_id) {
        return hit;
    }
    let row: Result<Option<String>, sqlx::Error> =
        sqlx::query_scalar("SELECT display_name FROM inplace.nc_profiles WHERE user_id = $1")
            .bind(user_id)
            .fetch_optional(pool?)
            .await;
    match row {
        Ok(name) => {
            let name = name.filter(|n| !n.trim().is_empty()).map(Arc::from);
            BY_USER.insert(user_id, name.clone());
            name
        }
        Err(e) => {
            tracing::warn!(
                target: "oxicloud::inplace",
                user_id = %user_id,
                error = %e,
                "display name lookup failed; showing the uid"
            );
            None
        }
    }
}

/// The display name of `user_id`, whose Nextcloud uid is `uid`; the uid
/// when the account has none (Nextcloud's own fallback).
pub async fn display_name(pool: Option<&PgPool>, user_id: Uuid, uid: &str) -> Arc<str> {
    let name = lookup(pool, user_id)
        .await
        .unwrap_or_else(|| Arc::from(uid));
    BY_UID.insert(uid.to_ascii_lowercase(), Arc::clone(&name));
    name
}

/// Resolve and cache the display name at authentication time.
pub async fn warm(pool: Option<&PgPool>, user_id: Uuid, uid: &str) {
    display_name(pool, user_id, uid).await;
}

/// Give `user_id` another display name. Call [`forget`] once it is stored.
pub async fn rename(
    db: impl sqlx::PgExecutor<'_>,
    user_id: Uuid,
    name: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO inplace.nc_profiles (user_id, display_name) VALUES ($1, $2)
         ON CONFLICT (user_id) DO UPDATE SET display_name = EXCLUDED.display_name, updated_at = now()",
    )
    .bind(user_id)
    .bind(name.trim())
    .execute(db)
    .await
    .map(|_| ())
}

/// Drop the cached display name of `user_id` (uid `uid`) after it changed.
pub fn forget(user_id: Uuid, uid: &str) {
    BY_USER.invalidate(&user_id);
    BY_UID.invalidate(&uid.to_ascii_lowercase());
}

/// The cached display name of the account named `owner` (any case), or
/// `owner` itself.
pub fn display_name_for(owner: &str) -> Arc<str> {
    BY_UID
        .get(&owner.to_ascii_lowercase())
        .unwrap_or_else(|| Arc::from(owner))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn without_a_row_the_uid_is_shown_and_cached_case_insensitively() {
        let id = Uuid::new_v4();
        let uid = format!("Nobody{}", id.simple());
        assert_eq!(&*display_name(None, id, &uid).await, uid.as_str());
        assert_eq!(&*display_name_for(&uid.to_lowercase()), uid.as_str());
    }

    #[test]
    fn an_unknown_owner_is_shown_as_itself() {
        assert_eq!(&*display_name_for("never-warmed"), "never-warmed");
    }
}
