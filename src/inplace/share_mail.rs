//! Shares by mail (`shareType=4`, Nextcloud's sharebymail app).
//!
//! On Nextcloud a share by mail is a public link that remembers whom it
//! was sent to and mails the link (and, separately, its password) there.
//! Here it is exactly that: an upstream link through `ShareService`, plus
//! a row in `inplace.nc_mail_shares` (layer schema step 16) naming the
//! address. Decision `inplace/docs/decisions/nc-share-by-mail.md`.

use std::collections::HashMap;

use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::application::ports::email_sender::EmailMessage;
use crate::common::di::AppState;
use crate::interfaces::errors::AppError;

/// `shareType` of a share by mail.
pub(super) const SHARE_TYPE_MAIL: i64 = 4;

/// Most addresses one share goes to.
pub(super) const MOST: usize = 50;

/// Whom a share by mail was sent to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Sent {
    /// The recipient a client shows; empty in a file request, whose
    /// recipients are all in `others`.
    pub email: String,
    /// The others of a share sent to several at once; they do not see each
    /// other.
    pub others: Vec<String>,
}

impl Sent {
    fn addresses(&self) -> impl Iterator<Item = &str> {
        std::iter::once(&self.email)
            .chain(&self.others)
            .map(String::as_str)
            .filter(|a| !a.is_empty())
    }

    /// From `shareWith` and the attribute `shareWith`/`emails`, which has
    /// all of them. `None` when one is not an address.
    pub(crate) fn read(share_with: &str, attributes: Option<&String>) -> Option<Self> {
        let listed: Vec<String> = attributes
            .and_then(|a| serde_json::from_str::<Vec<Value>>(a).ok())
            .into_iter()
            .flatten()
            .find(|a| a["scope"] == "shareWith" && a["key"] == "emails")
            .and_then(|a| serde_json::from_value(a["value"].clone()).ok())
            .unwrap_or_default();
        let mut others: Vec<String> = Vec::new();
        for email in listed {
            let known = |o: &str| o.eq_ignore_ascii_case(&email);
            if !known(share_with) && !others.iter().any(|o| known(o)) {
                others.push(email);
            }
        }
        let sent = Self {
            email: share_with.to_owned(),
            others,
        };
        (sent.others.len() < MOST && sent.addresses().all(valid)).then_some(sent)
    }
}

/// Whom each of `ids` that is a share by mail was sent to.
pub(super) async fn load(state: &AppState, ids: &[Uuid]) -> HashMap<Uuid, Sent> {
    let Some(pool) = state.db_pool.as_deref() else {
        return HashMap::new();
    };
    let rows: Result<Vec<(Uuid, String, Vec<String>)>, sqlx::Error> = sqlx::query_as(
        "SELECT share_id, email, others FROM inplace.nc_mail_shares WHERE share_id = ANY($1)",
    )
    .bind(ids)
    .fetch_all(pool)
    .await;
    match rows {
        Ok(rows) => rows
            .into_iter()
            .map(|(id, email, others)| (id, Sent { email, others }))
            .collect(),
        Err(e) => {
            tracing::warn!(target: "oxicloud::inplace", error = %e, "mail share lookup failed");
            HashMap::new()
        }
    }
}

/// Remember that link `id` was sent to `email`. Also the importer's.
pub(crate) async fn write(pool: &sqlx::PgPool, id: Uuid, email: &str) -> Result<(), sqlx::Error> {
    let sent = Sent {
        email: email.to_owned(),
        others: Vec::new(),
    };
    write_all(pool, id, &sent).await
}

/// Remember everyone link `id` was sent to.
pub(crate) async fn write_all(
    pool: &sqlx::PgPool,
    id: Uuid,
    sent: &Sent,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO inplace.nc_mail_shares (share_id, email, others) VALUES ($1, $2, $3)
         ON CONFLICT (share_id) DO UPDATE SET email = EXCLUDED.email, others = EXCLUDED.others",
    )
    .bind(id)
    .bind(&sent.email)
    .bind(&sent.others)
    .execute(pool)
    .await?;
    Ok(())
}

