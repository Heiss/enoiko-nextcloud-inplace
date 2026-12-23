//! Shares other servers make with accounts here (federation step 2,
//! decision `nc-federation.md`): `POST /ocm/shares`, the pending share and
//! its notification, accept and decline, the sender's unshare.
//!
//! Every request from a peer must carry a draft-cavage signature by the
//! key its own discovery publishes ([`verify`]), and the cloud ids it
//! claims must be on the host it signed as. Answers are the reference's,
//! measured with signed requests from a stand-in server.

use std::sync::{Arc, LazyLock};

use axum::{
    Json,
    body::to_bytes,
    extract::Request,
    http::{HeaderMap, StatusCode, request::Parts},
    response::{IntoResponse, Response},
};
use rsa::RsaPublicKey;
use rsa::pkcs8::DecodePublicKey;
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

use super::signature;
use crate::common::di::AppState;
use crate::domain::entities::notification::NewNotification;
use crate::interfaces::middleware::rate_limit::{RateLimiter, extract_client_ip};

/// `kind` of the notification a pending share becomes.
pub const KIND: &str = "federated_share";

/// What a peer may send in one request.
const BODY_LIMIT: usize = 64 * 1024;

/// `#[FederationRateLimit(limit: 5, period: 1200)]` on the reference's
/// `addShare`: five shares per address in twenty minutes.
static SHARES_PER_ADDRESS: LazyLock<RateLimiter> =
    LazyLock::new(|| RateLimiter::new(5, 1200, 100_000));

fn message(status: StatusCode, text: &str) -> Response {
    (status, Json(json!({ "message": text }))).into_response()
}

fn validation(text: &str) -> Response {
    (
        StatusCode::BAD_REQUEST,
        Json(json!({ "message": text, "validationErrors": [] })),
    )
        .into_response()
}

fn refuse(event: &'static str, reason: &'static str, origin: &str, text: &str) -> Response {
    tracing::info!(
        target: "audit",
        event,
        reason,
        origin = %origin,
        "👮🏻‍♂️ federation request refused: {text}",
    );
    validation(text)
}

// ─────────────────────────── signatures ───────────────────────────

/// A peer that proved who it is: the host it signed as and where its OCM
/// endpoint is.
pub(super) struct Peer {
    /// `host[:port]`, as cloud ids name it.
    pub host: String,
    pub endpoint: String,
}

/// `scheme://host[:port]` and `host[:port]` of a URL.
fn origin(url: &str) -> Option<(String, String)> {
    let u = reqwest::Url::parse(url).ok()?;
    if !matches!(u.scheme(), "http" | "https") {
        return None;
    }
    let host = match u.port() {
        Some(p) => format!("{}:{p}", u.host_str()?),
        None => u.host_str()?.to_owned(),
    };
    Some((format!("{}://{host}", u.scheme()), host))
}

/// The peer's published key and endpoint, from the discovery at the
/// origin of `key_id`. The key must be published under that very id.
async fn published(key_id: &str) -> Option<(RsaPublicKey, String, String)> {
    let (base, host) = origin(key_id)?;
    let d = discovery(&base).await?;
    let key = &d["publicKey"];
    if key["keyId"].as_str() != Some(key_id) {
        return None;
    }
    let pem = key["publicKeyPem"].as_str()?;
    let public = RsaPublicKey::from_public_key_pem(pem).ok()?;
    let endpoint = d["endPoint"].as_str()?.trim_end_matches('/').to_owned();
    Some((public, endpoint, host))
}

/// A server's OCM discovery document (`base` is `scheme://host[/path]`),
/// from `/.well-known/ocm` or the older `/ocm-provider/`, as the reference
/// looks for it.
pub(super) async fn discovery(base: &str) -> Option<Value> {
    let base = base.trim_end_matches('/');
    for path in ["/.well-known/ocm", "/ocm-provider/"] {
        let url = reqwest::Url::parse(&format!("{base}{path}")).ok()?;
        if !matches!(url.scheme(), "http" | "https")
            || !crate::inplace::outbound::host_permitted(
                &url,
                crate::inplace::outbound::allow_local_remote_servers(),
            )
        {
            return None;
        }
        let Ok(answer) = crate::inplace::outbound::REMOTE_SERVERS
            .get(url)
            .timeout(std::time::Duration::from_secs(10))
            .send()
            .await
        else {
            continue;
        };
        if let Ok(d) = answer.json::<Value>().await
            && d["endPoint"].is_string()
        {
            return Some(d);
        }
    }
    None
}

