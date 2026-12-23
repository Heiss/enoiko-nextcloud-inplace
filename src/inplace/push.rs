//! Push notifications as Nextcloud's notifications app sends them:
//! `POST`/`DELETE /ocs/v2.php/apps/notifications/api/v2/push` and the
//! encrypted hand-over to the push proxy.
//!
//! The Android and iOS apps show a notification only when it is pushed;
//! upstream answered the registration with an empty object and never sent
//! anything. Measured on the 35.0.4 reference and from the app's protocol
//! (decision `inplace/docs/decisions/nc-push.md`):
//!
//! * The phone registers with `pushTokenHash` (SHA-512 hex of its push
//!   token), `devicePublicKey` (RSA, PEM) and `proxyServer` (an `https`
//!   URL). Each refusal is 400 with `data.message` `INVALID_PUSHTOKEN_HASH`,
//!   `INVALID_DEVICE_KEY`, `INVALID_PROXY_SERVER` or, for a credential that
//!   is not an app password, `INVALID_SESSION_TOKEN`.
//! * The answer (201) is the account's public key, a `deviceIdentifier`
//!   (base64 SHA-512 of `json([cloudId, tokenId])`) and `signature`, the
//!   account key's RSA-SHA512 signature of that JSON; the phone passes
//!   both to the proxy, which checks them against the public key.
//! * One registration per app password; `DELETE` removes it (202, or 200
//!   when there was none). Revoking the app password removes it too.
//! * Each new notification goes to the proxy (`POST {proxy}/notifications`,
//!   form field `notifications[n]`) as `{deviceIdentifier, pushTokenHash,
//!   subject, signature, priority, type}`: `subject` is
//!   `{nid, app, subject, type, id}` encrypted with the device key
//!   (RSA-OAEP with SHA-1, at most 200 bytes, the subject shortened with
//!   "…"), `signature` the account key's RSA-SHA512 signature of that
//!   ciphertext. A notification read or deleted is withdrawn the same way
//!   (`{nid, delete: true}`, several as `{nids, delete-multiple: true}`,
//!   type `background`). Devices the proxy reports `unknown` are dropped.
//!
//! What leaves the server is encrypted for the phone; the proxy sees
//! only the device identifier and the push token hash, as with Nextcloud.
//! Delivery is best effort, as Nextcloud's: the phones also fetch the
//! list when opened.

use std::collections::HashMap;
use std::sync::{Arc, LazyLock};

use axum::{
    body::Bytes,
    extract::State,
    http::{HeaderMap, StatusCode, Uri, header},
    response::{IntoResponse, Response},
};
use base64::Engine;
use rsa::pkcs8::{
    DecodePrivateKey, DecodePublicKey, EncodePrivateKey, EncodePublicKey, LineEnding,
};
use rsa::sha2::{Digest, Sha512};
use rsa::{Oaep, Pkcs1v15Sign, RsaPrivateKey, RsaPublicKey};
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

use super::shares::{ocs, params};
use crate::application::ports::scope_ports::{Condition, Op};
use crate::application::services::scope_table::{PolicyRegistry, Site};
use crate::common::di::AppState;
use crate::interfaces::middleware::auth::AuthUser;

pub const PUSH: &str = "/ocs/v2.php/apps/notifications/api/v2/push";
/// The longest encrypted payload Nextcloud sends.
const MAX_DATA: usize = 200;
/// Notifications per request to the proxy.
const CHUNK: usize = 20;
const BATCH: i64 = 200;
const B64: base64::engine::GeneralPurpose = base64::engine::general_purpose::STANDARD;

/// The proxy's address comes from the phone, so the server posts only to
/// public addresses, unless the operator sets
/// `ENOIKO_NEXTCLOUD_ALLOW_LOCAL_PUSH_PROXY=true` (a proxy on the own
/// network; the suite's fake proxy on the loopback).
fn allow_local() -> bool {
    static ALLOWED: LazyLock<bool> = LazyLock::new(|| {
        std::env::var("ENOIKO_NEXTCLOUD_ALLOW_LOCAL_PUSH_PROXY")
            .is_ok_and(|v| v == "true" || v == "1")
    });
    *ALLOWED
}

/// The longest answer of a proxy that is read.
const MAX_ANSWER: usize = 1024 * 1024;

