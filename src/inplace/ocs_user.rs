//! OCS `cloud/user` in Nextcloud's full shape.
//!
//! Upstream answers `id`, display name, email and quota. Nextcloud 35.0.4
//! answers some forty keys (profile fields with their visibility scopes,
//! groups, backend capabilities, login timestamps), and its clients read
//! several of them: the Android app shows the display name and quota, the
//! desktop client the display name, and libraries deserialising into a
//! typed model fail on an absent key.
//!
//! Upstream's handler still produces the answer (its `id` and drive-marker
//! logic stay authoritative); the layer adds what Nextcloud has and upstream
//! does not, from the account's profile (`profile`), and replaces the display name on the home drive
//! with the account's Nextcloud display name (`nc_profile`).

use std::sync::Arc;

use axum::extract::State;
use axum::http::HeaderMap;
use axum::response::{IntoResponse, Response};
use serde_json::{Map, Value, json};

use super::profile::{FIELDS, Profile};
use crate::common::di::AppState;
use crate::interfaces::nextcloud::ocs_handler;
use crate::interfaces::nextcloud::session::SharedNcSession;

/// Fill `data` with every key Nextcloud answers that upstream left out.
/// Keys upstream set are never overwritten. The scopes only the account
/// itself (`own`) is told.
pub(super) fn complete(
    data: &mut Map<String, Value>,
    profile: &Profile,
    own: bool,
    first_login: i64,
    last_login: i64,
) {
    let mut put = |k: &str, v: Value| {
        data.entry(k.to_owned()).or_insert(v);
    };
    for field in &FIELDS {
        // Nextcloud leaves the birthday out, and a zone has no scope.
        if matches!(field.name, "birthdate" | "timezone") {
            continue;
        }
        if field.kept {
            put(field.name, json!(profile.value(field.name)));
        }
        if own {
            put(&format!("{}Scope", field.name), json!(profile.scope(field)));
        }
    }
    let mails: Vec<&str> = profile.additional_mails().collect();
    if own {
        let scopes: Vec<&str> = mails.iter().map(|_| "v2-local").collect();
        put("additional_mailScope", json!(scopes));
    }
    put("additional_mail", json!(mails));
    put("backend", json!("Database"));
    put(
        "backendCapabilities",
        json!({ "setDisplayName": true, "setPassword": true }),
    );
    put("groups", json!([]));
    put("subadmin", json!([]));
    put("language", json!("en"));
    put("locale", json!(""));
    put("timezone", json!(profile.value("timezone")));
    put("manager", json!(""));
    put("notify_email", Value::Null);
    put("firstLoginTimestamp", json!(first_login));
    put("lastLoginTimestamp", json!(last_login));
    put("lastLogin", json!(last_login.saturating_mul(1000)));
    if let Some(Value::Object(q)) = data.get_mut("quota") {
        let total = q.get("total").cloned().unwrap_or(json!(0));
        q.entry("quota").or_insert(total);
        // Nextcloud rounds `relative` to two decimals, and PHP's json_encode
        // writes a whole value as an integer (`0` for a nearly empty
        // account); typed clients reading an int fail on `0.0012`.
        if let Some(r) = q.get("relative").and_then(Value::as_f64) {
            let r = (r * 100.0).round() / 100.0;
            let v = if r.fract() == 0.0 && r.abs() < 1e15 {
                json!(r as i64)
            } else {
                json!(r)
            };
            q.insert("relative".into(), v);
        }
    }
}

async fn login_times(state: &AppState, user_id: uuid::Uuid) -> (i64, i64) {
    let Some(pool) = state.db_pool.as_deref() else {
        return (0, 0);
    };
    sqlx::query_as::<_, (i64, i64)>(
        "SELECT EXTRACT(EPOCH FROM created_at)::bigint,
                COALESCE(EXTRACT(EPOCH FROM last_login_at)::bigint, 0)
           FROM auth.users WHERE id = $1",
    )
    .bind(user_id)
    .fetch_optional(pool)
    .await
    .ok()
    .flatten()
    .unwrap_or((0, 0))
}

/// `/ocs/v{1,2}.php/cloud/user` (seam in `interfaces/nextcloud/routes.rs`).
pub async fn user_info(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    session: SharedNcSession,
) -> Response {
    let user_id = session.user.id;
    let is_home = session.is_home();
    let uid =
        super::nc_uid::resolve(state.db_pool.as_deref(), user_id, &session.user.username).await;
    let upstream = ocs_handler::handle_user_info(State(Arc::clone(&state)), session)
        .await
        .into_response();
    let (parts, body) = upstream.into_parts();
    let Ok(bytes) = axum::body::to_bytes(body, 1024 * 1024).await else {
        return axum::http::StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    let Ok(mut doc) = serde_json::from_slice::<Value>(&bytes) else {
        return Response::from_parts(parts, axum::body::Body::from(bytes));
    };
    let (first, last) = login_times(&state, user_id).await;
    let profile = match state.db_pool.as_deref() {
        Some(pool) => Profile::load(pool, user_id).await.unwrap_or_default(),
        None => Profile::default(),
    };
    if let Some(Value::Object(data)) = doc.pointer_mut("/ocs/data") {
        if is_home {
            let name =
                super::nc_profile::display_name(state.db_pool.as_deref(), user_id, &uid).await;
            data.insert("display-name".into(), json!(&*name));
            data.insert("displayname".into(), json!(&*name));
        }
        let language = super::language::of(state.db_pool.as_deref(), user_id, &headers).await;
        data.insert("language".into(), json!(language));
        complete(data, &profile, true, first, last);
    }
    let mut parts = parts;
    parts.headers.remove(axum::http::header::CONTENT_LENGTH);
    let body = serde_json::to_vec(&doc).unwrap_or_default();
    Response::from_parts(parts, axum::body::Body::from(body))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn upstream_keys_win_and_nextclouds_are_added() {
        let mut data = json!({
            "id": "Alice", "display-name": "Alice Uppercase",
            "quota": { "used": 1, "total": 10, "free": 9, "relative": 10.0 }
        });
        let map = data.as_object_mut().unwrap();
        complete(map, &Profile::default(), true, 5, 7);
        assert_eq!(map["id"], "Alice");
        assert_eq!(map["display-name"], "Alice Uppercase");
        assert_eq!(map["groups"], json!([]));
        assert_eq!(map["websiteScope"], "v2-local");
        assert_eq!(map["lastLogin"], 7000);
        assert_eq!(map["quota"]["quota"], 10);
        assert_eq!(map["quota"]["relative"], json!(10));
        let mut tiny = json!({ "quota": { "total": 10, "relative": 0.0012 } });
        complete(
            tiny.as_object_mut().unwrap(),
            &Profile::default(),
            true,
            0,
            0,
        );
        assert_eq!(tiny["quota"]["relative"], json!(0));
        assert!(map["notify_email"].is_null());
    }
}
