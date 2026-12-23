//! Sharing with an account on another server (`shareType=6`, step 3 of
//! decision `nc-federation.md`).
//!
//! On Nextcloud a federated share is a link-like share with its own token:
//! the token travels to the recipient's server in a signed `POST
//! <endPoint>/shares`, and that server mounts the share over this one's
//! `/public.php/webdav` with the token as the Basic user. Here it is the
//! same: an upstream link through `ShareService` (with the rights the
//! share grants, `link_rights`), plus a row in `inplace.nc_federated_shares`
//! (layer schema step 29) naming the recipient and their server's OCM
//! endpoint. Taking it back tells that server `SHARE_UNSHARED`; its
//! `SHARE_ACCEPTED` and `SHARE_DECLINED` come back through
//! `/ocm/notifications` (`incoming::receive_notification`).
//!
//! Every call goes through `outbound::REMOTE_SERVERS`: the recipient's
//! server is named by the user, so it is reached only at public addresses
//! (unless `allow_local_remote_servers`), without redirects.

use std::collections::HashMap;

use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

use super::incoming::{Peer, Server, discovery, notify, post_signed, remote_of};
use crate::application::ports::share_ports::ShareUseCase;
use crate::common::di::AppState;

/// `shareType` of a share with a user on another server.
pub(crate) const SHARE_TYPE_REMOTE: i64 = 6;

/// Whom a federated share went to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Remote {
    /// The recipient's cloud id, as the sharer wrote it.
    pub share_with: String,
    /// The cloud id of the user on another server who asked for this
    /// share, when it is a reshare (`reshare.rs`).
    pub shared_by: Option<String>,
}

/// `user@server` split into the user and the server's base URL (https
/// unless the id says http), as the reference reads a cloud id. `None`
/// when either part is empty or the id cannot be a cloud id.
pub(crate) fn recipient(share_with: &str) -> Option<(String, String)> {
    let share_with = share_with.trim();
    if share_with.chars().any(char::is_whitespace) {
        return None;
    }
    let (user, host) = share_with.rsplit_once('@')?;
    let bare = host
        .strip_prefix("https://")
        .or_else(|| host.strip_prefix("http://"))
        .unwrap_or(host)
        .trim_end_matches('/');
    if user.is_empty() || bare.is_empty() {
        return None;
    }
    let remote = remote_of(share_with)?;
    reqwest::Url::parse(&remote).ok()?;
    Some((user.to_owned(), remote.trim_end_matches('/').to_owned()))
}

/// `host[:port]` of a URL, lowercased.
fn host_of(url: &str) -> Option<String> {
    let u = reqwest::Url::parse(url).ok()?;
    let host = u.host_str()?.to_ascii_lowercase();
    Some(match u.port() {
        Some(p) => format!("{host}:{p}"),
        None => host,
    })
}

/// The sharee search's entry for a cloud id: label and server without an
/// `https://`, as the reference shows them.
pub(crate) fn sharee(share_with: &str) -> Option<Value> {
    let share_with = share_with.trim();
    let (user, host) = share_with.rsplit_once('@')?;
    recipient(share_with)?;
    let server = host.strip_prefix("https://").unwrap_or(host);
    Some(json!({
        "label": format!("{user} ({server})"),
        "uuid": user,
        "name": user,
        "value": {
            "shareType": SHARE_TYPE_REMOTE,
            "shareWith": share_with,
            "server": server,
            "isTrustedServer": false,
        },
    }))
}

/// Whom each of `ids` that is a federated share went to.
pub(crate) async fn load(state: &AppState, ids: &[Uuid]) -> HashMap<Uuid, Remote> {
    let Some(pool) = state.db_pool.as_deref() else {
        return HashMap::new();
    };
    let rows: Result<Vec<(Uuid, String, Option<String>)>, sqlx::Error> = sqlx::query_as(
        "SELECT share_id, share_with, shared_by FROM inplace.nc_federated_shares
          WHERE share_id = ANY($1)",
    )
    .bind(ids)
    .fetch_all(pool)
    .await;
    match rows {
        Ok(rows) => rows
            .into_iter()
            .map(|(id, share_with, shared_by)| {
                (
                    id,
                    Remote {
                        share_with,
                        shared_by,
                    },
                )
            })
            .collect(),
        Err(e) => {
            tracing::error!(target: "oxicloud::nc", "federated shares: {e}");
            HashMap::new()
        }
    }
}

