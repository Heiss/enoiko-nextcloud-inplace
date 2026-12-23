//! Resharing federated shares (step 4 of decision `nc-federation.md`).
//!
//! On Nextcloud only the owner's server holds a share: a user who received
//! one from elsewhere and shares it on with an account on a third server
//! asks the owner's server to make that share (`REQUEST_RESHARE`), and
//! keeps a row of its own so they can list it and take it back. Both
//! halves are here:
//!
//! - **owner**: [`requested`] makes the share another server asked for —
//!   a federated share of ours like any other (`outgoing::offer`), whose
//!   `shared_by` is the asking user's cloud id and whose `remote_id` is
//!   that server's number for it (layer schema step 30). Taking it back
//!   tells the asking server `RESHARE_UNDO` as well ([`revoked`]).
//! - **resharer**: [`request`] asks the owner's server and keeps the
//!   answer in `inplace.nc_federated_reshares`; [`withdraw`] tells the
//!   recipient's server `SHARE_UNSHARED` and the owner's `RESHARE_UNDO`.
//!
//! [`undo`] answers `RESHARE_UNDO` for either half. Answers are the
//! reference's, measured with signed requests from a stand-in server; the
//! resharer half follows Nextcloud's code, as the reference in the sandbox
//! cannot mount a share from an http server (see the decision).
//!
//! Stricter than the reference, on purpose: a request about a share is
//! taken only from the server the share went to (owner half) or came from
//! (resharer half), not from anyone who knows its token.

