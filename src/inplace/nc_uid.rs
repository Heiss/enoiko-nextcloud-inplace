//! Case-preserving Nextcloud uids.
//!
//! Nextcloud keeps a uid exactly as it was created (`Alice`); Enoiko stores
//! usernames canonical lowercase (`docs/plan/username-lowercase.md`). A
//! client configured against Nextcloud keeps the uid from OCS `cloud/user`
//! and splices it into every DAV path it builds, and compares the hrefs it
//! gets back against it. So the Nextcloud surface must echo the uid as
//! Nextcloud spelled it, whichever spelling the client logged in with.
//!
//! `inplace.nc_uids` holds that spelling, one row per migrated account,
//! written by the Nextcloud importer. An account without a row is one that
//! was created in Enoiko, and its uid is its username. A row whose uid is
//! not the username up to ASCII case is ignored: the username is what
//! Basic auth resolves, so a uid that differs in more than case could
//! never have been reached through this surface anyway.
//!
//! Decision: `inplace/docs/decisions/case-preserving-nc-uid.md`.

use std::sync::{Arc, LazyLock};
use std::time::Duration;

use sqlx::PgPool;
use uuid::Uuid;

/// user id → uid. Short TTL so a row the importer writes while the server
/// runs takes effect within a minute, without an invalidation hook.
static NC_UID_CACHE: LazyLock<moka::sync::Cache<Uuid, Arc<str>>> = LazyLock::new(|| {
    moka::sync::Cache::builder()
        .max_capacity(100_000)
        .time_to_live(Duration::from_secs(60))
        .build()
});

/// The uid Nextcloud clients know this account by.
///
/// Falls back to `username` when there is no row, no pool, or the lookup
/// fails: the lowercase username is what upstream Enoiko answers, so a
/// failure degrades to upstream behaviour rather than refusing the request.
pub async fn resolve(pool: Option<&PgPool>, user_id: Uuid, username: &Arc<str>) -> Arc<str> {
    if let Some(uid) = NC_UID_CACHE.get(&user_id) {
        return uid;
    }
    let Some(pool) = pool else {
        return Arc::clone(username);
    };
    let row: Result<Option<String>, sqlx::Error> =
        sqlx::query_scalar("SELECT nc_uid FROM inplace.nc_uids WHERE user_id = $1")
            .bind(user_id)
            .fetch_optional(pool)
            .await;
    let uid = match row {
        Ok(Some(uid)) => pick(user_id, username, uid),
        Ok(None) => Arc::clone(username),
        Err(e) => {
            tracing::warn!(
                target: "oxicloud::inplace",
                user_id = %user_id,
                error = %e,
                "nc uid lookup failed; answering with the username"
            );
            // Not cached: the next request retries.
            return Arc::clone(username);
        }
    };
    NC_UID_CACHE.insert(user_id, Arc::clone(&uid));
    uid
}

fn pick(user_id: Uuid, username: &Arc<str>, uid: String) -> Arc<str> {
    if uid.eq_ignore_ascii_case(username) {
        Arc::from(uid)
    } else {
        tracing::warn!(
            target: "oxicloud::inplace",
            user_id = %user_id,
            username = %username,
            nc_uid = %uid,
            "inplace.nc_uids row differs from the username in more than case; ignored"
        );
        Arc::clone(username)
    }
}

/// Re-attach a drive marker (`user~<drive>`) to the uid, so the wire
/// username keeps the shape `NcSession::raw_username` documents.
pub fn with_marker(uid: &str, drive_marker: Option<&str>) -> String {
    match drive_marker {
        Some(m) => format!("{uid}~{m}"),
        None => uid.to_owned(),
    }
}

/// `/remote.php/dav/<surface>/<user>/…` names the session's account.
/// Case-insensitive like Nextcloud's own login lookup; the hrefs this
/// server answers with use the stored spelling either way.
pub fn url_user_matches(url_user: &str, raw_username: &str) -> bool {
    url_user.eq_ignore_ascii_case(raw_username)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pick_keeps_a_case_variant_of_the_username() {
        let username: Arc<str> = Arc::from("alice");
        assert_eq!(&*pick(Uuid::nil(), &username, "Alice".into()), "Alice");
    }

    #[test]
    fn pick_ignores_a_uid_that_differs_beyond_case() {
        // Regression guard: a uid that is not the username up to case would
        // put a name into hrefs that Basic auth can never resolve back.
        let username: Arc<str> = Arc::from("alice");
        assert_eq!(&*pick(Uuid::nil(), &username, "alice2".into()), "alice");
    }

    #[test]
    fn marker_is_reattached() {
        assert_eq!(with_marker("Alice", Some("abc")), "Alice~abc");
        assert_eq!(with_marker("Alice", None), "Alice");
    }

    #[test]
    fn url_user_compares_without_case() {
        assert!(url_user_matches("alice", "Alice"));
        assert!(url_user_matches("Alice", "Alice"));
        assert!(!url_user_matches("bob", "Alice"));
    }
}