static HTTP: LazyLock<reqwest::Client> = LazyLock::new(|| {
    super::outbound::public_only(allow_local())
        .timeout(std::time::Duration::from_secs(10))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap_or_default()
});

/// `POST` is upstream's route (pointed here by a seam); `DELETE` is added.
pub fn declare_policies(reg: &mut PolicyRegistry) {
    // Scopeless like the rest of the notifications API: every client's
    // app password must reach it.
    reg.declare(
        Site::Exact(Op::Rest("DELETE", PUSH)),
        vec![Condition::scopeless()],
    );
}

pub fn non_spec_ops() -> Vec<Op> {
    vec![Op::Rest("DELETE", PUSH)]
}

fn refused(uri: &Uri, reason: &str) -> Response {
    ocs(
        uri,
        StatusCode::BAD_REQUEST,
        "",
        json!({ "message": reason }),
    )
}

fn failed(uri: &Uri, e: impl std::fmt::Display) -> Response {
    tracing::error!(target: "oxicloud::inplace", error = %e, "push registration failed");
    ocs(
        uri,
        StatusCode::INTERNAL_SERVER_ERROR,
        "Internal error",
        json!([]),
    )
}

fn valid_token_hash(h: &str) -> bool {
    h.len() == 128 && h.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// Nextcloud takes `https` proxies only. With [`allow_local`] also a proxy on
/// the loopback, which the suite runs.
fn valid_proxy(url: &str) -> bool {
    if url.len() > 256 {
        return false;
    }
    let Ok(u) = url::Url::parse(url) else {
        return false;
    };
    if !super::outbound::host_permitted(&u, allow_local())
        || !u.username().is_empty()
        || u.password().is_some()
    {
        return false;
    }
    match u.scheme() {
        "https" => true,
        // Nextcloud takes plain http for a proxy on the own machine only.
        "http" => allow_local() && matches!(u.host_str(), Some("localhost" | "127.0.0.1")),
        _ => false,
    }
}

/// The app password the request authenticated with: Basic, or the one
/// behind an OAuth2 bearer token.
async fn app_password_id(state: &AppState, headers: &HeaderMap, user: Uuid) -> Option<Uuid> {
    let raw = headers.get(header::AUTHORIZATION)?.to_str().ok()?;
    let (_, password) = super::oauth2::credentials(state, raw).await?;
    let nc = state.nextcloud.as_ref()?;
    nc.app_passwords
        .id_by_password(user, &password)
        .await
        .ok()
        .flatten()
}

/// The account's signing key, made on first use.
async fn account_key(pool: &PgPool, user: Uuid) -> Result<(RsaPrivateKey, String), String> {
    let row: Option<(String, Vec<u8>, Vec<u8>, String)> = sqlx::query_as(
        "SELECT public_key, nonce, private_key, key_id FROM inplace.nc_push_keys WHERE user_id = $1",
    )
    .bind(user)
    .fetch_optional(pool)
    .await
    .map_err(|e| e.to_string())?;
    if let Some((public, nonce, sealed, kid)) = row {
        let der = super::totp::open(&nonce, &sealed, &kid)
            .ok_or("push key sealed with another key (ENOIKO_TOTP_KEY changed?)")?;
        let key = RsaPrivateKey::from_pkcs8_der(&der).map_err(|e| e.to_string())?;
        return Ok((key, public));
    }
    let key = tokio::task::spawn_blocking(|| {
        RsaPrivateKey::new(&mut aes_gcm::aead::OsRng, 2048).map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| e.to_string())??;
    store_key(pool, user, &key).await?;
    Box::pin(account_key(pool, user)).await
}

/// Give the account this signing key, unless it has one.
async fn store_key(pool: &PgPool, user: Uuid, key: &RsaPrivateKey) -> Result<(), String> {
    let public = key
        .to_public_key()
        .to_public_key_pem(LineEnding::LF)
        .map_err(|e| e.to_string())?;
    let der = key.to_pkcs8_der().map_err(|e| e.to_string())?;
    let (nonce, sealed, kid) = super::totp::seal(der.as_bytes()).map_err(|e| e.to_string())?;
    // A concurrent first registration may have won; theirs stays.
    sqlx::query(
        "INSERT INTO inplace.nc_push_keys (user_id, public_key, nonce, private_key, key_id)
         VALUES ($1, $2, $3, $4, $5) ON CONFLICT (user_id) DO NOTHING",
    )
    .bind(user)
    .bind(&public)
    .bind(&nonce)
    .bind(&sealed)
    .bind(&kid)
    .execute(pool)
    .await
    .map_err(|e| e.to_string())?;
    Ok(())
}

/// A phone as Nextcloud knew it, for the importer.
pub(in crate::inplace) struct Registration {
    pub app_password: Uuid,
    pub device_identifier: String,
    pub device_public_key: String,
    pub push_token_hash: String,
    pub proxy_server: String,
    pub app_type: String,
}

/// Go on pushing to a phone that registered with Nextcloud. Its proxy knows
/// it by an identifier signed with the account's key there, so both come
/// along as they are. `false`: a registration [`register`] would refuse.
pub(in crate::inplace) async fn adopt(
    pool: &PgPool,
    user: Uuid,
    r: &Registration,
) -> Result<bool, String> {
    if !valid_token_hash(&r.push_token_hash)
        || !valid_proxy(&r.proxy_server)
        || RsaPublicKey::from_public_key_pem(r.device_public_key.trim()).is_err()
    {
        return Ok(false);
    }
    save_device(pool, user, r)
        .await
        .map_err(|e| e.to_string())?;
    Ok(true)
}

/// The key Nextcloud signed the account's pushes with.
pub(in crate::inplace) async fn adopt_key(
    pool: &PgPool,
    user: Uuid,
    pem: &str,
) -> Result<(), String> {
    let key = RsaPrivateKey::from_pkcs8_pem(pem).map_err(|e| e.to_string())?;
    store_key(pool, user, &key).await
}

async fn save_device(pool: &PgPool, user: Uuid, r: &Registration) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO inplace.nc_push_devices
                (app_password_id, user_id, device_identifier, device_public_key,
                 push_token_hash, proxy_server, app_type)
         VALUES ($1, $2, $3, $4, $5, $6, $7)
         ON CONFLICT (app_password_id) DO UPDATE SET
            device_identifier = EXCLUDED.device_identifier,
            device_public_key = EXCLUDED.device_public_key,
            push_token_hash = EXCLUDED.push_token_hash,
            proxy_server = EXCLUDED.proxy_server,
            app_type = EXCLUDED.app_type",
    )
    .bind(r.app_password)
    .bind(user)
    .bind(&r.device_identifier)
    .bind(r.device_public_key.trim())
    .bind(&r.push_token_hash)
    .bind(r.proxy_server.trim_end_matches('/'))
    .bind(&r.app_type)
    .execute(pool)
    .await?;
    Ok(())
}