fn header(headers: &HeaderMap, name: &str) -> Option<String> {
    headers.get(name)?.to_str().ok().map(str::to_owned)
}

/// Whether `date` (an HTTP date) is within the allowed skew of now.
fn fresh(date: &str) -> bool {
    chrono::DateTime::parse_from_rfc2822(date).is_ok_and(|d| {
        (chrono::Utc::now().timestamp() - d.timestamp()).abs() <= signature::MAX_SKEW_SECS
    })
}

/// Check a peer's request: signed headers include the digest of this body
/// and a fresh date, and the signature is by the key its discovery
/// publishes under the `keyId` it names.
pub(super) async fn verify(parts: &Parts, body: &[u8]) -> Option<Peer> {
    let p = signature::parse(&header(&parts.headers, "signature")?)?;
    let names: Vec<String> = p.headers.iter().map(|h| h.to_ascii_lowercase()).collect();
    if !["(request-target)", "digest", "date", "host"]
        .iter()
        .all(|n| names.iter().any(|h| h == n))
    {
        return None;
    }
    if header(&parts.headers, "digest")? != signature::digest(body) {
        return None;
    }
    if !fresh(&header(&parts.headers, "date")?) {
        return None;
    }
    let target = parts.uri.path_and_query().map_or("/", |p| p.as_str());
    let text = signature::signing_string(parts.method.as_str(), target, &names, |n| {
        if n == "content-length" {
            // Axum may have consumed it; the body is what was signed.
            Some(header(&parts.headers, n).unwrap_or_else(|| body.len().to_string()))
        } else {
            header(&parts.headers, n)
        }
    })?;
    let (key, endpoint, host) = published(&p.key_id).await?;
    signature::verify(&key, &p.algorithm, &text, &p.signature).then_some(Peer { host, endpoint })
}

/// The host part of a cloud id `user@host`, scheme dropped.
fn cloud_host(cloud_id: &str) -> Option<&str> {
    let (_, host) = cloud_id.rsplit_once('@')?;
    let host = host
        .strip_prefix("https://")
        .or_else(|| host.strip_prefix("http://"))
        .unwrap_or(host);
    Some(host.trim_end_matches('/'))
}

/// The server of a cloud id, as Nextcloud stores `remote`: with scheme
/// (https unless the id says http) and a trailing slash.
pub(super) fn remote_of(cloud_id: &str) -> Option<String> {
    let (_, host) = cloud_id.rsplit_once('@')?;
    let base = if host.starts_with("http://") || host.starts_with("https://") {
        host.trim_end_matches('/').to_owned()
    } else {
        format!("https://{}", host.trim_end_matches('/'))
    };
    Some(format!("{base}/"))
}

async fn read(req: Request) -> Option<(Parts, Vec<u8>)> {
    let (parts, body) = req.into_parts();
    let bytes = to_bytes(body, BODY_LIMIT).await.ok()?;
    Some((parts, bytes.to_vec()))
}

// ─────────────────────────── a new share ───────────────────────────

fn text<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    v.get(key).and_then(Value::as_str).filter(|s| !s.is_empty())
}