/// Whether `owner` already shares `item_id` with `share_with`; the
/// reference refuses a second one.
pub(crate) async fn already_shared(
    state: &AppState,
    owner: Uuid,
    item_id: &str,
    share_with: &str,
) -> bool {
    let Some(pool) = state.db_pool.as_deref() else {
        return false;
    };
    sqlx::query_scalar::<_, bool>(
        "SELECT EXISTS (SELECT 1 FROM inplace.nc_federated_shares f
                          JOIN storage.shares s ON s.id = f.share_id
                         WHERE s.created_by = $1 AND s.item_id = $2
                           AND lower(f.share_with) = lower($3))",
    )
    .bind(owner)
    .bind(item_id)
    .bind(share_with.trim())
    .fetch_one(pool)
    .await
    .unwrap_or(false)
}

/// Make a rendered link look like the reference's federated share.
pub(crate) fn mark(v: &mut Value, r: &Remote) {
    if let Value::Object(m) = v {
        m.insert("share_type".into(), SHARE_TYPE_REMOTE.into());
        m.insert("share_with".into(), r.share_with.clone().into());
        m.insert("share_with_displayname".into(), "".into());
        m.insert("is_trusted_server".into(), false.into());
        m.insert("mail_send".into(), 0.into());
        m.remove("url");
        m.remove("password");
        m.remove("send_password_by_talk");
        // A reshare is the asking user's on the reference, though it is
        // a share of the owner's file.
        if let Some(by) = &r.shared_by {
            m.insert("uid_owner".into(), by.clone().into());
            m.insert("displayname_owner".into(), by.clone().into());
            m.insert("file_target".into(), "".into());
        }
    }
}

/// What the offer says about the item and the people.
pub(crate) struct Offer<'a> {
    pub share_id: Uuid,
    pub token: &'a str,
    pub name: &'a str,
    pub owner_uid: &'a str,
    pub owner_name: &'a str,
    pub sender_uid: &'a str,
    pub sender_name: &'a str,
    /// The sender's cloud id when they are on another server (a reshare);
    /// otherwise it is `sender_uid` here.
    pub sender_cloud: Option<&'a str>,
}

/// The OCM endpoint of the server at `remote`, from its discovery. It must
/// be on that server: otherwise a discovery document could aim a token at
/// a third party.
pub(crate) async fn endpoint_at(remote: &str) -> Result<String, String> {
    let d = discovery(remote)
        .await
        .ok_or_else(|| format!("no OCM discovery at {remote}"))?;
    let endpoint = d["endPoint"]
        .as_str()
        .ok_or("discovery without endPoint")?
        .trim_end_matches('/')
        .to_owned();
    if host_of(&endpoint).is_none() || host_of(&endpoint) != host_of(remote) {
        return Err(format!("endpoint {endpoint} is not on {remote}"));
    }
    Ok(endpoint)
}

/// The importer's: the link `id` was a share with `share_with` on another
/// server, which knows it as `provider_id` and goes on using its token.
/// Where that server takes notifications is asked when there is one.
/// `asked_by`: whose server asked for it, and its number there, when it is a
/// share somebody elsewhere passed on (`reshare.rs`).
pub(in crate::inplace) async fn adopt(
    pool: &PgPool,
    id: Uuid,
    share_with: &str,
    provider_id: &str,
    accepted: bool,
    asked_by: Option<(&str, &str)>,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO inplace.nc_federated_shares
             (share_id, share_with, endpoint, accepted, provider_id, shared_by, remote_id)
         VALUES ($1, $2, '', $3, $4, $5, $6) ON CONFLICT DO NOTHING",
    )
    .bind(id)
    .bind(share_with)
    .bind(accepted)
    .bind(provider_id)
    .bind(asked_by.map(|a| a.0))
    .bind(asked_by.map(|a| a.1))
    .execute(pool)
    .await?;
    Ok(())
}