fn sign(key: &RsaPrivateKey, data: &[u8]) -> Result<Vec<u8>, String> {
    key.sign(Pkcs1v15Sign::new::<Sha512>(), &Sha512::digest(data))
        .map_err(|e| e.to_string())
}

/// `uid@host`, Nextcloud's cloud id of the account.
fn cloud_id(base: &str, uid: &str) -> String {
    let host = base
        .split_once("://")
        .map(|(_, rest)| rest)
        .unwrap_or(base)
        .trim_end_matches('/');
    format!("{uid}@{host}")
}

/// Registrations an account may make per hour (`#[UserRateLimit(limit:
/// 10, period: 3600)]` on Nextcloud's `registerDevice`; every attempt
/// counts, refused ones too). Kept per process.
const RATE_LIMIT: usize = 10;
const RATE_PERIOD: std::time::Duration = std::time::Duration::from_secs(3600);

/// Counts this attempt and tells whether it is within the limit.
fn within_rate(user: Uuid, now: std::time::Instant) -> bool {
    static SEEN: LazyLock<std::sync::Mutex<HashMap<Uuid, Vec<std::time::Instant>>>> =
        LazyLock::new(Default::default);
    let Ok(mut seen) = SEEN.lock() else {
        return true;
    };
    seen.retain(|_, times| {
        times.retain(|t| now.duration_since(*t) < RATE_PERIOD);
        !times.is_empty()
    });
    let times = seen.entry(user).or_default();
    if times.len() >= RATE_LIMIT {
        return false;
    }
    times.push(now);
    true
}