/// `POST /ocm/shares` with incoming shares on.
pub(super) async fn receive_share(state: Arc<AppState>, req: Request) -> Response {
    let Some(pool) = state.db_pool.clone() else {
        return StatusCode::NOT_IMPLEMENTED.into_response();
    };
    let ip = extract_client_ip(&req);
    if SHARES_PER_ADDRESS.check_and_increment(&ip).is_err() {
        tracing::info!(target: "audit", event = "federation.share_rejected",
            reason = "rate_limited", ip = %ip, "👮🏻‍♂️ federated share refused: too many");
        return StatusCode::TOO_MANY_REQUESTS.into_response();
    }
    let Some((parts, body)) = read(req).await else {
        return validation("Missing arguments");
    };
    let Some(peer) = verify(&parts, &body).await else {
        return refuse(
            "federation.share_rejected",
            "bad_signature",
            &ip,
            "instance is supposed to sign its request",
        );
    };
    let Ok(share) = serde_json::from_slice::<Value>(&body) else {
        return validation("Missing arguments");
    };
    let fields = (
        text(&share, "shareWith"),
        text(&share, "name"),
        text(&share, "providerId"),
        text(&share, "owner"),
        text(&share, "resourceType"),
        text(&share, "shareType"),
    );
    let (Some(share_with), Some(name), Some(remote_id), Some(owner), Some(resource), Some(kind)) =
        fields
    else {
        return validation("Missing arguments");
    };
    if share["protocol"]["name"].as_str() != Some("webdav") {
        return message(
            StatusCode::NOT_IMPLEMENTED,
            "Unsupported protocol for data exchange.",
        );
    }
    let Some(secret) = text(&share["protocol"]["options"], "sharedSecret") else {
        return validation("Missing sharedSecret in protocol");
    };
    let sender = text(&share, "sender")
        .or_else(|| text(&share, "sharedBy"))
        .unwrap_or(owner);
    // Only the owner must be on the signing server: a reshare is offered
    // by the owner's server in the name of a user on another one, and the
    // reference takes it (measured).
    {
        let host = cloud_host(owner).unwrap_or_default();
        if !host.eq_ignore_ascii_case(&peer.host) {
            return refuse(
                "federation.share_rejected",
                "origin_mismatch",
                &peer.host,
                &format!(
                    "claimed origin {host} does not match signed origin {}",
                    peer.host
                ),
            );
        }
    }
    if kind != "user" {
        // The reference fails with a 500 on group shares; refuse plainly.
        return message(
            StatusCode::NOT_IMPLEMENTED,
            &format!("Share type \"{kind}\" not implemented"),
        );
    }
    let base = state
        .core
        .config
        .base_url()
        .trim_end_matches('/')
        .to_owned();
    let uid = share_with.rsplit_once('@').map_or(share_with, |(u, _)| u);
    let account = match crate::inplace::provisioning::account(&pool, uid).await {
        Ok(Some(a)) => a,
        Ok(None) => {
            return refuse(
                "federation.share_rejected",
                "unknown_user",
                &peer.host,
                &format!("User \"{uid}\" does not exists at {base}"),
            );
        }
        Err(e) => return internal(&e),
    };
    let Some(remote) = remote_of(owner) else {
        return validation("Missing arguments");
    };
    let owner_name = text(&share, "ownerDisplayName").unwrap_or(owner);
    let sender_name = text(&share, "senderDisplayName")
        .or_else(|| text(&share, "sharedByDisplayName"))
        .unwrap_or(sender);
    let name = name.trim_start_matches('/');
    let id: i64 = match sqlx::query_scalar(
        "INSERT INTO inplace.nc_remote_shares
             (user_id, remote, endpoint, remote_id, secret, name, owner, owner_name,
              sender, sender_name, resource_type)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11)
         ON CONFLICT (remote, remote_id, user_id) DO UPDATE
             SET secret = EXCLUDED.secret, name = EXCLUDED.name, endpoint = EXCLUDED.endpoint
         RETURNING id",
    )
    .bind(account.id)
    .bind(&remote)
    .bind(&peer.endpoint)
    .bind(remote_id)
    .bind(secret)
    .bind(name)
    .bind(owner)
    .bind(owner_name)
    .bind(sender)
    .bind(sender_name)
    .bind(resource)
    .fetch_one(&*pool)
    .await
    {
        Ok(id) => id,
        Err(e) => return internal(&e),
    };
    if let Some(service) = state.notification_service.as_ref() {
        let new = NewNotification {
            user_id: account.id,
            kind: KIND.into(),
            payload: pending(id, name, sender, &remote),
        };
        if let Err(e) = service.create(new).await {
            tracing::warn!(target: "oxicloud::nc", "federated share notification failed: {e}");
        }
    }
    let shown =
        crate::inplace::nc_profile::display_name(Some(&pool), account.id, &account.uid).await;
    (
        StatusCode::CREATED,
        Json(json!({ "recipientDisplayName": &*shown, "recipientUserId": account.uid })),
    )
        .into_response()
}

