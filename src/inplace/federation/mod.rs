//! Federated sharing with other Nextcloud servers (federatedfilesharing,
//! cloud_federation_api), built in steps (decision `nc-federation.md`).
//!
//! * OCM discovery at `/.well-known/ocm` and `/ocm-provider`, as the
//!   reference answers it, with the server's public key
//!   ([`keys`]) for the draft-cavage signatures peers check
//!   ([`signature`]). Nextcloud publishes discovery whatever its switches
//!   say; so does this layer.
//! * Nextcloud's two switches, `incoming_server2server_share_enabled` and
//!   `outgoing_server2server_share_enabled`, here
//!   `ENOIKO_NEXTCLOUD_FEDERATION_INCOMING` / `_OUTGOING`, on unless set
//!   to `no`, `false` or `0`, as in Nextcloud; switched off, the endpoints
//!   answer exactly what the reference answers.
//! * Shares from other servers: [`incoming`], [`remote_shares`], mounted
//!   by [`mount`].
//! * Shares with other servers: [`outgoing`], read back by [`shareinfo`].

pub mod incoming;
pub mod keys;
pub mod mount;
pub mod mount_props;
pub mod outgoing;
pub mod remote_shares;
pub mod reshare;
pub mod shareinfo;
pub mod signature;

use std::sync::Arc;

use axum::{
    Json, Router,
    extract::{Request, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde_json::{Value, json};

use crate::common::di::AppState;

fn switch(name: &str) -> bool {
    // Nextcloud's default for both is on.
    std::env::var(name).map_or(true, |v| !matches!(v.as_str(), "no" | "false" | "0"))
}

/// Nextcloud's `incoming_server2server_share_enabled`.
pub fn incoming() -> bool {
    switch("ENOIKO_NEXTCLOUD_FEDERATION_INCOMING")
}

/// Nextcloud's `outgoing_server2server_share_enabled`.
pub fn outgoing() -> bool {
    switch("ENOIKO_NEXTCLOUD_FEDERATION_OUTGOING")
}

/// `uid@host`, Nextcloud's cloud id: the host without `https://`, an
/// `http://` kept, as the reference writes `owner` in what it sends.
pub fn cloud_id(base: &str, uid: &str) -> String {
    let base = base.trim_end_matches('/');
    let host = base.strip_prefix("https://").unwrap_or(base);
    format!("{uid}@{host}")
}

/// The id peers fetch the public key by: the discovery's own address.
pub fn key_id(base: &str) -> String {
    format!("{}/ocm#signature", base.trim_end_matches('/'))
}

/// Discovery and the two OCM endpoints are for other servers: no session.
pub fn public_routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/.well-known/ocm", get(discovery))
        .route("/ocm-provider", get(discovery))
        .route("/ocm-provider/", get(discovery))
        .route("/index.php/ocm-provider", get(discovery))
        .route("/ocm/shares", post(receive_share))
        .route("/index.php/ocm/shares", post(receive_share))
        .route("/ocm/notifications", post(receive_notification))
        .route("/index.php/ocm/notifications", post(receive_notification))
        .merge(shareinfo::public_routes())
}

fn base(state: &AppState) -> String {
    state
        .core
        .config
        .base_url()
        .trim_end_matches('/')
        .to_owned()
}

fn message(status: StatusCode, text: &str) -> Response {
    (status, Json(json!({ "message": text }))).into_response()
}

async fn discovery(State(state): State<Arc<AppState>>) -> Response {
    let Some(pool) = state.db_pool.as_deref() else {
        return StatusCode::NOT_IMPLEMENTED.into_response();
    };
    let key = match keys::server_key(pool).await {
        Ok(k) => k,
        Err(e) => {
            tracing::error!(target: "oxicloud::nc", "federation key unavailable: {e}");
            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
        }
    };
    let base = base(&state);
    let version = state.core.config.nextcloud.version_string();
    Json(document(&base, &version, &key.public_pem)).into_response()
}

/// The discovery document. `http-sig` and `exchange-token` are left out:
/// without them peers sign with the scheme [`signature`] speaks and need
/// no token exchange.
fn document(base: &str, version: &str, public_pem: &str) -> Value {
    json!({
        "enabled": true,
        "apiVersion": "1.0-proposal1",
        "version": "1.1.2",
        "endPoint": format!("{base}/ocm"),
        "publicKey": { "keyId": key_id(base), "publicKeyPem": public_pem },
        "provider": format!("Nextcloud {version}"),
        "resourceTypes": [{
            "name": "file",
            "shareTypes": ["user", "group"],
            "protocols": { "webdav": "/public.php/webdav/" },
        }],
        "capabilities": ["notifications", "shares"],
    })
}

/// `POST /ocm/shares`, as the reference answers with incoming shares off.
async fn receive_share(State(state): State<Arc<AppState>>, req: Request) -> Response {
    if !incoming() {
        tracing::info!(
            target: "audit",
            event = "federation.share_rejected",
            reason = "incoming_disabled",
            "👮🏻‍♂️ federated share refused: incoming shares are off",
        );
        return message(
            StatusCode::SERVICE_UNAVAILABLE,
            "Server does not support federated cloud sharing",
        );
    }
    incoming::receive_share(state, req).await
}

/// `POST /ocm/notifications`, as the reference answers with incoming
/// shares off.
async fn receive_notification(State(state): State<Arc<AppState>>, req: Request) -> Response {
    if !incoming() {
        tracing::info!(
            target: "audit",
            event = "federation.notification_rejected",
            reason = "incoming_disabled",
            "👮🏻‍♂️ federation notification refused: incoming shares are off",
        );
        return message(
            StatusCode::NOT_IMPLEMENTED,
            "Action \"incoming shares disabled!\" not supported or implemented.",
        );
    }
    incoming::receive_notification(state, req).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cloud_ids_are_written_as_nextcloud_writes_them() {
        assert_eq!(
            cloud_id("https://cloud.example/", "Alice"),
            "Alice@cloud.example"
        );
        assert_eq!(
            cloud_id("http://localhost:8095", "Alice"),
            "Alice@http://localhost:8095"
        );
        assert_eq!(
            cloud_id("https://example.org/nc", "bob"),
            "bob@example.org/nc"
        );
    }

    #[test]
    fn discovery_names_the_key_and_no_unsupported_capability() {
        let d = document("https://cloud.example", "35.0.4", "PEM");
        assert_eq!(d["endPoint"], "https://cloud.example/ocm");
        assert_eq!(
            d["publicKey"]["keyId"],
            "https://cloud.example/ocm#signature"
        );
        assert_eq!(
            d["resourceTypes"][0]["protocols"]["webdav"],
            "/public.php/webdav/"
        );
        let caps: Vec<&str> = d["capabilities"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(Value::as_str)
            .collect();
        assert!(!caps.contains(&"http-sig") && !caps.contains(&"exchange-token"));
    }
}