/// Which app registers, from its user agent, as Nextcloud tells them apart.
fn app_type(headers: &HeaderMap) -> &'static str {
    let agent = headers
        .get(header::USER_AGENT)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    let talk = [
        "Mozilla/5.0 (Android) Nextcloud-Talk v",
        "Mozilla/5.0 (iOS) Nextcloud-Talk v",
    ];
    let files = [
        "Mozilla/5.0 (Android) Nextcloud-android",
        "Mozilla/5.0 (Android) ownCloud-android",
        "Mozilla/5.0 (iOS) Nextcloud-iOS",
        "Mozilla/5.0 (iOS) ownCloud-iOS",
    ];
    if talk.iter().any(|p| agent.starts_with(p)) {
        "talk"
    } else if files.iter().any(|p| agent.starts_with(p)) {
        "nextcloud"
    } else {
        "unknown"
    }
}

/// `POST push`: register this app password's device.
pub async fn register(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if !within_rate(user.id, std::time::Instant::now()) {
        tracing::info!(
            target: "audit",
            event = "nc_push.rejected",
            reason = "rate_limited",
            caller_id = %user.id,
            "👮🏻‍♂️ push registration refused: more than ten in an hour",
        );
        return StatusCode::TOO_MANY_REQUESTS.into_response();
    }
    let Some(pool) = state.db_pool.as_deref() else {
        return failed(&uri, "no database");
    };
    let p = params(&uri, &headers, &body);
    let token_hash = p.get("pushTokenHash").map(String::as_str).unwrap_or("");
    if !valid_token_hash(token_hash) {
        return refused(&uri, "INVALID_PUSHTOKEN_HASH");
    }
    let device_key = p.get("devicePublicKey").map(|k| k.trim()).unwrap_or("");
    if !device_key.starts_with("-----BEGIN PUBLIC KEY-----")
        || RsaPublicKey::from_public_key_pem(device_key).is_err()
    {
        return refused(&uri, "INVALID_DEVICE_KEY");
    }
    let proxy = p.get("proxyServer").map(|s| s.trim()).unwrap_or("");
    if !valid_proxy(proxy) {
        return refused(&uri, "INVALID_PROXY_SERVER");
    }
    let Some(token) = app_password_id(&state, &headers, user.id).await else {
        return refused(&uri, "INVALID_SESSION_TOKEN");
    };
    let (key, public) = match account_key(pool, user.id).await {
        Ok(k) => k,
        Err(e) => return failed(&uri, e),
    };
    let uid = super::nc_uid::resolve(Some(pool), user.id, &user.username).await;
    let base = state.core.config.base_url();
    let identity = match serde_json::to_string(&json!([cloud_id(&base, &uid), token.to_string()])) {
        Ok(s) => s,
        Err(e) => return failed(&uri, e),
    };
    let signature = match sign(&key, identity.as_bytes()) {
        Ok(s) => B64.encode(s),
        Err(e) => return failed(&uri, e),
    };
    let device_identifier = B64.encode(Sha512::digest(identity.as_bytes()));
    let device = Registration {
        app_password: token,
        device_identifier: device_identifier.clone(),
        device_public_key: device_key.to_owned(),
        push_token_hash: token_hash.to_owned(),
        proxy_server: proxy.to_owned(),
        app_type: app_type(&headers).to_owned(),
    };
    if let Err(e) = save_device(pool, user.id, &device).await {
        return failed(&uri, e);
    }
    ocs(
        &uri,
        StatusCode::CREATED,
        "OK",
        json!({
            "publicKey": public,
            "deviceIdentifier": device_identifier,
            "signature": signature,
        }),
    )
}

/// `DELETE push`: forget this app password's device.
pub async fn unregister(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let Some(pool) = state.db_pool.as_deref() else {
        return failed(&uri, "no database");
    };
    let Some(token) = app_password_id(&state, &headers, user.id).await else {
        return refused(&uri, "INVALID_SESSION_TOKEN");
    };
    match sqlx::query(
        "DELETE FROM inplace.nc_push_devices WHERE app_password_id = $1 AND user_id = $2",
    )
    .bind(token)
    .bind(user.id)
    .execute(pool)
    .await
    {
        Ok(r) if r.rows_affected() > 0 => ocs(&uri, StatusCode::ACCEPTED, "OK", json!([])),
        Ok(_) => ocs(&uri, StatusCode::OK, "OK", json!([])),
        Err(e) => failed(&uri, e),
    }
}