/// What Nextcloud keeps of a share another server made with an account here.
pub(in crate::inplace) struct Known {
    pub remote: String,
    pub remote_id: String,
    pub secret: String,
    pub name: String,
    /// Only a display name; Nextcloud does not keep the cloud id.
    pub owner_name: String,
    /// `None` until it is accepted.
    pub mountpoint: Option<String>,
    /// What the account marked in it, by path within the share.
    pub favorites: Vec<String>,
}

/// The importer's: take over a share as it is. One that nobody accepted yet
/// keeps its notification. Nothing is sent to the other server.
pub(in crate::inplace) async fn adopt(
    pool: &PgPool,
    user: Uuid,
    k: &Known,
) -> Result<(), sqlx::Error> {
    let remote = format!("{}/", k.remote.trim_end_matches('/'));
    let owner = format!(
        "{}@{}",
        k.owner_name,
        remote.trim_start_matches("https://").trim_end_matches('/')
    );
    let name = k.name.trim_start_matches('/');
    let id: Option<i64> = sqlx::query_scalar(
        "INSERT INTO inplace.nc_remote_shares
             (user_id, remote, endpoint, remote_id, secret, name, owner, owner_name,
              sender, sender_name, resource_type, mountpoint, accepted)
         VALUES ($1, $2, '', $3, $4, $5, $6, $7, $6, $7, 'file', $8, $8 IS NOT NULL)
         ON CONFLICT DO NOTHING RETURNING id",
    )
    .bind(user)
    .bind(&remote)
    .bind(&k.remote_id)
    .bind(&k.secret)
    .bind(name)
    .bind(&owner)
    .bind(&k.owner_name)
    .bind(&k.mountpoint)
    .fetch_optional(pool)
    .await?;
    if let Some(id) = id {
        sqlx::query(
            "INSERT INTO inplace.nc_remote_favorites (user_id, remote_share_id, path)
             SELECT $1, $2, unnest($3::text[]) ON CONFLICT DO NOTHING",
        )
        .bind(user)
        .bind(id)
        .bind(&k.favorites)
        .execute(pool)
        .await?;
    }
    if let (Some(id), None) = (id, &k.mountpoint) {
        sqlx::query("INSERT INTO notif.notifications (user_id, kind, payload) VALUES ($1, $2, $3)")
            .bind(user)
            .bind(KIND)
            .bind(pending(id, name, &owner, &remote))
            .execute(pool)
            .await?;
    }
    Ok(())
}

/// The payload of the notification a pending share becomes.
fn pending(id: i64, name: &str, sender: &str, remote: &str) -> Value {
    json!({
        "remote_share_id": id,
        "name": name,
        "sender": sender,
        "server": remote.trim_end_matches('/'),
    })
}

fn internal(e: &dyn std::fmt::Display) -> Response {
    tracing::error!(target: "oxicloud::nc", "federation: {e}");
    StatusCode::INTERNAL_SERVER_ERROR.into_response()
}

// ─────────────────────────── notifications ───────────────────────────

