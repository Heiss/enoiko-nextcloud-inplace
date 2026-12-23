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
//! does not, with the values Nextcloud gives an account whose profile fields
//! were never filled in, and replaces the display name on the home drive
//! with the account's Nextcloud display name (`nc_profile`).

use std::sync::Arc;

use axum::extract::{Path, State};
use axum::response::{IntoResponse, Response};
use serde_json::{Map, Value, json};

use crate::common::di::AppState;
use crate::interfaces::middleware::auth::AuthUser;
use crate::interfaces::nextcloud::ocs_handler;
use crate::interfaces::nextcloud::session::SharedNcSession;

/// Profile fields Nextcloud returns as `""` with a `<key>Scope`, for an
/// account that never set them.
const PROFILE_FIELDS: &[(&str, &str)] = &[
    ("address", "v2-local"),
    ("biography", "v2-local"),
    ("bluesky", "v2-local"),
    ("fediverse", "v2-local"),
    ("headline", "v2-local"),
    ("organisation", "v2-local"),
    ("phone", "v2-local"),
    ("profile_enabled", "v2-local"),
    ("pronouns", "v2-federated"),
    ("role", "v2-local"),
    ("twitter", "v2-local"),
    ("website", "v2-local"),
];

/// Fill `data` with every key Nextcloud answers that upstream left out.
/// Keys upstream set are never overwritten.
pub(super) fn complete(data: &mut Map<String, Value>, first_login: i64, last_login: i64) {
    let mut put = |k: &str, v: Value| {
        data.entry(k.to_owned()).or_insert(v);
    };
    for (field, scope) in PROFILE_FIELDS {
        let value = if *field == "profile_enabled" { "1" } else { "" };
        put(field, json!(value));
        put(&format!("{field}Scope"), json!(scope));
    }
    put("additional_mail", json!([]));
    put("additional_mailScope", json!([]));
    put("avatarScope", json!("v2-federated"));
    put("displaynameScope", json!("v2-federated"));
    put("emailScope", json!("v2-federated"));
    put("backend", json!("Database"));
    put(
        "backendCapabilities",
        json!({ "setDisplayName": true, "setPassword": true }),
    );
    put("groups", json!([]));
    put("subadmin", json!([]));
    put("language", json!("en"));
    put("locale", json!(""));
    put("timezone", json!("UTC"));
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
pub async fn user_info(State(state): State<Arc<AppState>>, session: SharedNcSession) -> Response {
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
    if let Some(Value::Object(data)) = doc.pointer_mut("/ocs/data") {
        if is_home {
            let name =
                super::nc_profile::display_name(state.db_pool.as_deref(), user_id, &uid).await;
            data.insert("display-name".into(), json!(&*name));
            data.insert("displayname".into(), json!(&*name));
        }
        complete(data, first, last);
    }
    let mut parts = parts;
    parts.headers.remove(axum::http::header::CONTENT_LENGTH);
    let body = serde_json::to_vec(&doc).unwrap_or_default();
    Response::from_parts(parts, axum::body::Body::from(body))
}

/// The account named `uid`, by its login or its Nextcloud spelling.
async fn account_of(state: &AppState, uid: &str) -> Option<uuid::Uuid> {
    let pool = state.db_pool.as_deref()?;
    sqlx::query_scalar("SELECT id FROM auth.users WHERE lower(username) = lower($1)")
        .bind(uid)
        .fetch_optional(pool)
        .await
        .ok()
        .flatten()
}

/// `GET /ocs/v{1,2}.php/cloud/users/{userid}` (seam in
/// `interfaces/nextcloud/routes.rs`): upstream's answer, which decides
/// who may see whom, completed like `cloud/user`. The Android app's
/// account screen reads it.
pub async fn user_details_v1(
    state: State<Arc<AppState>>,
    path: Path<String>,
    user: AuthUser,
) -> Response {
    let up = ocs_handler::handle_user_provisioning_v1(State(state.0.clone()), path, user).await;
    finish_details(&state, up).await
}

pub async fn user_details_v2(
    state: State<Arc<AppState>>,
    path: Path<String>,
    user: AuthUser,
) -> Response {
    let up = ocs_handler::handle_user_provisioning_v2(State(state.0.clone()), path, user).await;
    finish_details(&state, up).await
}

async fn finish_details(state: &AppState, upstream: Response) -> Response {
    let (mut parts, body) = upstream.into_response().into_parts();
    let Ok(bytes) = axum::body::to_bytes(body, 1024 * 1024).await else {
        return axum::http::StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    let Ok(mut doc) = serde_json::from_slice::<Value>(&bytes) else {
        return Response::from_parts(parts, axum::body::Body::from(bytes));
    };
    let uid = doc
        .pointer("/ocs/data/id")
        .and_then(Value::as_str)
        .map(str::to_owned);
    // Only an answer that names an account is completed; refusals pass.
    if let Some(uid) = uid
        && let Some(id) = account_of(state, &uid).await
    {
        let (first, last) = login_times(state, id).await;
        let nc_uid = super::nc_uid::resolve(
            state.db_pool.as_deref(),
            id,
            &Arc::<str>::from(uid.as_str()),
        )
        .await;
        let name = super::nc_profile::display_name(state.db_pool.as_deref(), id, &nc_uid).await;
        if let Some(Value::Object(data)) = doc.pointer_mut("/ocs/data") {
            data.insert("id".into(), json!(&*nc_uid));
            data.insert("display-name".into(), json!(&*name));
            data.insert("displayname".into(), json!(&*name));
            complete(data, first, last);
        }
    }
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
        complete(map, 5, 7);
        assert_eq!(map["id"], "Alice");
        assert_eq!(map["display-name"], "Alice Uppercase");
        assert_eq!(map["groups"], json!([]));
        assert_eq!(map["websiteScope"], "v2-local");
        assert_eq!(map["lastLogin"], 7000);
        assert_eq!(map["quota"]["quota"], 10);
        assert_eq!(map["quota"]["relative"], json!(10));
        let mut tiny = json!({ "quota": { "total": 10, "relative": 0.0012 } });
        complete(tiny.as_object_mut().unwrap(), 0, 0);
        assert_eq!(tiny["quota"]["relative"], json!(0));
        assert!(map["notify_email"].is_null());
    }
}
