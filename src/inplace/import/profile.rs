//! What an account says about itself in Nextcloud's `profile` app, who may
//! see which of it, and its time zone. Decision:
//! `inplace/docs/decisions/nc-profile.md`.

use serde_json::Value;
use uuid::Uuid;

use super::report::Report;
use super::source::{Arg, Source};
use super::target::Target;
use crate::inplace::profile::{self, Stored};
use crate::inplace::share_mail;

pub async fn import(
    src: &Source,
    dst: &Target,
    uid: &str,
    user: Uuid,
    rep: &mut Report,
) -> Result<(), String> {
    let properties = json(
        src,
        "SELECT data AS json FROM {accounts} WHERE uid = ?",
        uid,
    )
    .await?;
    let shown = json(
        src,
        "SELECT config AS json FROM {profile_config} WHERE user_id = ?",
        uid,
    )
    .await?;
    let zone = src.preference(uid, "core", "timezone").await?;
    let fields = fields(&properties, &shown, zone.as_deref());

    let db = |e: sqlx::Error| format!("profile: {e}");
    let mut tx = dst.pool.begin().await.map_err(db)?;
    let lost = profile::replace(&mut tx, user, &fields).await.map_err(db)?;
    tx.commit().await.map_err(db)?;
    for mail in further_mails(&properties) {
        profile::add_mail(&dst.pool, user, &mail)
            .await
            .map_err(db)?;
    }
    if !lost.is_empty() {
        rep.note(format!(
            "profile fields Enoiko does not accept as they are: {}",
            lost.join(", ")
        ));
    }
    Ok(())
}

/// The object in the one row of `sql`; empty where Nextcloud has none.
async fn json(src: &Source, sql: &str, uid: &str) -> Result<Value, String> {
    let rows = src.rows(sql, &[Arg::S(uid)]).await?;
    let Some(text) = rows.first().and_then(|r| r.opt("json")) else {
        return Ok(Value::Null);
    };
    serde_json::from_str(&text).map_err(|e| format!("profile in Nextcloud's database: {e}"))
}

/// The addresses beside the one the account signs in with.
fn further_mails(properties: &Value) -> Vec<String> {
    let list = properties.get("additional_mail").and_then(Value::as_array);
    list.into_iter()
        .flatten()
        .filter_map(|m| m.get("value")?.as_str())
        .map(|m| m.trim().to_lowercase())
        .filter(|m| share_mail::valid(m))
        .collect()
}

/// What differs from an account that never touched its profile.
fn fields<'a>(properties: &'a Value, shown: &'a Value, zone: Option<&'a str>) -> Vec<Stored<'a>> {
    let mut out = Vec::new();
    for f in &profile::FIELDS {
        let property = |key: &str| properties.get(f.name)?.get(key)?.as_str();
        let value = if f.name == "timezone" {
            zone
        } else {
            property("value")
        };
        let stored = Stored {
            field: f.name,
            value: value
                .filter(|v| f.kept && !v.is_empty() && (f.name, *v) != ("profile_enabled", "1")),
            scope: property("scope")
                .filter(|s| !s.is_empty() && profile::scope_of(f.name, s) != Some(f.scope)),
            visibility: shown
                .get(f.name)
                .and_then(|s| s.get("visibility")?.as_str()),
        };
        if stored
            .value
            .or(stored.scope)
            .or(stored.visibility)
            .is_some()
        {
            out.push(stored);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_what_somebody_changed_is_brought() {
        let properties = serde_json::json!({
            "displayname": {"value": "Alice", "scope": "contacts"},
            "phone": {"value": "+491511234567", "scope": "v2-private", "verified": "0"},
            "role": {"value": "", "scope": "private", "verified": "0"},
            "address": {"value": "", "scope": "v2-local"},
            "profile_enabled": {"value": "0", "scope": "v2-local"},
            "additional_mail": [{"value": "a@example.com", "scope": "v2-local"}],
        });
        let shown = serde_json::json!({"email": {"visibility": "hide"}});
        let got: Vec<_> = fields(&properties, &shown, Some("Europe/Berlin"))
            .iter()
            .map(|s| [Some(s.field), s.value, s.scope, s.visibility].map(Option::unwrap_or_default))
            .collect();
        assert_eq!(
            got,
            [
                ["email", "", "", "hide"],
                ["phone", "+491511234567", "v2-private", ""],
                ["profile_enabled", "0", "", ""],
                ["timezone", "Europe/Berlin", "", ""],
            ]
        );
        assert_eq!(further_mails(&properties), ["a@example.com"]);
        // PHP writes an empty object as a list.
        assert!(fields(&Value::Null, &serde_json::json!([]), None).is_empty());
    }
}