use axum::{
    Json,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

use super::incoming::{Peer, Server, notify, post_signed, remote_of};
use super::outgoing::{self, Offer, recipient};
use crate::application::dtos::share_dto::CreateShareDto;
use crate::application::ports::share_ports::ShareUseCase;
use crate::common::di::AppState;
use crate::inplace::{link_rights, shares};

/// Nextcloud's share permission bit.
const SHARE: i64 = 16;

/// What the sending server sends when the resharer withdraws.
const UNSHARED: &str = "file is no longer shared with you";
const REVOKED: &str = "reshare was revoked";

fn host(url: &str) -> Option<String> {
    reqwest::Url::parse(url).ok().map(|u| match u.port() {
        Some(p) => format!("{}:{p}", u.host_str().unwrap_or_default()),
        None => u.host_str().unwrap_or_default().to_owned(),
    })
}

/// Whether `cloud_id`'s server is `peer`.
fn is_from(cloud_id: &str, peer: &Peer) -> bool {
    remote_of(cloud_id)
        .and_then(|r| host(&r))
        .is_some_and(|h| h.eq_ignore_ascii_case(&peer.host))
}

fn missing(name: &str) -> Response {
    (
        StatusCode::BAD_REQUEST,
        Json(json!({
            "message": "RESOURCE_NOT_FOUND",
            "validationErrors": [{ "name": name, "message": "NOT_FOUND" }],
        })),
    )
        .into_response()
}

fn not_found() -> Response {
    (
        StatusCode::FORBIDDEN,
        Json(json!({ "message": "RESOURCE_NOT_FOUND" })),
    )
        .into_response()
}

fn internal(base: &str) -> Response {
    (
        StatusCode::BAD_REQUEST,
        Json(json!({ "message": format!("Internal error at {base}"), "validationErrors": [] })),
    )
        .into_response()
}

fn unknown(id: &str) -> Response {
    (
        StatusCode::BAD_REQUEST,
        Json(json!({ "message": format!("Share not found: {id}"), "validationErrors": [] })),
    )
        .into_response()
}

fn rejected(reason: &'static str, peer: &Peer, id: &str) {
    tracing::info!(
        target: "audit",
        event = "federation.notification_rejected",
        reason,
        origin = %peer.host,
        provider_id = %id,
        "👮🏻‍♂️ federated reshare request refused",
    );
}

// ───────────────────────────── the owner's half ─────────────────────────────

#[derive(sqlx::FromRow)]
struct Shared {
    share_id: Uuid,
    created_by: Uuid,
    item_id: String,
    item_name: Option<String>,
    item_type: String,
    token: String,
    share_with: String,
    shared_by: Option<String>,
}

/// A federated share of ours by the number the other server knows it by:
/// its id, or Nextcloud's number for one the importer carried over.
async fn shared(pool: &PgPool, provider_id: &str) -> Result<Option<Shared>, sqlx::Error> {
    sqlx::query_as(
        "SELECT f.share_id, s.created_by, s.item_id, s.item_name, s.item_type, s.token,
                f.share_with, f.shared_by
           FROM inplace.nc_federated_shares f
           JOIN storage.shares s ON s.id = f.share_id
          WHERE COALESCE(f.provider_id, f.share_id::text) = $1",
    )
    .bind(provider_id)
    .fetch_optional(pool)
    .await
}

/// `REQUEST_RESHARE`: the server a share of ours went to asks us to share
/// it on with `shareWith` for its user. Answers `{token, providerId}` of
/// the new share, which is offered to the new recipient's server.
pub(super) async fn requested(
    state: &AppState,
    pool: &PgPool,
    peer: &Peer,
    provider_id: &str,
    n: &Value,
    base: &str,
) -> Response {
    let text = |k: &str| n.get(k).and_then(Value::as_str).filter(|s| !s.is_empty());
    let Some(secret) = text("sharedSecret") else {
        return missing("sharedSecret");
    };
    let Some(to) = text("shareWith") else {
        return missing("shareWith");
    };
    let sender = match &n["senderId"] {
        Value::String(s) if !s.is_empty() => s.clone(),
        Value::Number(x) => x.to_string(),
        _ => return missing("senderId"),
    };
    let s = match shared(pool, provider_id).await {
        Ok(Some(s)) => s,
        Ok(None) => return unknown(provider_id),
        Err(e) => {
            tracing::error!(target: "oxicloud::nc", "reshare request: {e}");
            return internal(base);
        }
    };
    if s.token != secret {
        rejected("bad_token", peer, provider_id);
        return not_found();
    }
    if !is_from(&s.share_with, peer) {
        rejected("not_the_recipient", peer, provider_id);
        return not_found();
    }
    let (owner_uid, owner_name) = shares::person(Some(pool), s.created_by, None).await;
    // Not back to the owner, as on the reference.
    let back = recipient(to).is_some_and(|(user, remote)| {
        user.eq_ignore_ascii_case(&owner_uid) && host(&remote) == host(base)
    });
    if back || recipient(to).is_none() {
        return internal(base);
    }
    if !super::outgoing() {
        tracing::info!(
            target: "audit",
            event = "federation.share_rejected",
            reason = "outgoing_disabled",
            origin = %peer.host,
            "👮🏻‍♂️ reshare refused: sharing with other servers is switched off",
        );
        return internal(base);
    }
    let bits = match link_rights::of(pool, s.share_id).await {
        Ok(b) => b,
        Err(e) => {
            tracing::error!(target: "oxicloud::nc", "reshare request: {e}");
            return internal(base);
        }
    };
    if bits & SHARE == 0 {
        rejected("resharing_not_allowed", peer, provider_id);
        return internal(base);
    }
    if outgoing::already_shared(state, s.created_by, &s.item_id, to).await {
        return internal(base);
    }
    let is_folder = s.item_type == "folder";
    let Some(resource) = shares::resource_of(is_folder, &s.item_id) else {
        return internal(base);
    };
    let name = s.item_name.clone().unwrap_or_default();
    let dto = CreateShareDto {
        item_id: s.item_id.clone(),
        item_name: s.item_name.clone(),
        item_type: s.item_type.clone(),
        password: None,
        expires_at: None,
        max_downloads: None,
    };
    let link = match shares::new_link(state, s.created_by, resource, dto, bits).await {
        Ok(l) => l,
        Err(e) => {
            tracing::warn!(target: "oxicloud::nc", "reshare link: {e:?}");
            return internal(base);
        }
    };
    let Ok(link_id) = Uuid::parse_str(&link.id) else {
        return internal(base);
    };
    let offer = Offer {
        share_id: link_id,
        token: &link.token,
        name: &name,
        owner_uid: &owner_uid,
        owner_name: &owner_name,
        sender_uid: "",
        sender_name: &s.share_with,
        sender_cloud: Some(&s.share_with),
    };
    let offered = match outgoing::offer(state, &offer, to).await {
        Ok(provider_id) => sqlx::query(
            "UPDATE inplace.nc_federated_shares SET shared_by = $2, remote_id = $3
              WHERE share_id = $1",
        )
        .bind(link_id)
        .bind(&s.share_with)
        .bind(&sender)
        .execute(pool)
        .await
        .map(|_| provider_id)
        .map_err(|e| e.to_string()),
        Err(e) => Err(e),
    };
    let provider_id = match offered {
        Ok(p) => p,
        Err(e) => {
            tracing::warn!(target: "oxicloud::nc", "reshare to {to} not delivered: {e}");
            if let Some(svc) = state.applications.share_service.as_ref()
                && let Err(e) = svc.delete_shared_link(link_id, s.created_by).await
            {
                tracing::warn!(target: "oxicloud::inplace", error = %e, "could not withdraw undelivered reshare");
            }
            return internal(base);
        }
    };
    (
        StatusCode::CREATED,
        Json(json!({ "token": link.token, "providerId": provider_id })),
    )
        .into_response()
}

/// What telling the asking server about a reshare of ours going away
/// needs, read before its link goes: `(shared_by, remote_id, token)`.
pub(crate) async fn before_removal(state: &AppState, id: Uuid) -> Option<(String, String, String)> {
    let pool = state.db_pool.as_deref()?;
    sqlx::query_as(
        "SELECT f.shared_by, f.remote_id, s.token FROM inplace.nc_federated_shares f
           JOIN storage.shares s ON s.id = f.share_id
          WHERE f.share_id = $1 AND f.shared_by IS NOT NULL AND f.remote_id IS NOT NULL",
    )
    .bind(id)
    .fetch_optional(pool)
    .await
    .ok()
    .flatten()
}

/// Tell the server that asked for a reshare that it is gone, as the
/// reference does (`RESHARE_UNDO` with that server's number for it).
pub(crate) async fn revoked(
    state: &AppState,
    (shared_by, remote_id, token): (String, String, String),
) {
    let Some(pool) = state.db_pool.as_deref() else {
        return;
    };
    let Some(remote) = remote_of(&shared_by) else {
        return;
    };
    let to = Server {
        remote: &remote,
        endpoint: "",
    };
    notify(
        pool,
        &super::base(state),
        to,
        "RESHARE_UNDO",
        &remote_id,
        &token,
        REVOKED,
    )
    .await;
}

/// `RESHARE_UNDO`: the asking server withdrew a reshare it asked us for,
/// or the owner's server took back one a user here made.
pub(super) async fn undo(
    state: &AppState,
    pool: &PgPool,
    peer: &Peer,
    provider_id: &str,
    secret: &str,
    base: &str,
) -> Response {
    let ours = match shared(pool, provider_id).await {
        Ok(s) => s.filter(|s| s.shared_by.is_some()),
        Err(e) => {
            tracing::error!(target: "oxicloud::nc", "reshare undo: {e}");
            return internal(base);
        }
    };
    if let Some(s) = ours {
        if s.token != secret {
            rejected("bad_token", peer, provider_id);
            return not_found();
        }
        if !s.shared_by.as_deref().is_some_and(|by| is_from(by, peer)) {
            rejected("not_the_resharer", peer, provider_id);
            return not_found();
        }
        if let Some(svc) = state.applications.share_service.as_ref()
            && let Err(e) = svc.delete_shared_link(s.share_id, s.created_by).await
        {
            tracing::error!(target: "oxicloud::nc", "reshare undo: {e}");
            return internal(base);
        }
        return (StatusCode::CREATED, Json(json!([]))).into_response();
    }
    let theirs: Result<Option<(Uuid, String, String)>, _> = sqlx::query_as(
        "SELECT r.id, r.token, m.remote FROM inplace.nc_federated_reshares r
           JOIN inplace.nc_remote_shares m ON m.id = r.remote_share_id
          WHERE COALESCE(r.sender_id, r.id::text) = $1",
    )
    .bind(provider_id)
    .fetch_optional(pool)
    .await;
    match theirs {
        Ok(Some((id, token, remote))) => {
            if token != secret {
                rejected("bad_token", peer, provider_id);
                return not_found();
            }
            if !host(&remote).is_some_and(|h| h.eq_ignore_ascii_case(&peer.host)) {
                rejected("not_the_owner", peer, provider_id);
                return not_found();
            }
            match sqlx::query("DELETE FROM inplace.nc_federated_reshares WHERE id = $1")
                .bind(id)
                .execute(pool)
                .await
            {
                Ok(_) => (StatusCode::CREATED, Json(json!([]))).into_response(),
                Err(e) => {
                    tracing::error!(target: "oxicloud::nc", "reshare undo: {e}");
                    internal(base)
                }
            }
        }
        Ok(None) => unknown(provider_id),
        Err(e) => {
            tracing::error!(target: "oxicloud::nc", "reshare undo: {e}");
            internal(base)
        }
    }
}

// ─────────────────────────── the resharer's half ────────────────────────────

/// A share received from another server, mounted in a user's files.
#[derive(sqlx::FromRow, Debug, Clone)]
pub(crate) struct Received {
    id: i64,
    remote: String,
    endpoint: String,
    remote_id: String,
    secret: String,
    owner_name: String,
    mountpoint: String,
    file_id: Option<i64>,
    mimetype: Option<String>,
    permissions: Option<i32>,
    mtime: Option<i64>,
    item_type: Option<String>,
    item_size: Option<i64>,
}

const RECEIVED: &str = "SELECT m.id, m.remote, m.endpoint, m.remote_id, m.secret, m.owner_name,
        ltrim(m.mountpoint, '/') AS mountpoint, m.file_id, m.mimetype, m.permissions,
        m.mtime, m.item_type, m.item_size
   FROM inplace.nc_remote_shares m";

/// The accepted share mounted exactly at `path` in `user`'s files: the
/// only thing of a received share the reference reshares through its
/// owner (anything inside it is not the share).
pub(crate) async fn mount_root(state: &AppState, user: Uuid, path: &str) -> Option<Received> {
    let pool = state.db_pool.as_deref()?;
    sqlx::query_as(&format!(
        "{RECEIVED} WHERE m.user_id = $1 AND m.accepted AND m.mountpoint IS NOT NULL
                     AND ltrim(m.mountpoint, '/') = $2"
    ))
    .bind(user)
    .bind(path.trim_matches('/'))
    .fetch_optional(pool)
    .await
    .ok()
    .flatten()
}

impl Received {
    fn is_folder(&self) -> bool {
        self.item_type.as_deref() != Some("file")
    }

    /// What the owner's server let the user do with it, in Nextcloud's
    /// bits; everything but sharing on when it never said.
    fn granted(&self) -> i64 {
        self.permissions.map_or(31, i64::from)
    }

    /// Whether the user may share it on at all.
    pub(crate) fn reshareable(&self) -> bool {
        self.granted() & SHARE != 0
    }

    fn owner_cloud_id(&self) -> String {
        super::mount::remote_owner(&self.owner_name, &self.remote)
    }
}

/// A reshare a user here made, as the OCS API lists it.
pub(crate) struct Reshare {
    pub id: Uuid,
    share_with: String,
    token: String,
    provider_id: String,
    permissions: i32,
    created_at: chrono::DateTime<chrono::Utc>,
    received: Received,
}

const RESHARES: &str = "SELECT r.id, r.share_with, r.token, r.provider_id, r.permissions,
        r.created_at, m.id, m.remote, m.endpoint, m.remote_id, m.secret, m.owner_name,
        ltrim(m.mountpoint, '/') AS mountpoint, m.file_id, m.mimetype, m.permissions,
        m.mtime, m.item_type, m.item_size
   FROM inplace.nc_federated_reshares r
   JOIN inplace.nc_remote_shares m ON m.id = r.remote_share_id";

/// `user`'s reshares, at the mounts they are of.
pub(crate) async fn mine(state: &AppState, user: Uuid) -> Vec<Reshare> {
    let Some(pool) = state.db_pool.as_deref() else {
        return Vec::new();
    };
    reshares(
        pool,
        "WHERE r.user_id = $1 ORDER BY r.created_at",
        user,
        None,
    )
    .await
}

/// One of `user`'s reshares.
pub(crate) async fn find(state: &AppState, user: Uuid, id: Uuid) -> Option<Reshare> {
    let pool = state.db_pool.as_deref()?;
    reshares(pool, "WHERE r.user_id = $1 AND r.id = $2", user, Some(id))
        .await
        .pop()
}

async fn reshares(pool: &PgPool, filter: &str, user: Uuid, id: Option<Uuid>) -> Vec<Reshare> {
    // `m.permissions` and `r.permissions` share a name; the row is read by
    // position for the received half.
    let sql = format!("{RESHARES} {filter}");
    let mut q = sqlx::query(&sql).bind(user);
    if let Some(id) = id {
        q = q.bind(id);
    }
    let rows = match q.fetch_all(pool).await {
        Ok(r) => r,
        Err(e) => {
            tracing::error!(target: "oxicloud::nc", "reshares: {e}");
            return Vec::new();
        }
    };
    use sqlx::Row;
    rows.iter()
        .filter_map(|r| {
            Some(Reshare {
                id: r.try_get(0).ok()?,
                share_with: r.try_get(1).ok()?,
                token: r.try_get(2).ok()?,
                provider_id: r.try_get(3).ok()?,
                permissions: r.try_get(4).ok()?,
                created_at: r.try_get(5).ok()?,
                received: Received {
                    id: r.try_get(6).ok()?,
                    remote: r.try_get(7).ok()?,
                    endpoint: r.try_get(8).ok()?,
                    remote_id: r.try_get(9).ok()?,
                    secret: r.try_get(10).ok()?,
                    owner_name: r.try_get(11).ok()?,
                    mountpoint: r.try_get(12).ok()?,
                    file_id: r.try_get(13).ok()?,
                    mimetype: r.try_get(14).ok()?,
                    permissions: r.try_get(15).ok()?,
                    mtime: r.try_get(16).ok()?,
                    item_type: r.try_get(17).ok()?,
                    item_size: r.try_get(18).ok()?,
                },
            })
        })
        .collect()
}

/// Why a reshare could not be made, with the reference's OCS answer.
pub(crate) struct Refused(pub StatusCode, pub String);

/// Ask the owner's server to share `m` on with `to`, granting `asked` (or
/// all it may) of what the user holds, and remember the answer.
pub(crate) async fn request(
    state: &AppState,
    user: Uuid,
    m: &Received,
    to: &str,
    asked: Option<i64>,
) -> Result<Reshare, Refused> {
    let failed = || Refused(StatusCode::FORBIDDEN, "Failed to create share.".into());
    let pool = state.db_pool.as_deref().ok_or_else(failed)?;
    if !m.reshareable() {
        return Err(failed());
    }
    let full = if m.is_folder() { 31 } else { 19 };
    let bits = asked.unwrap_or(full) & m.granted() & full;
    let taken: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM inplace.nc_federated_reshares
                         WHERE remote_share_id = $1 AND lower(share_with) = lower($2))",
    )
    .bind(m.id)
    .bind(to.trim())
    .fetch_one(pool)
    .await
    .map_err(|_| failed())?;
    if taken {
        return Err(failed());
    }
    let id = Uuid::new_v4();
    // The reshare as the owner's server will name it: its number here.
    let number = crate::inplace::share_numbers::numbers(pool, &[id])
        .await
        .ok()
        .and_then(|n| n.get(&id).copied())
        .ok_or_else(failed)?;
    let body = json!({
        "notificationType": "REQUEST_RESHARE",
        "resourceType": "file",
        "providerId": m.remote_id,
        "notification": {
            "sharedSecret": m.secret,
            "shareWith": to.trim(),
            "senderId": number.to_string(),
            "shareType": outgoing::SHARE_TYPE_REMOTE,
            "message": "Ask owner to reshare the file",
        },
    });
    let base = super::base(state);
    let answer = async {
        let owner = Server {
            remote: &m.remote,
            endpoint: &m.endpoint,
        };
        let url = format!("{}/notifications", owner.endpoint().await?);
        let r = post_signed(pool, &base, &url, &body).await?;
        if r.status().as_u16() != 201 {
            return Err(format!("answered {}", r.status()));
        }
        let v: Value = r.json().await.map_err(|e| e.to_string())?;
        let token = v["token"].as_str().filter(|t| !t.is_empty());
        let provider = match &v["providerId"] {
            Value::String(s) if !s.is_empty() => Some(s.clone()),
            Value::Number(x) => Some(x.to_string()),
            _ => None,
        };
        match (token, provider) {
            (Some(t), Some(p)) => Ok((t.to_owned(), p)),
            _ => Err("no token in the answer".to_owned()),
        }
    }
    .await;
    let (token, provider_id) = answer.map_err(|e| {
        tracing::warn!(target: "oxicloud::nc", "reshare to {to} not made: {e}");
        // What the reference says when the owner's server gave no token.
        Refused(
            StatusCode::FORBIDDEN,
            format!("File is already shared with {}", to.trim()),
        )
    })?;
    let created_at = chrono::Utc::now();
    sqlx::query(
        "INSERT INTO inplace.nc_federated_reshares
             (id, user_id, remote_share_id, share_with, token, provider_id, permissions,
              created_at, sender_id)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)",
    )
    .bind(id)
    .bind(user)
    .bind(m.id)
    .bind(to.trim())
    .bind(&token)
    .bind(&provider_id)
    .bind(i32::try_from(bits).unwrap_or(1))
    .bind(created_at)
    .bind(number.to_string())
    .execute(pool)
    .await
    .map_err(|e| {
        tracing::error!(target: "oxicloud::nc", "reshare row: {e}");
        failed()
    })?;
    Ok(Reshare {
        id,
        share_with: to.trim().to_owned(),
        token,
        provider_id,
        permissions: i32::try_from(bits).unwrap_or(1),
        created_at,
        received: m.clone(),
    })
}