/// Offer the share to the recipient's server and record it. `Err` when
/// that server cannot be found or refuses, as the reference fails then.
/// `Ok` is the `providerId` the other server now knows it by: the share's
/// number, as Nextcloud sends its share id.
pub(crate) async fn offer(state: &AppState, o: &Offer<'_>, to: &str) -> Result<String, String> {
    let pool = state.db_pool.as_deref().ok_or("no database")?;
    let provider_id = crate::inplace::share_numbers::numbers(pool, &[o.share_id])
        .await
        .map_err(|e| e.to_string())?
        .get(&o.share_id)
        .ok_or("share without a number")?
        .to_string();
    let (_, remote) = recipient(to).ok_or("not a cloud id")?;
    let endpoint = endpoint_at(&remote).await?;
    let base = super::base(state);
    let owner = super::cloud_id(&base, o.owner_uid);
    let sender = o
        .sender_cloud
        .map_or_else(|| super::cloud_id(&base, o.sender_uid), str::to_owned);
    let body = json!({
        "shareWith": to,
        "shareType": "user",
        "name": o.name,
        "resourceType": "file",
        "description": "",
        "providerId": provider_id,
        "owner": owner,
        "ownerDisplayName": o.owner_name,
        "sharedBy": sender,
        "sharedByDisplayName": o.sender_name,
        "sender": sender,
        "senderDisplayName": o.sender_name,
        "protocol": {
            "name": "webdav",
            "options": {
                "sharedSecret": o.token,
                "permissions": "{http://open-cloud-mesh.org/ns}share-permissions",
            },
        },
    });
    let r = post_signed(pool, &base, &format!("{endpoint}/shares"), &body).await?;
    if r.status().as_u16() != 201 {
        return Err(format!("{endpoint} answered {}", r.status()));
    }
    sqlx::query(
        "INSERT INTO inplace.nc_federated_shares (share_id, share_with, endpoint, provider_id)
         VALUES ($1, $2, $3, $4)",
    )
    .bind(o.share_id)
    .bind(to.trim())
    .bind(&endpoint)
    .bind(&provider_id)
    .execute(pool)
    .await
    .map_err(|e| e.to_string())?;
    Ok(provider_id)
}

/// What taking a federated share back needs once its link is gone.
#[derive(sqlx::FromRow)]
pub(crate) struct Removal {
    share_with: String,
    endpoint: String,
    token: String,
    /// The share as the other server names it.
    provider_id: String,
}

pub(crate) async fn before_removal(state: &AppState, id: Uuid) -> Option<Removal> {
    let pool = state.db_pool.as_deref()?;
    sqlx::query_as(
        "SELECT f.share_with, f.endpoint, s.token,
                COALESCE(f.provider_id, f.share_id::text) AS provider_id FROM inplace.nc_federated_shares f
           JOIN storage.shares s ON s.id = f.share_id
          WHERE f.share_id = $1",
    )
    .bind(id)
    .fetch_optional(pool)
    .await
    .ok()
    .flatten()
}

/// Tell the recipient's server the share is gone, as the reference does.
pub(crate) async fn removed(state: &AppState, r: &Removal) {
    if let (Some(pool), Some((_, remote))) = (state.db_pool.as_deref(), recipient(&r.share_with)) {
        notify(
            pool,
            &super::base(state),
            Server {
                remote: &remote,
                endpoint: &r.endpoint,
            },
            "SHARE_UNSHARED",
            &r.provider_id,
            &r.token,
            "file is no longer shared with you",
        )
        .await;
    }
}