/// `POST /ocm/notifications` with incoming shares on: the sender took its
/// share back.
pub(super) async fn receive_notification(state: Arc<AppState>, req: Request) -> Response {
    let Some(pool) = state.db_pool.clone() else {
        return StatusCode::NOT_IMPLEMENTED.into_response();
    };
    let ip = extract_client_ip(&req);
    let Some((parts, body)) = read(req).await else {
        return validation("Missing arguments");
    };
    let Some(peer) = verify(&parts, &body).await else {
        return refuse(
            "federation.notification_rejected",
            "bad_signature",
            &ip,
            "instance is supposed to sign its request",
        );
    };
    let Ok(n) = serde_json::from_slice::<Value>(&body) else {
        return validation("Missing arguments");
    };
    let base = state
        .core
        .config
        .base_url()
        .trim_end_matches('/')
        .to_owned();
    let internal_error = || validation(&format!("Internal error at {base}"));
    match n["notificationType"].as_str() {
        Some("SHARE_UNSHARED") => {
            let (Some(remote_id), Some(secret)) = (
                text(&n, "providerId"),
                text(&n["notification"], "sharedSecret"),
            ) else {
                return validation("Missing arguments");
            };
            match unshared(&pool, &peer, remote_id, secret).await {
                Ok(true) => (StatusCode::CREATED, Json(json!([]))).into_response(),
                Ok(false) => refuse(
                    "federation.notification_rejected",
                    "unknown_share",
                    &peer.host,
                    &format!("Internal error at {base}"),
                ),
                Err(e) => {
                    tracing::error!(target: "oxicloud::nc", "federation unshare: {e}");
                    internal_error()
                }
            }
        }
        Some(kind @ ("SHARE_ACCEPTED" | "SHARE_DECLINED")) => {
            let (Some(provider_id), Some(secret)) = (
                text(&n, "providerId"),
                text(&n["notification"], "sharedSecret"),
            ) else {
                return validation("Missing arguments");
            };
            match super::outgoing::answered(&state, &pool, &peer, provider_id, secret, kind).await {
                Ok(true) => (StatusCode::CREATED, Json(json!([]))).into_response(),
                Ok(false) => refuse(
                    "federation.notification_rejected",
                    "unknown_share",
                    &peer.host,
                    &format!("Internal error at {base}"),
                ),
                Err(e) => {
                    tracing::error!(target: "oxicloud::nc", "federation {kind}: {e}");
                    internal_error()
                }
            }
        }
        Some("REQUEST_RESHARE") => {
            let Some(provider_id) = text(&n, "providerId") else {
                return validation("Missing arguments");
            };
            super::reshare::requested(&state, &pool, &peer, provider_id, &n["notification"], &base)
                .await
        }
        Some("RESHARE_UNDO") => {
            let Some(provider_id) = text(&n, "providerId") else {
                return validation("Missing arguments");
            };
            let Some(secret) = text(&n["notification"], "sharedSecret") else {
                return validation("Missing arguments");
            };
            super::reshare::undo(&state, &pool, &peer, provider_id, secret, &base).await
        }
        Some(other) => message(
            StatusCode::NOT_IMPLEMENTED,
            &format!("Action \"{other}\" not supported or implemented."),
        ),
        None => validation("Missing arguments"),
    }
}

/// Drop a share its sender took back: only the owner's server or the
/// resharer's (who withdraws a reshare, `reshare::withdraw`), with its
/// secret, can.
async fn unshared(
    pool: &PgPool,
    peer: &Peer,
    remote_id: &str,
    secret: &str,
) -> Result<bool, sqlx::Error> {
    let rows: Vec<(i64, Uuid, String, String)> = sqlx::query_as(
        "SELECT id, user_id, owner, sender FROM inplace.nc_remote_shares
          WHERE remote_id = $1 AND secret = $2",
    )
    .bind(remote_id)
    .bind(secret)
    .fetch_all(pool)
    .await?;
    let from = |id: &str| cloud_host(id).is_some_and(|h| h.eq_ignore_ascii_case(&peer.host));
    let mine: Vec<(i64, Uuid)> = rows
        .into_iter()
        .filter(|(_, _, owner, sender)| from(owner) || from(sender))
        .map(|(id, user, _, _)| (id, user))
        .collect();
    for (id, user) in &mine {
        forget(pool, *id, *user).await?;
    }
    Ok(!mine.is_empty())
}

/// Remove a share and its pending notification.
pub(super) async fn forget(pool: &PgPool, id: i64, user: Uuid) -> Result<(), sqlx::Error> {
    sqlx::query("DELETE FROM inplace.nc_remote_shares WHERE id = $1")
        .bind(id)
        .execute(pool)
        .await?;
    sqlx::query(
        "DELETE FROM notif.notifications
          WHERE user_id = $1 AND kind = $2 AND (payload->>'remote_share_id')::bigint = $3",
    )
    .bind(user)
    .bind(KIND)
    .bind(id)
    .execute(pool)
    .await?;
    Ok(())
}

// ─────────────────────────── telling the sender ───────────────────────────

/// Where a peer is told something.
pub(super) struct Server<'a> {
    pub remote: &'a str,
    /// Its OCM endpoint; empty for an imported share, as Nextcloud does not
    /// keep it. Then the discovery says.
    pub endpoint: &'a str,
}

impl Server<'_> {
    pub(super) async fn endpoint(&self) -> Result<String, String> {
        match self.endpoint {
            "" => super::outgoing::endpoint_at(self.remote).await,
            known => Ok(known.to_owned()),
        }
    }
}

