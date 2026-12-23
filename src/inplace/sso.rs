//! Which account a single sign-on belongs to, for a server that took over a
//! Nextcloud whose users signed in through `user_oidc`.
//!
//! Nextcloud does not look at the subject or the e-mail address. It computes
//! the uid from one claim of the ID token (`sub`, unless the provider names
//! another), by default hashed together with the provider's number, and that
//! uid is the account, also when it is a local one with a password. The
//! importer brings the providers' rules (`inplace.nc_oidc_providers`), so the
//! first sign-in here finds the account the same way; from then on issuer and
//! subject identify it, as for every Enoiko account.
//!
//! The same rule recognises somebody whose account is still in Nextcloud
//! (`inplace.nc_accounts`). They are turned away: a new, empty account under
//! their name would stand in the way of their import.
//!
//! Decision: `inplace/docs/decisions/nc-oidc-sign-in.md`.

use std::sync::Arc;

use axum::Router;
use axum::response::Redirect;
use axum::routing::{get, post};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde_json::Value;
use sha2::{Digest, Sha256};
use sqlx::PgPool;
use uuid::Uuid;

use crate::application::ports::auth_ports::{OidcIdClaims, UserStoragePort};
use crate::common::di::AppState;
use crate::domain::errors::DomainError;
use crate::infrastructure::repositories::pg::UserPgRepository;
use crate::interfaces::api::handlers::auth_handler;

/// Where `user_oidc` has the identity provider send the browser back to.
const CALLBACK: &str = "/apps/user_oidc/code";
/// Set by the importer together with the provider's other settings.
pub const NC_CALLBACK_SETTING: &str = "oidc.nextcloud_callback";

/// What the identity provider and people's bookmarks call Nextcloud by, so
/// that nothing has to change there.
pub fn routes() -> Router<Arc<AppState>> {
    let mut r = Router::new();
    for prefix in ["", "/index.php"] {
        r = r
            .route(
                &format!("{prefix}{CALLBACK}"),
                get(auth_handler::oidc_callback),
            )
            .route(
                &format!("{prefix}/apps/user_oidc/login/{{provider}}"),
                get(start),
            )
            .route(
                &format!("{prefix}/apps/user_oidc/backchannel-logout/{{provider}}"),
                post(auth_handler::oidc_backchannel_logout),
            );
    }
    r
}

async fn start() -> Redirect {
    Redirect::temporary(&format!(
        "{}/api/auth/oidc/authorize",
        crate::common::config::server_base_path()
    ))
}

/// The callback address for settings that came from Nextcloud: the one its
/// identity provider already knows.
pub fn callback_url(
    settings: &std::collections::HashMap<String, String>,
    base: &str,
    own: String,
) -> String {
    match settings.get(NC_CALLBACK_SETTING).map(String::as_str) {
        Some("true") => format!("{}{CALLBACK}", base.trim_end_matches('/')),
        _ => own,
    }
}

#[derive(Debug, PartialEq)]
pub enum Claim {
    /// This account, now linked to the identity.
    Account(Uuid),
    /// Nobody Nextcloud knew, or not Nextcloud's provider.
    Unknown,
    /// The `login_error` to show.
    Refused(&'static str),
}

/// How one of Nextcloud's providers names accounts.
#[derive(Clone, Debug, PartialEq, sqlx::FromRow)]
pub struct Rule {
    pub id: i64,
    pub issuer: String,
    pub client_id: String,
    pub uid_claim: String,
    pub unique_uid: bool,
    /// Whether it also signs in to accounts that have a password.
    pub local_accounts: bool,
}

impl Rule {
    fn uid(&self, token: &Value) -> Option<String> {
        let value = mapped(token, &self.uid_claim)?;
        Some(if self.unique_uid {
            hex::encode(Sha256::digest(format!("{}_0_{value}", self.id)))
        } else {
            value
        })
    }
}

/// `claim` of the token; also as Nextcloud's `a.b | c`, the first that is
/// there, with dots leading into objects.
fn mapped(token: &Value, claim: &str) -> Option<String> {
    let text = |v: &Value| match v {
        Value::String(s) if !s.is_empty() => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    };
    token.get(claim).and_then(text).or_else(|| {
        claim.split('|').map(str::trim).find_map(|path| {
            token.get(path).and_then(text).or_else(|| {
                path.split('.')
                    .try_fold(token, |v, key| v.get(key))
                    .and_then(text)
            })
        })
    })
}

fn same_issuer(a: &str, b: &str) -> bool {
    a.trim_end_matches('/') == b.trim_end_matches('/')
}

fn same_host(a: &str, b: &str) -> bool {
    match (url::Url::parse(a), url::Url::parse(b)) {
        (Ok(a), Ok(b)) => a.origin().is_tuple() && a.origin() == b.origin(),
        _ => false,
    }
}

/// The provider this token is from, and whether it is certainly the same.
/// Not certain: another issuer on the same host. Some identity providers have
/// one per application, and Enoiko may have been given its own.
fn pick<'a>(rules: &'a [Rule], issuer: &str, token: &Value) -> Option<(&'a Rule, bool)> {
    let for_client = |r: &&Rule| match token.get("aud") {
        Some(Value::Array(a)) => a.iter().any(|v| v.as_str() == Some(&r.client_id)),
        Some(v) => v.as_str() == Some(&r.client_id),
        None => false,
    };
    let only = |found: Vec<&'a Rule>| match found[..] {
        [one] => Some(one),
        _ => found.into_iter().find(for_client),
    };
    let exact = rules.iter().filter(|r| same_issuer(&r.issuer, issuer));
    let near = rules.iter().filter(|r| same_host(&r.issuer, issuer));
    only(exact.collect())
        .map(|r| (r, true))
        .or_else(|| only(near.collect()).map(|r| (r, false)))
}

