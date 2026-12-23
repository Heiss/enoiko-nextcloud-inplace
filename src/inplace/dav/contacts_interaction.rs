//! "Recently contacted", Nextcloud's contactsinteraction app. Decision
//! `inplace/docs/decisions/nc-contacts-interaction.md`.
//!
//! Sharing a file with an account or by mail puts the recipient into the
//! sharer's "Recently contacted" address book, which phones sync like any
//! other book. As measured on the reference: a card with `FN` (the
//! account's display name, or the address), `CLOUD:<uid>@<server>` for an
//! account, `EMAIL` for an address, and `CATEGORIES:Recently contacted`.
//! A recipient already in one of the sharer's own books is not added; one
//! already in "Recently contacted" is only marked as contacted again.
//! Cards not contacted for seven days are removed, as Nextcloud's
//! cleanup job does.
//!
//! Every door that shares writes a row the triggers of layer schema step
//! 25 queue ([`drain`] reads them): upstream's grants (web client, OCS,
//! the importer excepted) and the layer's mail shares.

use std::sync::Arc;

use sqlx::PgPool;
use uuid::Uuid;

use crate::application::dtos::contact_dto::CreateContactVCardDto;
use crate::application::ports::carddav_ports::ContactUseCase;
use crate::common::di::AppState;

/// How long a card stays without a new contact.
const KEEP_DAYS: i32 = 7;

/// One sharing to remember.
#[derive(Debug, PartialEq)]
enum Recipient {
    Account { uid: String, name: String },
    Mail(String),
}

impl Recipient {
    /// What makes two cards the same person, as stored in
    /// `nc_recent_contacts.key`.
    fn key(&self, server: &str) -> String {
        match self {
            Recipient::Account { uid, .. } => format!("cloud:{uid}@{server}"),
            Recipient::Mail(m) => format!("mail:{}", m.to_lowercase()),
        }
    }

    /// The card Nextcloud writes for them.
    fn card(&self, server: &str) -> String {
        let esc = |s: &str| {
            s.replace('\\', "\\\\")
                .replace(',', "\\,")
                .replace(';', "\\;")
                .replace('\n', "\\n")
        };
        let (fn_, line) = match self {
            Recipient::Account { uid, name } => (name.as_str(), format!("CLOUD:{uid}@{server}")),
            Recipient::Mail(m) => (m.as_str(), format!("EMAIL:{m}")),
        };
        format!(
            "BEGIN:VCARD\r\nVERSION:4.0\r\nPRODID:-//Nextcloud Contacts Interaction//EN\r\n\
             UID:{}\r\nFN:{}\r\nCATEGORIES:Recently contacted\r\n{line}\r\nEND:VCARD\r\n",
            Uuid::new_v4(),
            esc(fn_)
        )
    }

    /// Whether `vcard`, a card of the sharer's own, is this person.
    fn known_in(&self, vcard: &str, server: &str) -> bool {
        let lower = vcard.to_lowercase();
        match self {
            Recipient::Account { uid, .. } => {
                lower.contains(&format!("{}@{}", uid.to_lowercase(), server.to_lowercase()))
            }
            Recipient::Mail(m) => lower.contains(&m.to_lowercase()),
        }
    }
}

/// The key of a contact Nextcloud wrote down, by its cloud id or address.
pub(in crate::inplace) fn key(cloud_id: Option<&str>, email: &str) -> String {
    match cloud_id.and_then(|c| c.rsplit_once('@')) {
        Some((uid, server)) => Recipient::Account {
            uid: uid.to_owned(),
            name: String::new(),
        }
        .key(without_scheme(server)),
        None => Recipient::Mail(email.to_owned()).key(""),
    }
}

/// Take over a card of Nextcloud's, contacted last at `last` (Unix time).
pub(in crate::inplace) async fn adopt(
    pool: &PgPool,
    owner: Uuid,
    contact: Uuid,
    key: &str,
    last: i64,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO inplace.nc_recent_contacts (contact_id, owner, key, last_contact)
         VALUES ($1, $2, $3, to_timestamp($4))
         ON CONFLICT (owner, key) DO UPDATE
            SET last_contact = GREATEST(nc_recent_contacts.last_contact, excluded.last_contact)",
    )
    .bind(contact)
    .bind(owner)
    .bind(key)
    .bind(last as f64)
    .execute(pool)
    .await?;
    Ok(())
}

/// The server part of a Federated Cloud ID: the base URL without scheme.
fn server_of(state: &AppState) -> String {
    without_scheme(&state.core.config.base_url()).to_owned()
}

fn without_scheme(url: &str) -> &str {
    let url = url.trim_end_matches('/');
    url.split_once("://").map_or(url, |(_, host)| host)
}

/// Work through the queue. Returns how many rows were handled.
pub async fn drain(state: &Arc<AppState>, pool: &PgPool) -> Result<usize, sqlx::Error> {
    let rows: Vec<(i64, Uuid, Option<Uuid>, Option<String>)> = sqlx::query_as(
        "DELETE FROM inplace.nc_interaction_queue
          WHERE id IN (SELECT id FROM inplace.nc_interaction_queue ORDER BY id LIMIT 50
                       FOR UPDATE SKIP LOCKED)
      RETURNING id, owner, recipient, email",
    )
    .fetch_all(pool)
    .await?;
    let server = server_of(state);
    for (_, owner, recipient, email) in &rows {
        let who = match (recipient, email) {
            (Some(id), _) => match account(pool, *id).await? {
                Some(r) => r,
                None => continue,
            },
            (None, Some(m)) if !m.trim().is_empty() => Recipient::Mail(m.trim().to_owned()),
            _ => continue,
        };
        if let Err(e) = remember(state, pool, *owner, &who, &server).await {
            tracing::warn!(target: "oxicloud::inplace", owner = %owner, error = %e,
                "recently contacted not recorded");
        }
    }
    Ok(rows.len())
}

