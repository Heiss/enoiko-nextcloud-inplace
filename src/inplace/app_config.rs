//! Nextcloud's app config: the settings an administrator changes, by the
//! keys Nextcloud keeps them under (`core` / `shareapi_default_expire_date`,
//! `files_sharing` / `outgoing_server2server_share_enabled`, …).
//!
//! Kept in `inplace.nc_appconfig` (layer schema step 33), as strings, as in
//! Nextcloud's `oc_appconfig`. An administrator reads and changes them with
//! Nextcloud's own endpoints, `ocs/v{1,2}.php/apps/provisioning_api/api/v1/
//! config/apps[/{app}[/{key}]]` (routed and declared in `provisioning.rs`:
//! reading as an administrator, changing with the login password), which
//! answer as the reference does. The layer reads its settings with
//! [`value`]; a key that was never set falls back to the layer's default,
//! which may come from the environment.
//!
//! Decision: `inplace/docs/decisions/nc-app-config.md`.

use std::sync::Arc;

use axum::{
    body::Bytes,
    extract::{Path, State},
    http::{HeaderMap, StatusCode, Uri},
    response::Response,
};
use serde_json::json;
use sqlx::PgPool;

use super::provisioning::{envelope, fail, internal, ok};
use super::shares::params;
use crate::common::di::AppState;

const MAX_BODY: usize = 64 * 1024;

/// The settings the layer acts on, by app and key. The importer takes over
/// exactly these from Nextcloud: a setting stored but ignored would look
/// as if it were in force. Add a key here when code starts reading it.
pub const ACTED_ON: &[(&str, &str)] = &[
    ("core", "shareapi_default_internal_expire_date"),
    ("core", "shareapi_enforce_internal_expire_date"),
    ("core", "shareapi_internal_expire_after_n_days"),
    ("core", "internal_defaultExpDays"),
    ("core", "shareapi_default_expire_date"),
    ("core", "shareapi_enforce_expire_date"),
    ("core", "shareapi_expire_after_n_days"),
    ("core", "link_defaultExpDays"),
    ("core", "shareapi_default_remote_expire_date"),
    ("core", "shareapi_enforce_remote_expire_date"),
    ("core", "shareapi_remote_expire_after_n_days"),
    ("core", "remote_defaultExpDays"),
    ("core", "shareapi_exclude_groups"),
    ("core", "shareapi_exclude_groups_list"),
    ("core", "shareapi_allow_share_dialog_user_enumeration"),
    ("core", "shareapi_restrict_user_enumeration_to_group"),
    ("core", "shareapi_restrict_user_enumeration_to_phone"),
    ("core", "shareapi_restrict_user_enumeration_full_match"),
    (
        "core",
        "shareapi_restrict_user_enumeration_full_match_user_id",
    ),
    (
        "core",
        "shareapi_restrict_user_enumeration_full_match_displayname",
    ),
    (
        "core",
        "shareapi_restrict_user_enumeration_full_match_email",
    ),
    (
        "core",
        "shareapi_restrict_user_enumeration_full_match_ignore_second_dn",
    ),
    ("core", "shareapi_only_share_with_group_members"),
    (
        "core",
        "shareapi_only_share_with_group_members_exclude_group_list",
    ),
    ("core", "shareapi_allow_group_sharing"),
    ("core", "shareapi_enforce_links_password"),
];

