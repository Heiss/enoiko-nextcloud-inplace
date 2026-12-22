//! Nextcloud's `files_downloadlimit` API over Enoiko's per-link download
//! cap (decision `nc-download-limit.md`).
//!
//! Measured on the 35.0.4 reference (files_downloadlimit 5.3.0):
//!
//! * `GET .../api/v1/{token}/limit` answers `{limit, count}`, both `null`
//!   without a limit.
//! * `PUT` with `limit=n` sets it and starts the count again; `n < 1` is
//!   400. `DELETE` removes it. A token that is not the caller's link is
//!   404 "Unknown share".
//! * Capability: `downloadlimit = {enabled: true, default-limit: -1}`.
//!
//! The cap is upstream's (`storage.shares.max_downloads`, set through the
//! share service, which checks the link is the caller's).

use std::sync::Arc;

use axum::{
    Router,
    body::Bytes,
    extract::{Path, State},
    http::{HeaderMap, StatusCode, Uri},
    middleware,
    response::Response,
    routing::get,
};
use serde_json::{Value, json};
use uuid::Uuid;

use super::shares::{ocs, ocs_error};
use crate::application::dtos::share_dto::UpdateShareDto;
use crate::application::ports::scope_ports::{Access, Condition, Op, Scope};
use crate::application::ports::share_ports::ShareUseCase;
use crate::application::services::scope_table::{PolicyRegistry, Site};
use crate::common::di::AppState;
use crate::interfaces::middleware::auth::AuthUser;
use crate::interfaces::nextcloud::basic_auth_middleware::basic_auth_middleware;

const LIMIT: &str = "/ocs/v2.php/apps/files_downloadlimit/api/v1/{token}/limit";
const POLICIES: [(&str, &str, Access); 3] = [
    ("GET", LIMIT, Access::ReadOnly),
    ("PUT", LIMIT, Access::ReadWrite),
    ("DELETE", LIMIT, Access::ReadWrite),
];

pub fn routes(state: Arc<AppState>) -> Router<Arc<AppState>> {
    Router::new()
        .route(LIMIT, get(fetch).put(set).delete(remove))
        .route_layer(middleware::from_fn_with_state(
            state.clone(),
            crate::interfaces::middleware::policy::policy_gate_layer,
        ))
        .layer(middleware::from_fn_with_state(state, basic_auth_middleware))
}

/// The `sharing` area, as the share API itself.
pub fn declare_policies(reg: &mut PolicyRegistry) {
    for (method, path, access) in POLICIES {
        reg.declare(
            Site::Exact(Op::Rest(method, path)),
            vec![Condition::scope(Scope::Sharing, access)],
        );
    }
}

pub fn non_spec_ops() -> Vec<Op> {
    POLICIES.iter().map(|(m, p, _)| Op::Rest(m, p)).collect()
}

pub fn capability() -> Value {
    json!({ "enabled": true, "default-limit": -1 })
}

/// The link's id, when the token names a link (whose it is the share
/// service decides).
async fn link_id(state: &AppState, token: &str) -> Option<Uuid> {
    let pool = state.db_pool.as_deref()?;
    sqlx::query_scalar("SELECT id FROM storage.shares WHERE token = $1")
        .bind(token)
        .fetch_optional(pool)
        .await
        .ok()
        .flatten()
}

fn unknown(uri: &Uri) -> Response {
    ocs_error(uri, StatusCode::NOT_FOUND, "Unknown share")
}

async fn fetch(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    uri: Uri,
    Path(token): Path<String>,
) -> Response {
    let (Some(svc), Some(id)) = (
        state.applications.share_service.as_ref(),
        link_id(&state, &token).await,
    ) else {
        return unknown(&uri);
    };
    match svc.get_shared_link(id, user.id).await {
        Ok(s) => ocs(
            &uri,
            StatusCode::OK,
            "",
            shape(s.max_downloads, s.download_count),
        ),
        Err(_) => unknown(&uri),
    }
}

/// `{limit, count}`; both `null` without a limit, as measured.
fn shape(limit: Option<u32>, count: u64) -> Value {
    match limit {
        Some(l) => json!({ "limit": l, "count": count }),
        None => json!({ "limit": null, "count": null }),
    }
}

/// `limit` from the query, a form or a JSON body (the share API's parser).
fn requested_limit(uri: &Uri, headers: &HeaderMap, body: &[u8]) -> Option<i64> {
    super::shares::params(uri, headers, body)
        .get("limit")?
        .trim()
        .parse()
        .ok()
}

async fn set(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    uri: Uri,
    Path(token): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let Some(limit) = requested_limit(&uri, &headers, &body)
        .filter(|l| *l >= 1)
        .and_then(|l| u32::try_from(l).ok())
    else {
        return ocs_error(
            &uri,
            StatusCode::BAD_REQUEST,
            "Limit must be a positive number",
        );
    };
    update(&state, user.id, &uri, &token, Some(limit)).await
}

async fn remove(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    uri: Uri,
    Path(token): Path<String>,
) -> Response {
    update(&state, user.id, &uri, &token, None).await
}

async fn update(
    state: &AppState,
    caller: Uuid,
    uri: &Uri,
    token: &str,
    limit: Option<u32>,
) -> Response {
    let (Some(svc), Some(id)) = (
        state.applications.share_service.as_ref(),
        link_id(state, token).await,
    ) else {
        return unknown(uri);
    };
    let dto = UpdateShareDto {
        password: None,
        expires_at: None,
        max_downloads: Some(limit),
    };
    if svc.update_shared_link(id, caller, dto).await.is_err() {
        return unknown(uri);
    }
    // A new limit counts from zero, as on Nextcloud. The service has just
    // confirmed the link is the caller's.
    if let Some(pool) = state.db_pool.as_deref()
        && let Err(e) = sqlx::query("UPDATE storage.shares SET download_count = 0 WHERE id = $1")
            .bind(id)
            .execute(pool)
            .await
    {
        tracing::warn!(target: "oxicloud::inplace", error = %e, "download count not reset");
    }
    ocs(uri, StatusCode::OK, "", json!([]))
}

#[cfg(test)]
mod tests {
    use super::*;

    // Measured: no limit is `{limit: null, count: null}`, not a zero count.
    #[test]
    fn shape_like_nextcloud() {
        assert_eq!(shape(None, 3), json!({ "limit": null, "count": null }));
        assert_eq!(shape(Some(2), 1), json!({ "limit": 2, "count": 1 }));
    }

    #[test]
    fn limit_from_form_or_json() {
        let uri: Uri = "/x".parse().unwrap();
        let form = HeaderMap::new();
        assert_eq!(requested_limit(&uri, &form, b"limit=2"), Some(2));
        assert_eq!(requested_limit(&uri, &form, b"limit=x"), None);
        let mut json = HeaderMap::new();
        json.insert("content-type", "application/json".parse().unwrap());
        assert_eq!(requested_limit(&uri, &json, br#"{"limit":5}"#), Some(5));
    }
}