// ───────────────────────────── delivery ────────────────────────────

#[derive(sqlx::FromRow)]
struct Device {
    device_identifier: String,
    device_public_key: String,
    push_token_hash: String,
    proxy_server: String,
}

/// `s` cut to at most `max` bytes at a character boundary.
fn cut(s: &str, max: usize) -> &str {
    if s.len() <= max {
        return s;
    }
    let mut end = max;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

/// The clear-text payload of a new notification, at most [`MAX_DATA`]
/// bytes of JSON, the subject shortened with "…" as Nextcloud does.
fn new_payload(nid: i64, line: &Value) -> String {
    let field = |k: &str| line.get(k).cloned().unwrap_or(Value::Null);
    let mut data = json!({
        "nid": nid,
        "app": field("app"),
        "subject": "",
        "type": field("object_type"),
        "id": field("object_id"),
    });
    let subject = line.get("subject").and_then(Value::as_str).unwrap_or("");
    let room = MAX_DATA.saturating_sub(data.to_string().len() + 2);
    // JSON escaping can grow the text; shrink until it fits.
    let mut keep = room.min(subject.len());
    loop {
        let short = cut(subject, keep);
        let text = if short.len() < subject.len() {
            format!("{short}…")
        } else {
            short.to_owned()
        };
        data["subject"] = json!(text);
        let out = data.to_string();
        if out.len() <= MAX_DATA || keep == 0 {
            return out;
        }
        keep = keep.saturating_sub(8);
    }
}

fn delete_payload(nids: &[i64]) -> String {
    match nids {
        [one] => json!({ "nid": one, "delete": true }).to_string(),
        many => json!({ "nids": many, "delete-multiple": true }).to_string(),
    }
}

/// One entry of the proxy's `notifications` list.
fn sealed_for(
    key: &RsaPrivateKey,
    device: &Device,
    data: &str,
    background: bool,
) -> Result<String, String> {
    let device_key = RsaPublicKey::from_public_key_pem(device.device_public_key.trim())
        .map_err(|e| e.to_string())?;
    let encrypted = device_key
        // Nextcloud's `push_encryption_padding` defaults to OAEP, which is
        // PHP's OPENSSL_PKCS1_OAEP_PADDING: SHA-1 for both hash and MGF1.
        .encrypt(
            &mut aes_gcm::aead::OsRng,
            Oaep::new::<sha1_010::Sha1>(),
            data.as_bytes(),
        )
        .map_err(|e| e.to_string())?;
    let signature = sign(key, &encrypted)?;
    Ok(json!({
        "deviceIdentifier": device.device_identifier,
        "pushTokenHash": device.push_token_hash,
        "subject": B64.encode(&encrypted),
        "signature": B64.encode(signature),
        "priority": "normal",
        "type": if background { "background" } else { "alert" },
    })
    .to_string())
}

/// Hand queued notifications to the proxies. Returns how many queue
/// entries were taken; they leave the queue whatever the proxy answers.
pub async fn drain(state: &AppState, pool: &PgPool) -> Result<u64, String> {
    let taken: Vec<(Uuid, Uuid, String, Option<i64>)> = sqlx::query_as(
        "DELETE FROM inplace.nc_push_queue
          WHERE id IN (SELECT id FROM inplace.nc_push_queue ORDER BY id
                        LIMIT $1 FOR UPDATE SKIP LOCKED)
          RETURNING user_id, notification_id, kind, nid",
    )
    .bind(BATCH)
    .fetch_all(pool)
    .await
    .map_err(|e| e.to_string())?;
    let count = taken.len() as u64;
    let mut by_user: HashMap<Uuid, (Vec<Uuid>, Vec<i64>)> = HashMap::new();
    for (user, notification, kind, nid) in taken {
        let entry = by_user.entry(user).or_default();
        match (kind.as_str(), nid) {
            ("new", _) => entry.0.push(notification),
            (_, Some(nid)) => entry.1.push(nid),
            _ => {}
        }
    }
    let mut outgoing: HashMap<String, Vec<String>> = HashMap::new();
    for (user, (new, gone)) in by_user {
        if let Err(e) = prepare(state, pool, user, &new, &gone, &mut outgoing).await {
            tracing::warn!(target: "oxicloud::inplace", user_id = %user, error = %e,
                "push notifications not prepared");
        }
    }
    for (proxy, entries) in outgoing {
        for chunk in entries.chunks(CHUNK) {
            send(pool, &proxy, chunk).await;
        }
    }
    Ok(count)
}

async fn prepare(
    state: &AppState,
    pool: &PgPool,
    user: Uuid,
    new: &[Uuid],
    gone: &[i64],
    outgoing: &mut HashMap<String, Vec<String>>,
) -> Result<(), String> {
    let devices: Vec<Device> = sqlx::query_as(
        "SELECT device_identifier, device_public_key, push_token_hash, proxy_server
           FROM inplace.nc_push_devices WHERE user_id = $1",
    )
    .bind(user)
    .fetch_all(pool)
    .await
    .map_err(|e| e.to_string())?;
    if devices.is_empty() {
        return Ok(());
    }
    let (key, _) = account_key(pool, user).await?;
    let mut payloads: Vec<(String, bool)> = Vec::new();
    for id in new {
        if let Some((nid, line)) = super::notifications::for_push(state, pool, *id).await {
            payloads.push((new_payload(nid, &line), false));
        }
    }
    // Ten numbers per withdrawal, as Nextcloud: more would not fit the
    // ciphertext the device key can carry.
    for ids in gone.chunks(10) {
        payloads.push((delete_payload(ids), true));
    }
    for device in &devices {
        for (data, background) in &payloads {
            match sealed_for(&key, device, data, *background) {
                Ok(entry) => outgoing
                    .entry(device.proxy_server.clone())
                    .or_default()
                    .push(entry),
                Err(e) => tracing::warn!(target: "oxicloud::inplace", user_id = %user,
                    error = %e, "push notification not encrypted for a device"),
            }
        }
    }
    Ok(())
}

async fn send(pool: &PgPool, proxy: &str, entries: &[String]) {
    let form: Vec<(String, &str)> = entries
        .iter()
        .enumerate()
        .map(|(i, e)| (format!("notifications[{i}]"), e.as_str()))
        .collect();
    let res = HTTP
        .post(format!("{proxy}/notifications"))
        .form(&form)
        .send()
        .await;
    let mut res = match res {
        Ok(r) => r,
        Err(e) => {
            tracing::warn!(target: "oxicloud::inplace", error = %e, "push proxy not reached");
            return;
        }
    };
    let status = res.status();
    let mut body = Vec::new();
    while let Ok(Some(chunk)) = res.chunk().await {
        if body.len() + chunk.len() > MAX_ANSWER {
            break;
        }
        body.extend_from_slice(&chunk);
    }
    let body: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    if !status.is_success() {
        tracing::warn!(target: "oxicloud::inplace", status = %status, "push proxy refused notifications");
    }
    // Devices the proxy no longer knows (app removed, token rotated).
    let unknown: Vec<String> = body
        .get("unknown")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default();
    if !unknown.is_empty()
        && let Err(e) = sqlx::query(
            "DELETE FROM inplace.nc_push_devices
              WHERE device_identifier = ANY($1) AND proxy_server = $2",
        )
        .bind(&unknown)
        .bind(proxy)
        .execute(pool)
        .await
    {
        tracing::warn!(target: "oxicloud::inplace", error = %e, "unknown push devices not dropped");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registration_input_as_nextcloud_checks_it() {
        assert!(valid_token_hash(&"a1".repeat(64)));
        assert!(!valid_token_hash(&"A1".repeat(64)));
        assert!(!valid_token_hash("abc"));
        assert!(valid_proxy("https://push-notifications.nextcloud.com/"));
        assert!(!valid_proxy("http://example.org/"));
        assert!(!valid_proxy("notaurl"));
        assert!(!valid_proxy("https://user:pw@proxy.example/"));
    }

    // The proxy forwards at most what a 2048-bit key encrypts; Nextcloud
    // keeps the JSON at 200 bytes and marks a cut subject with "…". A
    // payload over that would fail to encrypt and the push would be lost.
    #[test]
    fn payload_fits_and_marks_a_cut() {
        let line = json!({
            "app": "files_sharing", "object_type": "local_share", "object_id": "x",
            "subject": "ä".repeat(300),
        });
        let out = new_payload(7, &line);
        assert!(out.len() <= MAX_DATA, "{}", out.len());
        let v: Value = serde_json::from_str(&out).unwrap();
        assert!(v["subject"].as_str().unwrap().ends_with('…'));
        assert_eq!(v["nid"], 7);
        let short = json!({ "app": "a", "object_type": "t", "object_id": "1", "subject": "hi" });
        let v: Value = serde_json::from_str(&new_payload(1, &short)).unwrap();
        assert_eq!(v["subject"], "hi");
    }

    #[test]
    fn deletions_as_nextcloud_words_them() {
        assert_eq!(
            serde_json::from_str::<Value>(&delete_payload(&[3])).unwrap(),
            json!({ "nid": 3, "delete": true })
        );
        assert_eq!(
            serde_json::from_str::<Value>(&delete_payload(&[3, 4])).unwrap(),
            json!({ "nids": [3, 4], "delete-multiple": true })
        );
    }

    // Nextcloud encrypts with OAEP (SHA-1) by default; a phone set up for
    // that cannot read a PKCS#1 v1.5 ciphertext, so the push would arrive
    // as noise. Ten withdrawn numbers must still fit the device key.
    #[test]
    fn sealed_payload_opens_with_oaep_sha1() {
        use rsa::pkcs8::EncodePublicKey;
        let mut rng = aes_gcm::aead::OsRng;
        let phone = RsaPrivateKey::new(&mut rng, 2048).unwrap();
        let account = RsaPrivateKey::new(&mut rng, 2048).unwrap();
        let device = Device {
            device_identifier: "d".into(),
            device_public_key: RsaPublicKey::from(&phone)
                .to_public_key_pem(rsa::pkcs8::LineEnding::LF)
                .unwrap(),
            push_token_hash: "h".into(),
            proxy_server: "https://p/".into(),
        };
        let ids: Vec<i64> = (0..10).map(|i| 1_000_000_000 + i).collect();
        let data = delete_payload(&ids);
        let entry: Value =
            serde_json::from_str(&sealed_for(&account, &device, &data, true).unwrap()).unwrap();
        let clear = phone
            .decrypt(
                Oaep::new::<sha1_010::Sha1>(),
                &B64.decode(entry["subject"].as_str().unwrap()).unwrap(),
            )
            .unwrap();
        assert_eq!(clear, data.as_bytes());
        assert_eq!(entry["type"], "background");
    }

    // Nextcloud refuses the eleventh registration in an hour with 429;
    // without the limit any account could make the server post to a
    // proxy as often as it likes.
    #[test]
    fn eleventh_registration_in_an_hour_is_refused() {
        let user = Uuid::new_v4();
        let start = std::time::Instant::now();
        for _ in 0..RATE_LIMIT {
            assert!(within_rate(user, start));
        }
        assert!(!within_rate(user, start));
        assert!(within_rate(Uuid::new_v4(), start));
        assert!(within_rate(user, start + RATE_PERIOD));
    }

    #[test]
    fn app_type_from_the_user_agent() {
        let with = |ua: &str| {
            let mut h = HeaderMap::new();
            h.insert(header::USER_AGENT, ua.parse().unwrap());
            app_type(&h)
        };
        assert_eq!(
            with("Mozilla/5.0 (Android) Nextcloud-android/3.30.0"),
            "nextcloud"
        );
        assert_eq!(with("Mozilla/5.0 (iOS) Nextcloud-iOS/6.0"), "nextcloud");
        assert_eq!(with("Mozilla/5.0 (Android) Nextcloud-Talk v20.0"), "talk");
        assert_eq!(with("curl/8"), "unknown");
    }

    #[test]
    fn cloud_id_is_uid_at_host() {
        assert_eq!(
            cloud_id("https://cloud.example/", "Alice"),
            "Alice@cloud.example"
        );
        assert_eq!(
            cloud_id("http://localhost:8093", "bob"),
            "bob@localhost:8093"
        );
    }
}
