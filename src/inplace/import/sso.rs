//! Single sign-on: how Nextcloud's `user_oidc` told accounts apart, and the
//! identity provider's settings (`crate::inplace::sso`).

use super::source::{Arg, Source};
use super::target::Target;
use super::{account, icrypto};
use crate::domain::repositories::settings_repository::SettingsRepository;
use crate::infrastructure::repositories::pg::SettingsPgRepository;
use crate::inplace::sso::{self, Rule};

const DISCOVERY: &str = "/.well-known/openid-configuration";

struct Provider {
    rule: Rule,
    name: String,
    /// What Enoiko calls the issuer: where the discovery document is.
    base: Option<String>,
    secret: String,
    scope: String,
    accounts: i64,
}

/// They belong to the instance, not to an account, and are read again by
/// every run: accounts may have come since.
pub async fn remember(src: &Source, dst: &Target) -> Result<(), String> {
    let db = |e: sqlx::Error| format!("Enoiko database: {e}");
    let providers = providers(src).await?;
    let local: std::collections::HashSet<String> = src
        .rows("SELECT uid FROM {users}", &[])
        .await?
        .iter()
        .map(|r| r.text("uid"))
        .collect();
    let accounts: Vec<(String, bool)> = account::uids(src)
        .await?
        .into_iter()
        .map(|uid| {
            let is_local = local.contains(&uid);
            (uid, is_local)
        })
        .collect();
    let rules: Vec<Rule> = providers.iter().map(|p| p.rule.clone()).collect();
    sso::remember(&dst.pool, &accounts, &rules)
        .await
        .map_err(db)?;
    settings(src, dst, providers).await
}

async fn providers(src: &Source) -> Result<Vec<Provider>, String> {
    if !src.has_table("user_oidc_providers").await? {
        return Ok(Vec::new());
    }
    let mut out = Vec::new();
    for r in src
        .rows(
            "SELECT int(p.id) AS id, p.identifier, p.client_id, p.client_secret, \
                    p.discovery_endpoint, p.scope, \
                    (SELECT COUNT(*) FROM {user_oidc} u WHERE u.provider_id = p.id) AS accounts \
             FROM {user_oidc_providers} p ORDER BY p.id",
            &[],
        )
        .await?
    {
        let id = r.int("id");
        let setting = async |key: &str| {
            src.app_config("user_oidc", &format!("provider-{id}-{key}"))
                .await
                .map(|v| v.filter(|v| !v.is_empty()))
        };
        let discovery = r.opt("discovery_endpoint").unwrap_or_default();
        let base = discovery.trim().strip_suffix(DISCOVERY).map(str::to_owned);
        // What the provider calls itself in its tokens can differ from where
        // it is asked.
        let seen = src
            .rows(
                "SELECT iss FROM {user_oidc_sessions} WHERE provider_id = ? \
                 ORDER BY created_at DESC, id DESC LIMIT 1",
                &[Arg::I(id)],
            )
            .await?
            .first()
            .and_then(|r| r.opt("iss"));
        out.push(Provider {
            rule: Rule {
                id,
                issuer: seen.or(base.clone()).unwrap_or(discovery),
                client_id: r.text("client_id"),
                uid_claim: setting("mappingUid").await?.unwrap_or_else(|| "sub".into()),
                unique_uid: setting("uniqueUid").await?.as_deref() != Some("0"),
                local_accounts: src.oidc.local_accounts,
            },
            name: r.text("identifier"),
            base,
            secret: r.text("client_secret"),
            scope: r.text("scope"),
            accounts: r.int("accounts"),
        });
    }
    Ok(out)
}

/// Set Enoiko's single sign-on up like Nextcloud's, unless it is set up.
async fn settings(src: &Source, dst: &Target, mut providers: Vec<Provider>) -> Result<(), String> {
    let repo = SettingsPgRepository::new(dst.pool.clone());
    let err = |e: crate::domain::errors::DomainError| format!("Enoiko's settings: {e}");
    let set_up = !dst.config.oidc.issuer_url.is_empty()
        || repo
            .get("oidc.issuer_url")
            .await
            .map_err(err)?
            .is_some_and(|v| !v.is_empty());
    if set_up || providers.is_empty() {
        return Ok(());
    }
    // Enoiko has one provider: the one most accounts came from.
    providers.sort_by_key(|p| (-p.accounts, p.rule.id));
    let p = providers.remove(0);
    for other in &providers {
        println!(
            "single sign-on: Enoiko supports one provider and gets '{}'; '{}' is left out",
            p.name, other.name
        );
    }
    let secret = icrypto::decrypt(&p.secret, &src.secret)
        .ok()
        .and_then(|s| String::from_utf8(s).ok());
    let (Some(base), Some(secret)) = (p.base, secret) else {
        println!(
            "single sign-on: the settings of provider '{}' cannot be taken over; \
             set it up in Enoiko's administration",
            p.name
        );
        return Ok(());
    };
    // `enabled` last: an interrupted run must not leave half a provider on.
    for (key, value) in [
        ("oidc.client_id", p.rule.client_id.as_str()),
        ("oidc.client_secret", &secret),
        ("oidc.scopes", &p.scope),
        ("oidc.provider_name", &p.name),
        (
            "oidc.auto_provision",
            if src.oidc.new_accounts {
                "true"
            } else {
                "false"
            },
        ),
        (sso::NC_CALLBACK_SETTING, "true"),
        ("oidc.enabled", "true"),
        ("oidc.issuer_url", &base),
    ] {
        repo.set(key, value, "oidc", key == "oidc.client_secret", None)
            .await
            .map_err(err)?;
    }
    tracing::info!(target: "audit", event = "nextcloud_import.oidc_configured",
        provider = %p.name, issuer = %base, "👮🏻‍♂️ single sign-on set up like in Nextcloud");
    println!(
        "single sign-on: set up like Nextcloud's provider '{}', with the same callback address \
         (/apps/user_oidc/code); restart the server to use it",
        p.name
    );
    Ok(())
}
