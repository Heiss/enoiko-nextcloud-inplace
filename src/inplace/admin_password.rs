//! The login password over Basic auth, for the provisioning API only.
//!
//! Nextcloud asks for password confirmation before any change to accounts
//! or groups, and refuses an app password there; administration scripts
//! therefore send the administrator's login password. Enoiko's Nextcloud
//! door takes app passwords only, so this one door takes the password too,
//! with the same guards as a sign-in (decision
//! `inplace/docs/decisions/nc-provisioning.md`):
//!
//! * only while password sign-in is allowed by policy, only for an active,
//!   internal administrator with a password hash, and never for an account
//!   that moved to OPAQUE (the server cannot check that password);
//! * never for an account with a second factor: Basic auth carries no
//!   code, and Nextcloud refuses the same case;
//! * the sign-in lockout per account and address counts every failure;
//! * every refusal is an `auth.login_rejected` audit line with
//!   `door = "nc_provisioning"`.
//!
//! The caller it yields carries `admin:rw` and `sharing:ro` and nothing
//! else, and it exists for one request on the provisioning routes.

use std::sync::Arc;

use axum::http::{HeaderMap, header};
use base64::Engine;
use uuid::Uuid;

use crate::application::dtos::user_dto::CurrentCaller;
use crate::application::ports::auth_ports::PasswordHasherPort;
use crate::application::ports::scope_ports::{Access, Scope, ScopeSet};
use crate::common::di::AppState;
use crate::domain::entities::user::{CallerKind, UserRole};
use crate::infrastructure::services::password_hasher::Argon2PasswordHasher;

const DOOR: &str = "nc_provisioning";

/// `(user, password)` from a `Basic` header.
pub(super) fn basic_credentials(headers: &HeaderMap) -> Option<(String, String)> {
    let raw = headers.get(header::AUTHORIZATION)?.to_str().ok()?;
    let (scheme, value) = raw.split_once(' ')?;
    if !scheme.eq_ignore_ascii_case("basic") {
        return None;
    }
    let decoded = base64::engine::general_purpose::STANDARD
        .decode(value.trim())
        .ok()?;
    let text = String::from_utf8(decoded).ok()?;
    let (user, password) = text.split_once(':')?;
    Some((user.to_owned(), password.to_owned()))
}

#[derive(sqlx::FromRow)]
struct Candidate {
    id: Uuid,
    username: String,
    email: String,
    password_hash: Option<String>,
    opaque: bool,
}

fn rejected(reason: &'static str, login: &str, user: Option<Uuid>) {
    tracing::info!(
        target: "audit",
        event = "auth.login_rejected",
        reason,
        door = DOOR,
        attempted_username = %login,
        user_id = ?user,
        "🔐 provisioning login with the account password refused",
    );
}

/// The administrator `login` names, if `password` is their login
/// password and every guard above holds. `None` lets the request go on to
/// the app-password door.
pub(super) async fn verify(
    state: &AppState,
    login: &str,
    password: &str,
    client_ip: &str,
) -> Option<Arc<CurrentCaller>> {
    let auth = state.auth_service.as_ref()?;
    let svc = &auth.auth_application_service;
    let pool = state.db_pool.as_deref()?;
    if !svc.is_password_login_allowed() {
        rejected("password_login_disabled", login, None);
        return None;
    }
    let key = login.to_ascii_lowercase();
    if auth.login_lockout.check(&key, client_ip).is_err() {
        rejected("locked_out", login, None);
        return None;
    }
    let found: Option<Candidate> = sqlx::query_as(
        "SELECT u.id, u.username, u.email, u.password_hash,
                u.opaque_migrated_at IS NOT NULL AS opaque
           FROM auth.users u LEFT JOIN inplace.nc_uids n ON n.user_id = u.id
          WHERE NOT u.is_external AND u.username IS NOT NULL
            AND lower(coalesce(n.nc_uid, u.username)) = $1",
    )
    .bind(&key)
    .fetch_optional(pool)
    .await
    .ok()
    .flatten();
    let Some(c) = found else {
        // Not counted: an unknown name is the app-password door's case too.
        return None;
    };
    let hash = c.password_hash.as_deref().filter(|_| !c.opaque)?;
    // Parameters come from the hash itself; the ones here are unused.
    let ok = Argon2PasswordHasher::new(19_456, 2, 1)
        .verify_password(password, hash)
        .await
        .unwrap_or(false);
    if !ok {
        // An app password is not the login password: only count the
        // failure when the app-password door refuses too (the
        // middleware does that), so a script's app password does not
        // lock its owner out.
        return None;
    }
    let flags = svc.get_user_flags(c.id).await.ok()?;
    let kind = CallerKind::from_flags(&flags);
    if !flags.active {
        rejected("inactive", login, Some(c.id));
        return None;
    }
    if !kind.role().at_least(UserRole::Admin) {
        rejected("not_admin", login, Some(c.id));
        return None;
    }
    match super::totp::is_enabled(pool, c.id).await {
        Ok(false) => {}
        Ok(true) => {
            rejected("totp_required", login, Some(c.id));
            auth.login_lockout.record_failure(&key, client_ip);
            return None;
        }
        Err(_) => {
            rejected("totp_unknown", login, Some(c.id));
            return None;
        }
    }
    auth.login_lockout.record_success(&key, client_ip);
    Some(Arc::new(CurrentCaller {
        id: c.id,
        username: Arc::from(c.username.as_str()),
        email: Arc::from(c.email.as_str()),
        kind,
        dpop_jkt: None,
        token: Default::default(),
        scopes: ScopeSet::empty()
            .with(Scope::Admin, Access::ReadWrite)
            .with(Scope::Sharing, Access::ReadOnly),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_basic_headers_are_read() {
        let mut h = HeaderMap::new();
        h.insert(
            header::AUTHORIZATION,
            "Basic YWRtaW46cHc6eA==".parse().unwrap(),
        );
        assert_eq!(
            basic_credentials(&h),
            Some(("admin".to_owned(), "pw:x".to_owned()))
        );
        h.insert(header::AUTHORIZATION, "Bearer abc".parse().unwrap());
        assert_eq!(basic_credentials(&h), None);
    }
}