pub(super) async fn save(state: &AppState, id: Uuid, sent: &Sent) -> Result<(), AppError> {
    let pool = state
        .db_pool
        .as_deref()
        .ok_or_else(|| AppError::internal_error("no database"))?;
    write_all(pool, id, sent)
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
pub(in crate::inplace) fn valid(email: &str) -> bool {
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
pub(super) fn mark(v: &mut Value, sent: &Sent) {
    let email = sent.email.as_str();
    if let Value::Object(m) = v {
        m.insert("share_type".into(), SHARE_TYPE_MAIL.into());
        m.insert("share_with".into(), email.into());
        m.insert("share_with_displayname".into(), email.into());
        m.insert("mail_send".into(), 1.into());
        m.insert("send_password_by_talk".into(), false.into());
        m.insert("password_expiration_time".into(), Value::Null);
        if !sent.others.is_empty() {
            let all: Vec<&str> = sent.addresses().collect();
            let mut list = vec![json!({ "scope": "shareWith", "key": "emails", "value": all })];
            let before = m.get("attributes").and_then(Value::as_str);
            list.extend(
                before
                    .and_then(|a| serde_json::from_str::<Vec<Value>>(a).ok())
                    .into_iter()
                    .flatten(),
            );
            m.insert("attributes".into(), Value::from(list).to_string().into());
        }
        m.remove("url");
    }
}

/// Which of Nextcloud's mails about a share by mail.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Mail<'a> {
    /// The link, with note and last day.
    Link,
    /// The password, on its own so that a forwarded link stays locked.
    Password(&'a str),
    /// A note written after the link was sent.
    Note,
}

/// What the mails about a share say.
pub(super) struct About<'a> {
    pub owner: &'a str,
    /// Where an answer goes; the mail itself comes from the server.
    pub owner_email: &'a str,
    pub item: &'a str,
    pub url: &'a str,
    pub note: &'a str,
    pub expires: Option<DateTime<Utc>>,
}

impl About<'_> {
    fn message(&self, mail: Mail<'_>, to: &str) -> EmailMessage {
        let Self {
            owner, item, url, ..
        } = self;
        let open = format!("Open shared item: {url}");
        let (subject, mut body) = match mail {
            Mail::Link => {
                let mut body = vec![format!("{owner} shared {item} with you.")];
                if !self.note.trim().is_empty() {
                    body.push(format!("Note: {}", self.note));
                }
                if let Some(end) = self.expires {
                    body.push(format!(
                        "This share is valid until {} at midnight.",
                        end.format("%b %-d, %Y")
                    ));
                }
                body.push(open);
                (format!("{owner} shared {item} with you"), body)
            }
            Mail::Password(password) => (
                format!("Password to access {item} shared to you by {owner}"),
                vec![
                    format!(
                        "{owner} shared {item} with you. You should have already received a \
                         separate mail with a link to access it."
                    ),
                    "It is protected with the following password:".into(),
                    password.to_owned(),
                ],
            ),
            Mail::Note => (
                format!("{owner} added a note to a file shared with you"),
                vec![
                    format!("{owner} shared {item} with you and wants to add:"),
                    self.note.to_owned(),
                    open,
                ],
            ),
        };
        if self.owner_email.contains('@') {
            body.push(format!("To answer, write to {}.", self.owner_email));
        }
        // A name with a line break must not start a header of its own.
        let subject = subject.replace(char::is_control, " ");
        EmailMessage {
            to: to.to_string(),
            subject,
            text_body: format!("{}\n", body.join("\n\n")),
            html_body: None,
        }
    }
}

/// Send `mails` to everyone the share went to, each in a mail of their own.
/// `Ok` without a mail server: the share stands, as it does on a Nextcloud
/// whose mail is not set up.
pub(super) async fn notify(
    state: &AppState,
    about: &About<'_>,
    to: &Sent,
    mails: &[Mail<'_>],
) -> Result<(), ()> {
    let Some(sender) = state.email_sender.as_ref() else {
        tracing::debug!(target: "oxicloud::inplace", "no mail server; share by mail not mailed");
        return Ok(());
    };
    for mail in mails {
        for address in to.addresses() {
            if let Err(e) = sender.send(about.message(*mail, address)).await {
                tracing::warn!(target: "oxicloud::inplace", error = %e, "share by mail could not be sent");
                return Err(());
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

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
        let carol = Sent::read("carol@example.com", None).unwrap();
        mark(&mut v, &carol);
        assert_eq!(v["share_type"], 4);
        assert_eq!(v["share_with"], "carol@example.com");
        assert_eq!(v["share_with_displayname"], "carol@example.com");
        assert_eq!(v["mail_send"], 1);
        assert!(v.get("url").is_none());
    }

    #[test]
    fn several_addresses_are_one_share() {
        let list = |emails: &[&str]| {
            json!([{ "scope": "shareWith", "key": "emails", "value": emails }]).to_string()
        };
        let two = list(&["e@example.com", "f@example.com", "F@example.com"]);
        let sent = Sent::read("e@example.com", Some(&two)).unwrap();
        assert_eq!(sent.others, ["f@example.com"]);
        let mut v = json!({"attributes": null});
        mark(&mut v, &sent);
        assert_eq!(
            v["attributes"],
            list(&["e@example.com", "f@example.com"]).as_str()
        );
        let bad = list(&["e@example.com", "nobody"]);
        assert_eq!(Sent::read("e@example.com", Some(&bad)), None);
        let many: Vec<String> = (0..MOST + 1).map(|i| format!("a{i}@example.com")).collect();
        let many = list(&many.iter().map(String::as_str).collect::<Vec<_>>());
        assert_eq!(Sent::read("a0@example.com", Some(&many)), None);
    }

    #[test]
    fn password_goes_in_its_own_mail() {
        let about = About {
            owner: "bob",
            owner_email: "bob@example.com",
            item: "a\nb.txt",
            url: "https://x/s/t",
            note: "Please read",
            expires: "2027-02-03T23:59:59Z".parse().ok(),
        };
        let link = about.message(Mail::Link, "c@d.de");
        assert_eq!(link.subject, "bob shared a b.txt with you");
        for part in ["https://x/s/t", "Please read", "until Feb 3, 2027"] {
            assert!(link.text_body.contains(part), "{part}");
        }
        let password = about.message(Mail::Password("pw1"), "c@d.de");
        assert!(password.text_body.contains("pw1"));
        assert!(!password.text_body.contains("/s/t"));
        assert!(!link.text_body.contains("pw1"));
        let note = about.message(Mail::Note, "c@d.de");
        assert!(note.text_body.contains("Please read") && note.text_body.contains("/s/t"));
        assert!(note.text_body.contains("bob@example.com"));
    }
}
