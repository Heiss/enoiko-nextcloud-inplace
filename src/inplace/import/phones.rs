//! Phones that get push notifications.
//!
//! A phone registers once, when the account is added to the app, and does not
//! notice that another server answers. What it registered comes along, and
//! the key Nextcloud signed the account's pushes with: the push proxy knows
//! the phone by both.

use std::collections::HashMap;

use uuid::Uuid;

use super::icrypto;
use super::report::Report;
use super::source::{Arg, Source};
use super::target::Target;
use crate::inplace::push::{self, Registration};

/// `passwords`: id of Nextcloud's token → the app password it became.
pub async fn import(
    src: &Source,
    dst: &Target,
    uid: &str,
    user: Uuid,
    passwords: &HashMap<i64, Uuid>,
    rep: &mut Report,
) -> Result<(), String> {
    if !src.has_table("notifications_pushhash").await? {
        return Ok(());
    }
    let rows = src
        .rows(
            "SELECT int(token) AS token, deviceidentifier, devicepublickey, pushtokenhash, \
                    proxyserver, apptype FROM {notifications_pushhash} WHERE uid = ?",
            &[Arg::S(uid)],
        )
        .await?;
    let phones: Vec<Registration> = rows
        .iter()
        .filter_map(|r| {
            Some(Registration {
                // One whose app password did not come over cannot sign in.
                app_password: *passwords.get(&r.int("token"))?,
                device_identifier: r.text("deviceidentifier"),
                device_public_key: r.text("devicepublickey"),
                push_token_hash: r.text("pushtokenhash"),
                proxy_server: r.text("proxyserver"),
                app_type: r.opt("apptype").unwrap_or_else(|| "unknown".into()),
            })
        })
        .collect();
    if phones.is_empty() {
        return Ok(());
    }
    if let Err(e) = key(src, dst, uid, user).await {
        // Without it the proxy refuses every push.
        rep.note(format!(
            "{} phones get no push notifications until the account is added to their app again: {e}",
            phones.len()
        ));
        return Ok(());
    }
    for phone in phones {
        if push::adopt(&dst.pool, user, &phone).await? {
            rep.phones += 1;
        } else {
            rep.note(format!(
                "a phone registered for push notifications at {}, where Enoiko does not send any",
                phone.proxy_server
            ));
        }
    }
    Ok(())
}

async fn key(src: &Source, dst: &Target, uid: &str, user: Uuid) -> Result<(), String> {
    let sealed = src
        .app_data(&format!("identityproof/user-{uid}/private"))
        .await?
        .ok_or("Nextcloud has no key for the account")?;
    let pem = icrypto::decrypt(&String::from_utf8_lossy(&sealed), &src.secret)?;
    push::adopt_key(&dst.pool, user, &String::from_utf8_lossy(&pem)).await
}