/// What an app id may look like: Nextcloud's `cleanAppId` leaves it as it is.
fn valid_app(app: &str) -> bool {
    !app.is_empty()
        && app
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

/// Keys Nextcloud's endpoint refuses to set or delete.
fn settable(app: &str, key: &str, value: &str) -> bool {
    if matches!(key, "installed_version" | "enabled" | "types") {
        return false;
    }
    if app == "core" && key == "encryption_enabled" && value != "yes" {
        return false;
    }
    !(app == "core" && (key.starts_with("public_") || key.starts_with("remote_")))
}

/// A setting as stored; `None` when it was never set.
pub async fn value(pool: &PgPool, app: &str, key: &str) -> Option<String> {
    sqlx::query_scalar(
        "SELECT configvalue FROM inplace.nc_appconfig WHERE appid = $1 AND configkey = $2",
    )
    .bind(app)
    .bind(key)
    .fetch_optional(pool)
    .await
    .inspect_err(|e| {
        tracing::warn!(target: "oxicloud::inplace", error = %e, app, key, "app config read failed");
    })
    .ok()
    .flatten()
}

/// A yes/no setting, Nextcloud's way: `yes` is on, anything else off.
/// `key` must be in [`ACTED_ON`].
pub async fn flag(state: &AppState, app: &str, key: &str, default: bool) -> bool {
    match state.db_pool.as_deref() {
        Some(pool) => value(pool, app, key)
            .await
            .map_or(default, |v| is_on(app, key, &v)),
        None => default,
    }
}

/// Settings Nextcloud 35 stores as typed booleans: whatever is set, the
/// row holds "1" or "0" (measured on the reference). The others keep the
/// text, and only "yes" is on.
const TYPED_BOOL: &[(&str, &str)] = &[
    ("core", "shareapi_default_expire_date"),
    ("core", "shareapi_enforce_expire_date"),
    ("core", "shareapi_enforce_links_password"),
    ("core", "shareapi_enable_link_password_by_default"),
];

fn typed_bool(app: &str, key: &str) -> bool {
    TYPED_BOOL.contains(&(app, key))
}

/// A typed boolean as Nextcloud reads one being set, `None` if it is none.
fn as_bool(v: &str) -> Option<bool> {
    match v.to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => Some(true),
        "0" | "false" | "no" | "off" => Some(false),
        _ => None,
    }
}

/// Whether a stored value means on. A typed boolean also takes "yes", the
/// spelling an older import may have left.
fn is_on(app: &str, key: &str, v: &str) -> bool {
    if typed_bool(app, key) {
        as_bool(v).unwrap_or(false)
    } else {
        v == "yes"
    }
}

/// A setting as text, or `default` when unset.
pub async fn value_or(state: &AppState, app: &str, key: &str, default: &str) -> String {
    match state.db_pool.as_deref() {
        Some(pool) => value(pool, app, key).await,
        None => None,
    }
    .unwrap_or_else(|| default.to_owned())
}

/// A number setting, or `default` when unset or not a number.
pub async fn number(state: &AppState, app: &str, key: &str, default: i64) -> i64 {
    match state.db_pool.as_deref() {
        Some(pool) => value(pool, app, key)
            .await
            .and_then(|v| v.trim().parse().ok())
            .unwrap_or(default),
        None => default,
    }
}

fn refused(uri: &Uri, message: &str) -> Response {
    envelope(
        uri,
        StatusCode::FORBIDDEN,
        403,
        "",
        json!({ "data": { "message": message } }),
    )
}

fn pool(state: &AppState) -> Option<&PgPool> {
    state.db_pool.as_deref()
}

/// `GET config/apps`: the apps that have settings.
pub async fn apps(State(state): State<Arc<AppState>>, uri: Uri) -> Response {
    let Some(pool) = pool(&state) else {
        return internal(&uri, "no database");
    };
    let rows: Result<Vec<String>, _> = sqlx::query_scalar(
        "SELECT DISTINCT appid FROM inplace.nc_appconfig
         UNION SELECT 'core' ORDER BY 1",
    )
    .fetch_all(pool)
    .await;
    match rows {
        Ok(apps) => ok(&uri, json!({ "data": apps })),
        Err(e) => internal(&uri, e),
    }
}

/// `GET config/apps/{app}`: the keys an app has set.
pub async fn keys(
    State(state): State<Arc<AppState>>,
    uri: Uri,
    Path(app): Path<String>,
) -> Response {
    if !valid_app(&app) {
        return refused(&uri, "Invalid app id given");
    }
    let Some(pool) = pool(&state) else {
        return internal(&uri, "no database");
    };
    let rows: Result<Vec<String>, _> = sqlx::query_scalar(
        "SELECT configkey FROM inplace.nc_appconfig WHERE appid = $1 ORDER BY configkey",
    )
    .bind(&app)
    .fetch_all(pool)
    .await;
    match rows {
        Ok(keys) => ok(&uri, json!({ "data": keys })),
        Err(e) => internal(&uri, e),
    }
}

/// `GET config/apps/{app}/{key}`: the value, else `defaultValue`, else "".
pub async fn get_value(
    State(state): State<Arc<AppState>>,
    uri: Uri,
    headers: HeaderMap,
    Path((app, key)): Path<(String, String)>,
) -> Response {
    if !valid_app(&app) {
        return refused(&uri, "Invalid app id given");
    }
    let Some(pool) = pool(&state) else {
        return internal(&uri, "no database");
    };
    let fallback = params(&uri, &headers, &[])
        .remove("defaultValue")
        .unwrap_or_default();
    let v = value(pool, &app, &key).await.unwrap_or(fallback);
    ok(&uri, json!({ "data": v }))
}

