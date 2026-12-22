//! Shares by mail (`shareType=4`, Nextcloud's sharebymail app).
//!
//! On Nextcloud a share by mail is a public link that remembers whom it
//! was sent to and mails the link (and, separately, its password) there.
//! Here it is exactly that: an upstream link through `ShareService`, plus
//! a row in `inplace.nc_mail_shares` (layer schema step 16) naming the
//! address. Decision `inplace/docs/decisions/nc-share-by-mail.md`.

use std::collections::HashMap;

use serde_json::Value;
use uuid::Uuid;

use crate::application::ports::email_sender::EmailMessage;
use crate::common::di::AppState;
use crate::interfaces::errors::AppError;

/// `shareType` of a share by mail.
pub(super) const SHARE_TYPE_MAIL: i64 = 4;

/// The address of each of `ids` that is a share by mail.
pub(super) async fn load(state: &AppState, ids: &[Uuid]) -> HashMap<Uuid, String> {
    let Some(pool) = state.db_pool.as_deref() else {
        return HashMap::new();
    };
    let rows: Result<Vec<(Uuid, String)>, sqlx::Error> = sqlx::query_as(
        "SELECT share_id, email FROM inplace.nc_mail_shares WHERE share_id = ANY($1)",
    )
    .bind(ids)
    .fetch_all(pool)
    .await;
    match rows {
        Ok(rows) => rows.into_iter().collect(),
        Err(e) => {
            tracing::warn!(target: "oxicloud::inplace", error = %e, "mail share lookup failed");
            HashMap::new()
        }
    }
}

/// Remember that link `id` was sent to `email`. Also the importer's.
pub(crate) async fn write(pool: &sqlx::PgPool, id: Uuid, email: &str) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO inplace.nc_mail_shares (share_id, email) VALUES ($1, $2)
         ON CONFLICT (share_id) DO UPDATE SET email = EXCLUDED.email",
    )
    .bind(id)
    .bind(email)
    .execute(pool)
    .await?;
    Ok(())
}

pub(super) async fn save(state: &AppState, id: Uuid, email: &str) -> Result<(), AppError> {
    let pool = state
        .db_pool
        .as_deref()
        .ok_or_else(|| AppError::internal_error("no database"))?;
    write(pool, id, email)
        .await
        .map_err(|e| AppError::internal_error(format!("mail share: {e}")))
}

/// Whether `owner` already sent `item_id` to `email` (Nextcloud refuses a
/// second one).
pub(super) async fn already_sent(
    state: &AppState,
    owner: Uuid,
    item_id: &str,
    email: &str,
) -> bool {
    let Some(pool) = state.db_pool.as_deref() else {
        return false;
    };
    sqlx::query_scalar::<_, bool>(
        "SELECT EXISTS (SELECT 1 FROM inplace.nc_mail_shares m
                          JOIN storage.shares s ON s.id = m.share_id
                         WHERE s.created_by = $1 AND s.item_id = $2
                           AND lower(m.email) = lower($3))",
    )
    .bind(owner)
    .bind(item_id)
    .bind(email)
    .fetch_one(pool)
    .await
    .unwrap_or(false)
}

/// A plausible single address: one `@`, something on both sides, a dot in
/// the domain, no whitespace or list separators.
pub(super) fn valid(email: &str) -> bool {
    let Some((local, domain)) = email.split_once('@') else {
        return false;
    };
    !local.is_empty()
        && domain.contains('.')
        && !domain.starts_with('.')
        && !domain.ends_with('.')
        && !domain.contains('@')
        && email.len() <= 254
        && !email
            .chars()
            .any(|c| c.is_whitespace() || matches!(c, ',' | ';' | '<' | '>' | '"'))
}

/// Turn a rendered link into the share by mail Nextcloud lists: type 4,
/// the address as recipient, no `url`.
pub(super) fn mark(v: &mut Value, email: &str) {
    if let Value::Object(m) = v {
        m.insert("share_type".into(), SHARE_TYPE_MAIL.into());
        m.insert("share_with".into(), email.into());
        m.insert("share_with_displayname".into(), email.into());
        m.insert("mail_send".into(), 1.into());
        m.insert("send_password_by_talk".into(), false.into());
        m.insert("password_expiration_time".into(), Value::Null);
        m.remove("url");
    }
}

/// The mails Nextcloud sends: the link, and the password on its own.
fn messages(
    owner: &str,
    item: &str,
    url: &str,
    email: &str,
    password: Option<&str>,
) -> Vec<EmailMessage> {
    let mut out = vec![EmailMessage {
        to: email.to_string(),
        subject: format!("{owner} shared »{item}« with you"),
        text_body: format!("{owner} shared »{item}« with you.\n\nOpen »{item}«: {url}\n"),
        html_body: None,
    }];
    if let Some(pw) = password {
        out.push(EmailMessage {
            to: email.to_string(),
            subject: format!("Password to access »{item}« shared to you by {owner}"),
            text_body: format!(
                "{owner} shared »{item}« with you.\n\
                 It is protected with the following password: {pw}\n"
            ),
            html_body: None,
        });
    }
    out
}

/// Send the share's mails. `Ok` without a mail server: the share stands,
/// as it does on a Nextcloud whose mail is not set up.
pub(super) async fn notify(
    state: &AppState,
    owner: &str,
    item: &str,
    url: &str,
    email: &str,
    password: Option<&str>,
) -> Result<(), ()> {
    let Some(sender) = state.email_sender.as_ref() else {
        tracing::debug!(target: "oxicloud::inplace", "no mail server; share by mail not mailed");
        return Ok(());
    };
    for m in messages(owner, item, url, email, password) {
        if let Err(e) = sender.send(m).await {
            tracing::warn!(target: "oxicloud::inplace", error = %e, "share by mail could not be sent");
            return Err(());
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn addresses() {
        for ok in ["carol@example.com", "a.b+c@sub.example.org"] {
            assert!(valid(ok), "{ok}");
        }
        for bad in [
            "notanemail",
            "@example.com",
            "carol@",
            "carol@localhost",
            "a@b@c.de",
            "a b@c.de",
            "a@c.de,b@c.de",
            "carol@.com",
        ] {
            assert!(!valid(bad), "{bad}");
        }
    }

    #[test]
    fn marked_like_nextcloud() {
        let mut v = json!({"share_type": 3, "share_with": null, "url": "x", "mail_send": 0});
        mark(&mut v, "carol@example.com");
        assert_eq!(v["share_type"], 4);
        assert_eq!(v["share_with"], "carol@example.com");
        assert_eq!(v["share_with_displayname"], "carol@example.com");
        assert_eq!(v["mail_send"], 1);
        assert!(v.get("url").is_none());
    }

    #[test]
    fn password_goes_in_its_own_mail() {
        let m = messages("bob", "a.txt", "https://x/s/t", "c@d.de", None);
        assert_eq!(m.len(), 1);
        assert!(m[0].text_body.contains("https://x/s/t"));
        let m = messages("bob", "a.txt", "https://x/s/t", "c@d.de", Some("pw1"));
        assert_eq!(m.len(), 2);
        assert!(!m[0].text_body.contains("pw1"));
        assert!(m[1].text_body.contains("pw1") && !m[1].text_body.contains("/s/t"));
    }
}