/// The payload of an ID token `OidcService` has validated already. Read
/// again because any claim can name the account, not only the standard ones.
fn payload(id_token: &str) -> Option<Value> {
    let part = id_token.split('.').nth(1)?;
    serde_json::from_slice(&URL_SAFE_NO_PAD.decode(part.trim_end_matches('=')).ok()?).ok()
}

/// Find the imported account of an identity no account is linked to yet, and
/// link it. `claims` must be the validated claims of `id_token`.
pub async fn claim(
    users: &UserPgRepository,
    claims: &OidcIdClaims,
    id_token: &str,
) -> Result<Claim, DomainError> {
    let pool = users.pool();
    let db = |e: sqlx::Error| DomainError::internal_error("NextcloudSso", e.to_string());
    let rules: Vec<Rule> = sqlx::query_as(
        "SELECT id, issuer, client_id, uid_claim, unique_uid, local_accounts
           FROM inplace.nc_oidc_providers",
    )
    .fetch_all(pool)
    .await
    .map_err(db)?;
    let token = payload(id_token).unwrap_or_default();
    let Some((rule, certain)) = pick(&rules, &claims.iss, &token) else {
        return Ok(Claim::Unknown);
    };
    let refused = |reason: &'static str, uid: &str| {
        tracing::info!(target: "audit", event = "nextcloud_sso.refused", reason,
            nc_uid = uid, federation_issuer = %claims.iss, federation_subject = %claims.sub,
            "👮🏻‍♂️ sign-in with a Nextcloud identity refused");
    };
    let Some(uid) = rule.uid(&token) else {
        if !certain {
            return Ok(Claim::Unknown);
        }
        refused("uid_claim_missing", "");
        return Ok(Claim::Refused("callback_denied"));
    };

    // Without regard to case, as Nextcloud finds its local accounts.
    let here: Option<(Uuid, Option<String>, bool)> = sqlx::query_as(
        "SELECT n.user_id, i.state, COALESCE(a.local, FALSE)
           FROM inplace.nc_uids n
           LEFT JOIN inplace.nc_imports i ON i.user_id = n.user_id
           LEFT JOIN inplace.nc_accounts a ON a.nc_uid = n.nc_uid
          WHERE LOWER(n.nc_uid) = LOWER($1)",
    )
    .bind(&uid)
    .fetch_optional(pool)
    .await
    .map_err(db)?;
    let (user_id, local) = match here {
        Some((id, state, local)) if state.as_deref() == Some("done") => (id, local),
        half_there => {
            let waiting: bool = sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM inplace.nc_accounts a
                    WHERE LOWER(a.nc_uid) = LOWER($1) AND NOT EXISTS
                      (SELECT 1 FROM inplace.nc_imports i
                        WHERE i.nc_uid = a.nc_uid AND i.state = 'done'))",
            )
            .bind(&uid)
            .fetch_one(pool)
            .await
            .map_err(db)?;
            if waiting || half_there.is_some() {
                refused("account_not_moved_yet", &uid);
                return Ok(Claim::Refused("nextcloud_account_not_moved"));
            }
            return Ok(Claim::Unknown);
        }
    };
    if local && !rule.local_accounts {
        refused("local_account", &uid);
        return Ok(Claim::Refused("already_linked_elsewhere"));
    }

    let user = UserStoragePort::get_user_by_id(users, user_id).await?;
    match (user.federation_subject(), user.federation_issuer()) {
        (None, _) if certain => {
            users
                .link_federation_identity(user_id, "oidc", &claims.iss, &claims.sub)
                .await?;
        }
        // Upstream's match by a verified e-mail address may still do it.
        (None, _) => return Ok(Claim::Unknown),
        (Some(sub), Some(iss)) if sub == claims.sub && (certain || same_host(iss, &claims.iss)) => {
            users.rebind_federation_issuer(user_id, &claims.iss).await?;
        }
        // Nextcloud would let them in: whoever carries the name now has the
        // account. Here a name that went to somebody else opens nothing.
        _ => {
            refused("linked_to_another_subject", &uid);
            return Ok(Claim::Refused("already_linked_elsewhere"));
        }
    }
    tracing::info!(target: "audit", event = "nextcloud_sso.linked", user_id = %user_id,
        nc_uid = %uid, federation_issuer = %claims.iss, federation_subject = %claims.sub,
        "👮🏻‍♂️ identity linked to the account Nextcloud gives it");
    Ok(Claim::Account(user_id))
}