/// `POST config/apps/{app}/{key}` with `value`.
pub async fn set_value(
    State(state): State<Arc<AppState>>,
    uri: Uri,
    headers: HeaderMap,
    Path((app, key)): Path<(String, String)>,
    body: Bytes,
) -> Response {
    if body.len() > MAX_BODY {
        return fail(&uri, 400, "request too large");
    }
    let Some(v) = params(&uri, &headers, &body).remove("value") else {
        return fail(&uri, 400, "Parameter value is missing");
    };
    if !valid_app(&app) {
        return refused(&uri, "Invalid app id given");
    }
    if !settable(&app, &key, &v) {
        return refused(&uri, "The given key can not be set");
    }
    let v = if typed_bool(&app, &key) {
        match as_bool(&v) {
            Some(on) => if on { "1" } else { "0" }.to_owned(),
            // Nextcloud fails the same way (996 on v2, 500).
            None => {
                return envelope(
                    &uri,
                    StatusCode::INTERNAL_SERVER_ERROR,
                    996,
                    "Internal Server Error\n",
                    json!([]),
                );
            }
        }
    } else {
        v
    };
    let Some(pool) = pool(&state) else {
        return internal(&uri, "no database");
    };
    let done = sqlx::query(
        "INSERT INTO inplace.nc_appconfig (appid, configkey, configvalue) VALUES ($1, $2, $3)
         ON CONFLICT (appid, configkey) DO UPDATE SET configvalue = EXCLUDED.configvalue",
    )
    .bind(&app)
    .bind(&key)
    .bind(&v)
    .execute(pool)
    .await;
    match done {
        Ok(_) => {
            tracing::info!(target: "oxicloud::inplace", app, key, "app config changed");
            ok(&uri, json!([]))
        }
        Err(e) => internal(&uri, e),
    }
}

/// `DELETE config/apps/{app}/{key}`: back to the default.
pub async fn delete_key(
    State(state): State<Arc<AppState>>,
    uri: Uri,
    Path((app, key)): Path<(String, String)>,
) -> Response {
    if !valid_app(&app) {
        return refused(&uri, "Invalid app id given");
    }
    if !settable(&app, &key, "") {
        return refused(&uri, "The given key can not be set");
    }
    let Some(pool) = pool(&state) else {
        return internal(&uri, "no database");
    };
    let done = sqlx::query("DELETE FROM inplace.nc_appconfig WHERE appid = $1 AND configkey = $2")
        .bind(&app)
        .bind(&key)
        .execute(pool)
        .await;
    match done {
        Ok(_) => ok(&uri, json!([])),
        Err(e) => internal(&uri, e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Nextcloud 35 keeps four sharing switches as typed booleans ("1" /
    /// "0" whatever is set) and the rest as text where only "yes" is on;
    /// reading a typed one as text turned enforced passwords off after an
    /// import.
    #[test]
    fn typed_booleans_read_as_nextcloud_stores_them() {
        let k = "shareapi_enforce_links_password";
        for on in ["1", "yes", "true"] {
            assert!(is_on("core", k, on), "{on}");
        }
        assert!(!is_on("core", k, "0"));
        assert_eq!(as_bool("On"), Some(true));
        assert_eq!(as_bool("maybe"), None);
        let text = "shareapi_default_internal_expire_date";
        assert!(is_on("core", text, "yes"));
        assert!(!is_on("core", text, "1"));
    }

    /// Every key the layer reads is one the importer takes over.
    #[test]
    fn shares_reads_only_listed_keys() {
        let src = [
            include_str!("shares.rs"),
            include_str!("share_rules.rs"),
            include_str!("capabilities.rs"),
        ]
        .concat();
        for (start, _) in src.match_indices("\"shareapi_") {
            let key = &src[start + 1..];
            let key = &key[..key.find('"').unwrap()];
            assert!(ACTED_ON.contains(&("core", key)), "{key} not in ACTED_ON");
        }
    }

    #[test]
    fn refuses_what_nextcloud_refuses() {
        assert!(settable("core", "shareapi_default_expire_date", "yes"));
        assert!(!settable("files_sharing", "enabled", "no"));
        assert!(!settable("core", "public_files", "x"));
        assert!(!settable("core", "remote_webdav", "x"));
        assert!(!settable("core", "encryption_enabled", "no"));
        assert!(valid_app("files_sharing") && !valid_app("../x") && !valid_app(""));
    }
}