/// A share from elsewhere that a user passed on in Nextcloud.
pub(in crate::inplace) struct PassedOn<'a> {
    /// The secret of the share it was made of.
    pub received: &'a str,
    pub share_with: &'a str,
    pub token: &'a str,
    /// The numbers it has at the owner's server and had at Nextcloud, by
    /// which that server names it.
    pub provider_id: &'a str,
    pub sender_id: &'a str,
    pub permissions: i64,
    pub created_at: chrono::DateTime<chrono::Utc>,
}

/// The importer's: keep `p`, which the owner's server already has. Its id
/// here, or `None` when the user no longer has the share it was made of.
pub(in crate::inplace) async fn adopt(
    pool: &PgPool,
    user: Uuid,
    p: &PassedOn<'_>,
) -> Result<Option<Uuid>, sqlx::Error> {
    let received: Option<i64> = sqlx::query_scalar(
        "SELECT id FROM inplace.nc_remote_shares WHERE user_id = $1 AND secret = $2 AND accepted",
    )
    .bind(user)
    .bind(p.received)
    .fetch_optional(pool)
    .await?;
    let Some(received) = received else {
        return Ok(None);
    };
    sqlx::query(
        "INSERT INTO inplace.nc_federated_reshares
             (id, user_id, remote_share_id, share_with, token, provider_id, permissions,
              created_at, sender_id)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9) ON CONFLICT DO NOTHING",
    )
    .bind(Uuid::new_v4())
    .bind(user)
    .bind(received)
    .bind(p.share_with)
    .bind(p.token)
    .bind(p.provider_id)
    .bind(i32::try_from(p.permissions).unwrap_or(1))
    .bind(p.created_at)
    .bind(p.sender_id)
    .execute(pool)
    .await?;
    // An interrupted run may have left it.
    sqlx::query_scalar(
        "SELECT id FROM inplace.nc_federated_reshares WHERE remote_share_id = $1 AND token = $2",
    )
    .bind(received)
    .bind(p.token)
    .fetch_optional(pool)
    .await
}