/// Remember what the sign-in needs to know about the Nextcloud: every
/// account it has (`local`: with a row of its own in `oc_users`) and its
/// providers' rules.
pub async fn remember(
    pool: &PgPool,
    accounts: &[(String, bool)],
    rules: &[Rule],
) -> Result<(), sqlx::Error> {
    let mut tx = pool.begin().await?;
    let (uids, local): (Vec<&str>, Vec<bool>) =
        accounts.iter().map(|(u, l)| (u.as_str(), *l)).unzip();
    sqlx::query("DELETE FROM inplace.nc_accounts")
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "INSERT INTO inplace.nc_accounts (nc_uid, local)
         SELECT * FROM UNNEST($1::text[], $2::bool[])",
    )
    .bind(uids)
    .bind(local)
    .execute(&mut *tx)
    .await?;
    sqlx::query("DELETE FROM inplace.nc_oidc_providers")
        .execute(&mut *tx)
        .await?;
    for r in rules {
        sqlx::query(
            "INSERT INTO inplace.nc_oidc_providers
                (id, issuer, client_id, uid_claim, unique_uid, local_accounts)
             VALUES ($1, $2, $3, $4, $5, $6)",
        )
        .bind(r.id)
        .bind(&r.issuer)
        .bind(&r.client_id)
        .bind(&r.uid_claim)
        .bind(r.unique_uid)
        .bind(r.local_accounts)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn rule(id: i64, issuer: &str, client: &str, claim: &str, unique: bool) -> Rule {
        Rule {
            id,
            issuer: issuer.into(),
            client_id: client.into(),
            uid_claim: claim.into(),
            unique_uid: unique,
            local_accounts: true,
        }
    }

    /// The uids are what the reference (user_oidc 8.11.0) made of real
    /// sign-ins. One digit off and everybody gets a new, empty account.
    #[test]
    fn uids_are_nextclouds() {
        let token = json!({"sub": "S-1", "preferred_username": "Ida"});
        assert_eq!(
            rule(2, "", "", "sub", true).uid(&token).unwrap(),
            "a0a63ffc221d370cf64349c0afed53af749fba34124346745a42bbe04c7cfb95"
        );
        assert_eq!(
            rule(4, "", "", "preferred_username", true)
                .uid(&token)
                .unwrap(),
            "3a2d83a787134ef61f4ee3d55cc459dd825cd335c745a61f194c7e078ca3e8c0"
        );
        assert_eq!(
            rule(3, "", "", "preferred_username", false)
                .uid(&token)
                .unwrap(),
            "Ida"
        );
        assert_eq!(rule(3, "", "", "nickname", false).uid(&token), None);
    }

    #[test]
    fn claims_may_be_nested_or_have_a_fallback() {
        let token = json!({"a": {"b": "deep"}, "https://x.example/uid": "flat", "n": 7, "e": ""});
        assert_eq!(mapped(&token, "a.b").as_deref(), Some("deep"));
        assert_eq!(
            mapped(&token, "https://x.example/uid").as_deref(),
            Some("flat")
        );
        assert_eq!(mapped(&token, "e | c.d | a.b").as_deref(), Some("deep"));
        assert_eq!(mapped(&token, "n").as_deref(), Some("7"));
        assert_eq!(mapped(&token, "a"), None);
    }

    #[test]
    fn a_rule_holds_for_its_own_provider_only() {
        let nc = "https://idp.example/application/o/nextcloud/";
        let rules = [rule(1, nc, "nc", "sub", false)];
        let token = json!({"aud": "nc"});
        let of = |iss: &str| pick(&rules, iss, &token).map(|(r, certain)| (r.id, certain));
        assert_eq!(of(nc.trim_end_matches('/')), Some((1, true)));
        assert_eq!(
            of("https://idp.example/application/o/enoiko/"),
            Some((1, false))
        );
        // Anybody can call themselves anything at another provider.
        assert_eq!(of("https://other.example/application/o/nextcloud/"), None);
        assert_eq!(of("http://idp.example/application/o/nextcloud/"), None);
    }

    #[test]
    fn of_two_clients_at_one_issuer_the_token_names_one() {
        let iss = "https://idp.example";
        let rules = [
            rule(1, iss, "a", "sub", true),
            rule(2, iss, "b", "sub", true),
        ];
        let of = |t: Value| pick(&rules, iss, &t).map(|(r, _)| r.id);
        assert_eq!(of(json!({"aud": "b"})), Some(2));
        assert_eq!(of(json!({"aud": ["x", "a"]})), Some(1));
        assert_eq!(of(json!({"aud": "c"})), None);
    }

    #[test]
    fn the_callback_is_nextclouds_only_for_settings_from_there() {
        let own = || "https://c.example/api/auth/oidc/callback".to_string();
        let mut set = std::collections::HashMap::new();
        assert_eq!(callback_url(&set, "https://c.example/", own()), own());
        set.insert(NC_CALLBACK_SETTING.into(), "true".into());
        assert_eq!(
            callback_url(&set, "https://c.example/", own()),
            "https://c.example/apps/user_oidc/code"
        );
    }
}