async fn account(pool: &PgPool, id: Uuid) -> Result<Option<Recipient>, sqlx::Error> {
    let Some(username) =
        sqlx::query_scalar::<_, String>("SELECT username FROM auth.users WHERE id = $1")
            .bind(id)
            .fetch_optional(pool)
            .await?
    else {
        return Ok(None);
    };
    let uid = super::super::nc_uid::resolve(Some(pool), id, &Arc::<str>::from(username)).await;
    let name = super::super::nc_profile::display_name(Some(pool), id, &uid).await;
    Ok(Some(Recipient::Account {
        uid: uid.to_string(),
        name: name.to_string(),
    }))
}

async fn remember(
    state: &Arc<AppState>,
    pool: &PgPool,
    owner: Uuid,
    who: &Recipient,
    server: &str,
) -> Result<(), String> {
    let db = |e: sqlx::Error| e.to_string();
    let key = who.key(server);
    // Contacted again: only the date moves.
    let touched = sqlx::query(
        "UPDATE inplace.nc_recent_contacts SET last_contact = now() WHERE owner = $1 AND key = $2",
    )
    .bind(owner)
    .bind(&key)
    .execute(pool)
    .await
    .map_err(db)?;
    if touched.rows_affected() > 0 {
        return Ok(());
    }
    // Already one of the owner's contacts: Nextcloud leaves it there.
    let own: Vec<String> = sqlx::query_scalar(
        "SELECT c.vcard FROM carddav.contacts c
           JOIN carddav.address_books b ON b.id = c.address_book_id
          WHERE b.owner_id = $1 AND c.vcard IS NOT NULL
            AND c.address_book_id NOT IN
                (SELECT r.address_book_id FROM inplace.nc_recent_contacts n
                   JOIN carddav.contacts r ON r.id = n.contact_id WHERE n.owner = $1)",
    )
    .bind(owner)
    .fetch_all(pool)
    .await
    .map_err(db)?;
    if own.iter().any(|v| who.known_in(v, server)) {
        return Ok(());
    }
    let book = super::addressbooks::recent_book(state, pool, owner).await?;
    let service = state
        .contact_use_case
        .as_ref()
        .ok_or("contacts are not enabled")?;
    let created = service
        .create_contact_from_vcard(CreateContactVCardDto {
            address_book_id: book.to_string(),
            vcard: who.card(server),
            user_id: owner.to_string(),
        })
        .await
        .map_err(|e| e.to_string())?;
    let id: Uuid = created.id.parse().map_err(|_| "contact id".to_owned())?;
    sqlx::query(
        "INSERT INTO inplace.nc_recent_contacts (contact_id, owner, key, last_contact)
         VALUES ($1, $2, $3, now()) ON CONFLICT (owner, key) DO UPDATE SET last_contact = now()",
    )
    .bind(id)
    .bind(owner)
    .bind(&key)
    .execute(pool)
    .await
    .map_err(db)?;
    Ok(())
}

/// Remove the cards nobody was contacted through for [`KEEP_DAYS`].
pub async fn expire(pool: &PgPool) -> Result<u64, sqlx::Error> {
    sqlx::query(
        "DELETE FROM carddav.contacts WHERE id IN
           (SELECT contact_id FROM inplace.nc_recent_contacts
             WHERE last_contact < now() - make_interval(days => $1))",
    )
    .bind(KEEP_DAYS)
    .execute(pool)
    .await
    .map(|r| r.rows_affected())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cards_read_like_nextclouds() {
        let bob = Recipient::Account {
            uid: "bob".into(),
            name: "Bob, Jr.".into(),
        };
        let card = bob.card("cloud.example.org");
        assert!(card.contains("\r\nFN:Bob\\, Jr.\r\n"), "{card}");
        assert!(card.contains("\r\nCLOUD:bob@cloud.example.org\r\n"));
        assert!(card.contains("\r\nCATEGORIES:Recently contacted\r\n"));
        assert!(card.starts_with("BEGIN:VCARD\r\nVERSION:4.0\r\n"));
        let mail = Recipient::Mail("Ann@Example.org".into());
        assert!(mail.card("x").contains("\r\nEMAIL:Ann@Example.org\r\n"));
        assert_eq!(mail.key("x"), "mail:ann@example.org");
        assert_eq!(bob.key("x"), "cloud:bob@x");
        // Nextcloud leaves the scheme in where it is not https.
        for id in ["bob@x", "bob@http://x/"] {
            assert_eq!(key(Some(id), ""), bob.key("x"));
        }
        assert_eq!(key(None, "Ann@Example.org"), mail.key("x"));
    }

    #[test]
    fn a_known_person_is_recognised() {
        let mail = Recipient::Mail("ann@example.org".into());
        assert!(mail.known_in("BEGIN:VCARD\r\nEMAIL;TYPE=work:Ann@Example.org\r\n", "x"));
        assert!(!mail.known_in("BEGIN:VCARD\r\nEMAIL:bob@example.org\r\n", "x"));
        let bob = Recipient::Account {
            uid: "bob".into(),
            name: "Bob".into(),
        };
        assert!(bob.known_in("CLOUD:bob@x\r\n", "x"));
    }
}
