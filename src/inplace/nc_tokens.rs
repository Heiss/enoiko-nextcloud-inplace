//! App passwords that clients were given by Nextcloud keep working.
//!
//! Nextcloud stores `sha512(token + secret)`, where `secret` is the
//! instance's own (config.php). The token itself is nowhere, so it cannot be
//! re-hashed with Argon2; the importer copies the digest into an ordinary
//! `auth.app_passwords` row instead, marked by [`HASH_TAG`] and found by a
//! prefix derived from the digest. Everything else about the row is
//! upstream's: the account sees the device in its list, can revoke or rotate
//! it, and scopes and idle expiry apply.
//!
//! A fast hash is sound here because the input is not a human password:
//! Nextcloud tokens carry well over 128 bits of randomness.
//!
//! Decision: `inplace/docs/decisions/nc-app-passwords-keep-working.md`.

use sha2::{Digest, Sha512};
use sqlx::PgPool;
use subtle::ConstantTimeEq;
use uuid::Uuid;

/// Marks a `password_hash` as Nextcloud's digest. Not a PHC string any
/// Argon2 parser accepts, so the two can never be confused.
const HASH_TAG: &str = "$nc-sha512$";
/// `prefix` values of upstream's own credentials start with `oxicloud-` or
/// are eight upper-case characters, so this one is disjoint from both.
const PREFIX_TAG: &str = "nc:";

/// `(password_hash, prefix)` of a row for a Nextcloud `oc_authtoken.token`.
pub fn row_for_digest(hex_digest: &str) -> (String, String) {
    let short = hex_digest.get(..16).unwrap_or(hex_digest);
    (
        format!("{HASH_TAG}{hex_digest}"),
        format!("{PREFIX_TAG}{short}"),
    )
}

/// Nextcloud's digest of a presented token.
pub fn digest(token: &str, secret: &str) -> String {
    let mut h = Sha512::new();
    h.update(token.as_bytes());
    h.update(secret.as_bytes());
    hex::encode(h.finalize())
}

/// `(value_to_verify, prefix_to_look_up)` when `password` is a migrated
/// token of `user_id`; `None` sends the caller down upstream's path.
pub async fn resolve(pool: &PgPool, user_id: Uuid, password: &str) -> Option<(String, String)> {
    let secret: Option<String> = sqlx::query_scalar("SELECT secret FROM inplace.nc_instance")
        .fetch_optional(pool)
        .await
        .unwrap_or_else(|e| {
            tracing::warn!(target: "oxicloud::inplace", error = %e, "nc_instance lookup failed");
            None
        });
    let (hash, prefix) = row_for_digest(&digest(password, &secret?));
    let known: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM auth.app_passwords WHERE user_id = $1 AND prefix = $2)",
    )
    .bind(user_id)
    .bind(&prefix)
    .fetch_one(pool)
    .await
    .unwrap_or(false);
    known.then_some((hash, prefix))
}

/// Whether a stored hash is a Nextcloud digest equal to `resolved`, the
/// value [`resolve`] computed.
pub fn matches(stored: &str, resolved: &str) -> bool {
    stored.starts_with(HASH_TAG) && bool::from(stored.as_bytes().ct_eq(resolved.as_bytes()))
}

/// The username of the account a client signs in to as `login`, when that
/// is not its uid: Nextcloud also accepts the e-mail address, and a client
/// keeps sending whatever it was set up with.
pub async fn login_alias(pool: &PgPool, login: &str) -> Option<String> {
    sqlx::query_scalar(
        "SELECT u.username FROM inplace.nc_login_names n JOIN auth.users u ON u.id = n.user_id
          WHERE n.login_name = LOWER($1)",
    )
    .bind(login)
    .fetch_optional(pool)
    .await
    .unwrap_or_else(|e| {
        tracing::warn!(target: "oxicloud::inplace", error = %e, "login name lookup failed");
        None
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn digest_is_nextclouds() {
        // php -r 'echo hash("sha512", "token"."secret");'
        assert!(digest("token", "secret").starts_with("245b37b86642af40"));
        assert_eq!(digest("token", "secret").len(), 128);
    }

    #[test]
    fn a_stolen_hash_is_not_a_password() {
        // Whoever reads the table must not be able to log in with what is in
        // it: presenting the stored value hashes it again.
        let (stored, _) = row_for_digest(&digest("token", "secret"));
        let (again, _) = row_for_digest(&digest(&stored, "secret"));
        assert!(matches(&stored, &stored.clone()));
        assert!(!matches(&stored, &again));
        // And an Argon2 row never takes this path.
        assert!(!matches("$argon2id$v=19$x", "$argon2id$v=19$x"));
    }
}
