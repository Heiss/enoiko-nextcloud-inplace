//! Calendar objects and cards keep the name a client gave them. Decision
//! `inplace/docs/decisions/nc-dav-object-names.md`.
//!
//! RFC 4791 and 6352 let a client choose an object's name, and Nextcloud
//! keeps it: Thunderbird, iOS and DAVx5 often PUT `<random>.ics` with
//! another UID inside. Upstream files every object as `<UID>.ics` /
//! `<UID>.vcf` and ignores the name, so the object vanished from where the
//! client put it (GET and DELETE by that name were 404) and turned up under
//! a name the client never wrote — a duplicate on its next sync.
//!
//! [`super::delegate::forward`] translates: a PUT whose name differs from
//! the UID's records the pair (layer schema step 26); requests by that name
//! go to the UID's object; hrefs in answers carry the client's name again.

use std::collections::HashMap;

use sqlx::PgPool;
use uuid::Uuid;

/// The UID inside a calendar object or card, unfolded.
pub fn uid_in(body: &str) -> Option<String> {
    let mut lines: Vec<String> = Vec::new();
    for raw in body.split('\n') {
        let raw = raw.strip_suffix('\r').unwrap_or(raw);
        match (raw.strip_prefix([' ', '\t']), lines.last_mut()) {
            (Some(more), Some(last)) => last.push_str(more),
            _ => lines.push(raw.to_owned()),
        }
    }
    lines.iter().find_map(|l| {
        let (name, value) = l.split_once(':')?;
        let name = name.split(';').next()?;
        name.eq_ignore_ascii_case("UID")
            .then(|| value.trim().to_owned())
            .filter(|v| !v.is_empty())
    })
}

/// Upstream's name for the object with `uid`, when it is one this layer can
/// predict: a UID of the characters names are made of.
pub fn upstream_name(uid: &str, ext: &str) -> Option<String> {
    let plain = uid.len() <= 200
        && uid
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.@+=".contains(&b));
    plain.then(|| format!("{uid}{ext}"))
}

/// Upstream's name for the object a client calls `name` in `collection`.
pub async fn upstream_for(pool: &PgPool, collection: Uuid, name: &str) -> Option<String> {
    sqlx::query_scalar(
        "SELECT upstream FROM inplace.nc_dav_names WHERE collection = $1 AND name = $2",
    )
    .bind(collection)
    .bind(name)
    .fetch_optional(pool)
    .await
    .ok()
    .flatten()
}

/// Every renamed object of `collection`: upstream's name → the client's.
pub async fn all(pool: &PgPool, collection: Uuid) -> HashMap<String, String> {
    sqlx::query_as::<_, (String, String)>(
        "SELECT upstream, name FROM inplace.nc_dav_names WHERE collection = $1",
    )
    .bind(collection)
    .fetch_all(pool)
    .await
    .map(|rows| rows.into_iter().collect())
    .unwrap_or_default()
}

pub async fn record(pool: &PgPool, collection: Uuid, name: &str, upstream: &str) {
    let r = sqlx::query(
        "WITH gone AS (DELETE FROM inplace.nc_dav_names
                        WHERE collection = $1 AND (name = $2 OR upstream = $3))
         INSERT INTO inplace.nc_dav_names (collection, name, upstream) VALUES ($1, $2, $3)",
    )
    .bind(collection)
    .bind(name)
    .bind(upstream)
    .execute(pool)
    .await;
    if let Err(e) = r {
        tracing::warn!(target: "oxicloud::inplace", error = %e, "object name not recorded");
    }
}

pub async fn forget(pool: &PgPool, collection: Uuid, upstream: &str) {
    let _ = sqlx::query("DELETE FROM inplace.nc_dav_names WHERE collection = $1 AND upstream = $2")
        .bind(collection)
        .bind(upstream)
        .execute(pool)
        .await;
}

/// Replace object names after `collection_href` in hrefs: `map` takes a
/// name as found to the name wanted.
pub fn rename_hrefs(xml: &str, collection_href: &str, map: &HashMap<String, String>) -> String {
    if map.is_empty() {
        return xml.to_owned();
    }
    let mut out = String::with_capacity(xml.len());
    let mut rest = xml;
    while let Some(at) = rest.find(collection_href) {
        let start = at + collection_href.len();
        out.push_str(&rest[..start]);
        rest = &rest[start..];
        let end = rest.find(['<', '"', '/', ' ']).unwrap_or(rest.len());
        let found = &rest[..end];
        let decoded = urlencoding::decode(found)
            .map(|c| c.into_owned())
            .unwrap_or_default();
        match map.get(&decoded) {
            Some(to) if !rest[end..].starts_with('/') => {
                out.push_str(&urlencoding::encode(to));
            }
            _ => out.push_str(found),
        }
        rest = &rest[end..];
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_uid_is_read_unfolded() {
        let ics =
            "BEGIN:VCALENDAR\r\nBEGIN:VTODO\r\nUID:abc-\r\n def\r\nSUMMARY:x\r\nEND:VTODO\r\n";
        assert_eq!(uid_in(ics).as_deref(), Some("abc-def"));
        assert_eq!(uid_in("BEGIN:VCARD\nuid;x=y:K1\n").as_deref(), Some("K1"));
        assert_eq!(uid_in("BEGIN:VCARD\nFN:x\n"), None);
    }

    #[test]
    fn only_predictable_names_are_translated() {
        assert_eq!(upstream_name("a-1@x", ".ics").as_deref(), Some("a-1@x.ics"));
        assert_eq!(upstream_name("a/b", ".ics"), None);
        assert_eq!(upstream_name("a b", ".vcf"), None);
    }

    #[test]
    fn hrefs_carry_the_clients_names() {
        let cal = "/remote.php/dav/calendars/Alice/personal/";
        let map: HashMap<String, String> =
            [("u-1.ics".to_owned(), "Random Name.ics".to_owned())].into();
        let xml = format!(
            "<d:href>{cal}u-1.ics</d:href><d:href>{cal}u-2.ics</d:href><d:href>{cal}</d:href>"
        );
        let out = rename_hrefs(&xml, cal, &map);
        assert_eq!(
            out,
            format!(
                "<d:href>{cal}Random%20Name.ics</d:href><d:href>{cal}u-2.ics</d:href><d:href>{cal}</d:href>"
            )
        );
    }
}