/// Take a reshare back: tell the recipient's server and the owner's, as
/// the reference does, then forget it.
pub(crate) async fn withdraw(state: &AppState, r: &Reshare) -> Result<(), sqlx::Error> {
    let Some(pool) = state.db_pool.as_deref() else {
        return Ok(());
    };
    let base = super::base(state);
    if let Some((_, remote)) = recipient(&r.share_with) {
        let to = Server {
            remote: &remote,
            endpoint: "",
        };
        notify(
            pool,
            &base,
            to,
            "SHARE_UNSHARED",
            &r.provider_id,
            &r.token,
            UNSHARED,
        )
        .await;
    }
    let owner = Server {
        remote: &r.received.remote,
        endpoint: &r.received.endpoint,
    };
    notify(
        pool,
        &base,
        owner,
        "RESHARE_UNDO",
        &r.provider_id,
        &r.token,
        REVOKED,
    )
    .await;
    sqlx::query("DELETE FROM inplace.nc_federated_reshares WHERE id = $1")
        .bind(r.id)
        .execute(pool)
        .await?;
    Ok(())
}

/// A reshare as the OCS API shows it: the user's share of a file whose
/// owner is on another server.
pub(crate) fn render(r: &Reshare, uid: &str, display_name: &str) -> Value {
    let m = &r.received;
    let path = format!("/{}", m.mountpoint);
    let name = m.mountpoint.rsplit('/').next().unwrap_or_default();
    let owner = m.owner_cloud_id();
    json!({
        "id": r.id.to_string(),
        "share_type": outgoing::SHARE_TYPE_REMOTE,
        "uid_owner": uid,
        "displayname_owner": display_name,
        "permissions": r.permissions,
        "can_edit": true,
        "can_delete": true,
        "stime": r.created_at.timestamp(),
        "parent": null,
        "expiration": null,
        "token": r.token,
        "uid_file_owner": owner,
        "note": "",
        "label": "",
        "displayname_file_owner": owner,
        "path": path,
        "item_type": if m.is_folder() { "folder" } else { "file" },
        "item_permissions": m.granted(),
        "is-mount-root": true,
        "mount-type": "shared",
        "mimetype": m.mimetype.clone().unwrap_or_else(|| {
            if m.is_folder() { "httpd/unix-directory" } else { "application/octet-stream" }.into()
        }),
        "has_preview": false,
        "storage_id": format!("shared::{path}"),
        "storage": 1,
        "item_source": m.file_id,
        "file_source": m.file_id,
        "file_parent": null,
        "file_target": format!("/{name}"),
        "item_size": m.item_size.unwrap_or(0),
        "item_mtime": m.mtime.unwrap_or(0),
        "is_trusted_server": false,
        "share_with": r.share_with,
        "share_with_displayname": "",
        "mail_send": 0,
        "hide_download": 0,
        "attributes": null,
    })
}