/// The recipient's server answered a share of ours: accepted, or declined
/// (also when the recipient leaves it later), which removes it here. Only
/// the server the share went to, with its token, can answer it.
pub(super) async fn answered(
    state: &AppState,
    pool: &PgPool,
    peer: &Peer,
    provider_id: &str,
    secret: &str,
    kind: &str,
) -> Result<bool, sqlx::Error> {
    let row: Option<(Uuid, String, Uuid)> = sqlx::query_as(
        "SELECT f.share_id, f.share_with, s.created_by FROM inplace.nc_federated_shares f
           JOIN storage.shares s ON s.id = f.share_id
          WHERE COALESCE(f.provider_id, f.share_id::text) = $1 AND s.token = $2",
    )
    .bind(provider_id)
    .bind(secret)
    .fetch_optional(pool)
    .await?;
    let Some((id, share_with, maker)) = row else {
        return Ok(false);
    };
    let from_recipient = recipient(&share_with)
        .and_then(|(_, remote)| host_of(&remote))
        .is_some_and(|h| h.eq_ignore_ascii_case(&peer.host));
    if !from_recipient {
        tracing::info!(
            target: "audit",
            event = "federation.notification_rejected",
            reason = "not_the_recipient",
            origin = %peer.host,
            share_id = %id,
            "👮🏻‍♂️ federation answer from a server the share did not go to",
        );
        return Ok(false);
    }
    if kind == "SHARE_ACCEPTED" {
        sqlx::query("UPDATE inplace.nc_federated_shares SET accepted = true WHERE share_id = $1")
            .bind(id)
            .execute(pool)
            .await?;
        return Ok(true);
    }
    match state.applications.share_service.as_ref() {
        Some(svc) => {
            if let Err(e) = svc.delete_shared_link(id, maker).await {
                tracing::warn!(target: "oxicloud::nc", "declined federated share {id}: {e}");
            }
        }
        None => {
            sqlx::query("DELETE FROM storage.shares WHERE id = $1")
                .bind(id)
                .execute(pool)
                .await?;
        }
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cloud_ids_are_read_as_the_reference_reads_them() {
        assert_eq!(
            recipient("bob@peer.example"),
            Some(("bob".into(), "https://peer.example".into()))
        );
        assert_eq!(
            recipient("bob@http://172.17.0.1:9123/"),
            Some(("bob".into(), "http://172.17.0.1:9123".into()))
        );
        assert_eq!(
            recipient("a@b@peer.example/nc"),
            Some(("a@b".into(), "https://peer.example/nc".into()))
        );
        assert_eq!(recipient("@peer.example"), None);
        assert_eq!(recipient("bob@"), None);
        assert_eq!(recipient("bob smith@peer.example"), None);
        assert_eq!(recipient("nobody"), None);
    }

    // Measured on the reference: the server is shown without https://,
    // an http:// stays.
    #[test]
    fn hosts_carry_their_port() {
        assert_eq!(
            host_of("http://Peer.example:8080/ocm").as_deref(),
            Some("peer.example:8080")
        );
        assert_eq!(
            host_of("https://peer.example/nc").as_deref(),
            Some("peer.example")
        );
    }

    #[test]
    fn sharee_entries_are_the_references() {
        let e = sharee("remotebob@https://peer.example").unwrap();
        assert_eq!(e["label"], "remotebob (peer.example)");
        assert_eq!(e["value"]["server"], "peer.example");
        assert_eq!(e["value"]["shareWith"], "remotebob@https://peer.example");
        let e = sharee("remotebob@http://172.17.0.1:9123").unwrap();
        assert_eq!(e["label"], "remotebob (http://172.17.0.1:9123)");
        assert_eq!(e["value"]["shareType"], 6);
        assert_eq!(e["value"]["isTrustedServer"], false);
        assert!(sharee("x").is_none());
    }

    #[test]
    fn marked_shares_carry_no_link_address() {
        let mut v =
            json!({"share_type": 3, "url": "https://x/s/t", "password": null, "token": "t"});
        mark(
            &mut v,
            &Remote {
                share_with: "bob@peer.example".into(),
                shared_by: None,
            },
        );
        assert_eq!(v["share_type"], 6);
        assert_eq!(v["share_with"], "bob@peer.example");
        assert_eq!(v["token"], "t");
        assert!(v.get("url").is_none());
    }
}