/// Send a notification to a peer's OCM endpoint, signed. Failures are
/// logged; the local change stands either way, as in Nextcloud.
pub(super) async fn notify(
    pool: &PgPool,
    base: &str,
    to: Server<'_>,
    kind: &str,
    remote_id: &str,
    secret: &str,
    text: &str,
) {
    let endpoint = match to.endpoint().await {
        Ok(e) => e,
        Err(e) => {
            tracing::warn!(target: "oxicloud::nc", "federation notification {kind} not delivered: {e}");
            return;
        }
    };
    let body = json!({
        "notificationType": kind,
        "resourceType": "file",
        "providerId": remote_id,
        "notification": { "sharedSecret": secret, "message": text },
    });
    if let Err(e) = post_signed(pool, base, &format!("{endpoint}/notifications"), &body).await {
        tracing::warn!(target: "oxicloud::nc", "federation notification {kind} not delivered: {e}");
    }
}

/// POST JSON to a peer, signed with this server's key.
pub(super) async fn post_signed(
    pool: &PgPool,
    base: &str,
    url: &str,
    body: &Value,
) -> Result<reqwest::Response, String> {
    let url = reqwest::Url::parse(url).map_err(|e| e.to_string())?;
    if !matches!(url.scheme(), "http" | "https")
        || !crate::inplace::outbound::host_permitted(
            &url,
            crate::inplace::outbound::allow_local_remote_servers(),
        )
    {
        return Err(format!("{url} is not a server this one may reach"));
    }
    let key = super::keys::server_key(pool).await?;
    let bytes = serde_json::to_vec(body).map_err(|e| e.to_string())?;
    let host = match url.port() {
        Some(p) => format!("{}:{p}", url.host_str().unwrap_or_default()),
        None => url.host_str().unwrap_or_default().to_owned(),
    };
    let date = http_date();
    let digest = signature::digest(&bytes);
    let length = bytes.len().to_string();
    let target = match url.query() {
        Some(q) => format!("{}?{q}", url.path()),
        None => url.path().to_owned(),
    };
    let names: Vec<String> = signature::SIGNED.split(' ').map(str::to_owned).collect();
    let text = signature::signing_string("POST", &target, &names, |n| match n {
        "content-length" => Some(length.clone()),
        "date" => Some(date.clone()),
        "digest" => Some(digest.clone()),
        "host" => Some(host.clone()),
        _ => None,
    })
    .ok_or("unsignable request")?;
    let sig = signature::header(&key.private, &super::key_id(base), &text);
    crate::inplace::outbound::REMOTE_SERVERS
        .post(url)
        .timeout(std::time::Duration::from_secs(30))
        .header("Content-Type", "application/json")
        .header("Date", date)
        .header("Digest", digest)
        .header("Signature", sig)
        .body(bytes)
        .send()
        .await
        .map_err(|e| e.to_string())
}

/// Now as an HTTP date, the `Date` header.
fn http_date() -> String {
    chrono::Utc::now()
        .format("%a, %d %b %Y %H:%M:%S GMT")
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cloud_ids_name_their_server() {
        assert_eq!(
            cloud_host("carol@http://172.17.0.1:9123"),
            Some("172.17.0.1:9123")
        );
        assert_eq!(cloud_host("carol@cloud.example"), Some("cloud.example"));
        assert_eq!(cloud_host("a@b@cloud.example/"), Some("cloud.example"));
        assert_eq!(
            remote_of("carol@http://172.17.0.1:9123").as_deref(),
            Some("http://172.17.0.1:9123/")
        );
        assert_eq!(
            remote_of("carol@cloud.example").as_deref(),
            Some("https://cloud.example/")
        );
    }

    #[test]
    fn origins_carry_their_port() {
        assert_eq!(
            origin("http://172.17.0.1:9123/ocm#signature"),
            Some(("http://172.17.0.1:9123".into(), "172.17.0.1:9123".into()))
        );
        assert_eq!(
            origin("https://cloud.example/ocm#signature"),
            Some(("https://cloud.example".into(), "cloud.example".into()))
        );
        assert_eq!(origin("file:///etc/passwd"), None);
    }

    #[test]
    fn stale_dates_are_refused() {
        let now = http_date();
        assert!(fresh(&now));
        assert!(!fresh("Wed, 01 Jan 2020 00:00:00 GMT"));
        assert!(!fresh("yesterday"));
    }
}