/// Whether a rendered reshare is at `path` (or, with `subfiles`, directly
/// inside it), as the OCS `path` filter asks.
pub(crate) fn at(r: &Reshare, path: &str, subfiles: bool) -> bool {
    let mine = format!("/{}", r.received.mountpoint);
    if subfiles {
        let parent = mine.rsplit_once('/').map_or("", |(d, _)| d);
        let parent = if parent.is_empty() { "/" } else { parent };
        parent == path
    } else {
        mine == path
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn received(permissions: Option<i32>, item_type: &str) -> Received {
        Received {
            id: 1,
            remote: "https://peer.example/".into(),
            endpoint: "https://peer.example/ocm".into(),
            remote_id: "60".into(),
            secret: "s".into(),
            owner_name: "carol".into(),
            mountpoint: "docs/shared".into(),
            file_id: Some(7),
            mimetype: None,
            permissions,
            mtime: None,
            item_type: Some(item_type.into()),
            item_size: None,
        }
    }

    #[test]
    fn only_shares_granted_with_the_share_bit_are_reshared() {
        assert!(received(Some(31), "dir").reshareable());
        assert!(!received(Some(15), "dir").reshareable());
        assert!(received(None, "dir").reshareable());
    }

    #[test]
    fn a_reshare_names_the_remote_owner_and_the_mount() {
        let r = Reshare {
            id: Uuid::nil(),
            share_with: "dave@third.example".into(),
            token: "t".into(),
            provider_id: "61".into(),
            permissions: 19,
            created_at: chrono::Utc::now(),
            received: received(Some(19), "file"),
        };
        let v = render(&r, "bob", "Bob");
        assert_eq!(v["share_type"], 6);
        assert_eq!(v["uid_owner"], "bob");
        assert_eq!(v["uid_file_owner"], "carol@peer.example");
        assert_eq!(v["path"], "/docs/shared");
        assert_eq!(v["item_type"], "file");
        assert!(at(&r, "/docs/shared", false));
        assert!(at(&r, "/docs", true));
        assert!(!at(&r, "/docs", false));
    }

    #[test]
    fn requests_are_only_taken_from_the_server_named() {
        let peer = Peer {
            host: "peer.example".into(),
            endpoint: "https://peer.example/ocm".into(),
        };
        assert!(is_from("bob@peer.example", &peer));
        assert!(is_from("bob@https://Peer.example", &peer));
        assert!(!is_from("bob@other.example", &peer));
        assert!(!is_from("bob@peer.example:8080", &peer));
    }
}
