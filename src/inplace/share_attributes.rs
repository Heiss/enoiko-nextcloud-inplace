//! A share's attributes, and view-only shares
//! ([decision](../../inplace/docs/decisions/nc-share-api.md)).
//!
//! Nextcloud keeps a list of `{scope, key, value}` with each share. The one
//! the server acts on is `permissions`/`download`: false makes a share
//! view-only. Measured on the reference:
//!
//! * the list is answered as it was given (`"[]"` too), `null` without one;
//! * a recipient of a view-only share who shares it on cannot drop the
//!   restriction: the new share gets `download` false and `hide_download`
//!   1, whatever was asked, and a link of it keeps `hide_download`;
//! * below a view-only share a `COPY` is refused, and a `GET` too when the
//!   administrator turned `shareapi_allow_view_without_download` off.
//!
//! The entries other features keep themselves (`shareWith`/`emails` of a
//! share by mail, `fileRequest`) are not stored here; [`mark`] merges the
//! stored list into whatever the share's answer already carries.

use std::collections::HashMap;

use axum::{body::Body, http::StatusCode, response::Response};
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

use crate::common::di::AppState;
use crate::domain::services::authorization::Resource;

/// Nextcloud's answer for an attribute list it cannot read.
pub const INVALID: &str = "Invalid share attributes provided";

/// What is stored for one share.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Stored {
    pub attributes: Vec<Value>,
    pub hide_download: bool,
}

/// Scopes other features keep themselves.
fn kept_elsewhere(a: &Value) -> bool {
    matches!(a["scope"].as_str(), Some("shareWith" | "fileRequest"))
}

fn is_download(a: &Value) -> bool {
    a["scope"] == "permissions" && a["key"] == "download"
}

fn download_off() -> Value {
    json!({ "scope": "permissions", "key": "download", "value": false })
}

/// The `attributes` parameter: `None` when not given, the entries this
/// module keeps when it is a list of `{scope, key, value}`.
pub fn parse(given: Option<&String>) -> Result<Option<Vec<Value>>, &'static str> {
    let Some(given) = given else {
        return Ok(None);
    };
    let list: Vec<Value> = serde_json::from_str(given).map_err(|_| INVALID)?;
    if list
        .iter()
        .any(|a| !a["scope"].is_string() || !a["key"].is_string() || a.get("value").is_none())
    {
        return Err(INVALID);
    }
    Ok(Some(
        list.into_iter().filter(|a| !kept_elsewhere(a)).collect(),
    ))
}

/// Whether a list makes a share view-only.
pub fn forbids_download(list: &[Value]) -> bool {
    list.iter().any(|a| is_download(a) && a["value"] == false)
}

/// What a new or changed share keeps: the given list, with `download` false
/// when the item reached its maker through a view-only share. `None`: no
/// list was given and nothing is inherited.
pub fn settle(given: Option<Vec<Value>>, inherited: bool) -> Option<Stored> {
    if !inherited {
        return given.map(|attributes| Stored {
            attributes,
            hide_download: false,
        });
    }
    let mut attributes: Vec<Value> = given
        .unwrap_or_default()
        .into_iter()
        .filter(|a| !is_download(a))
        .collect();
    attributes.push(download_off());
    Some(Stored {
        attributes,
        hide_download: true,
    })
}

fn db(e: sqlx::Error) -> crate::common::errors::DomainError {
    crate::common::errors::DomainError::internal_error("ShareAttributes", e.to_string())
}

/// Whether `who` reaches `resource` through a share someone made view-only.
pub async fn view_only(pool: &PgPool, who: Uuid, resource: Resource) -> bool {
    if !matches!(resource, Resource::File(_) | Resource::Folder(_)) {
        return false;
    }
    sqlx::query_scalar::<_, bool>("SELECT inplace.nc_view_only($1, $2, $3)")
        .bind(who)
        .bind(resource.type_str())
        .bind(resource.id())
        .fetch_one(pool)
        .await
        .unwrap_or(false)
}

pub async fn save(
    pool: &PgPool,
    share_id: Uuid,
    s: &Stored,
) -> Result<(), crate::common::errors::DomainError> {
    sqlx::query(
        "INSERT INTO inplace.nc_share_attributes (share_id, attributes, hide_download)
         VALUES ($1, $2, $3)
         ON CONFLICT (share_id) DO UPDATE
            SET attributes = EXCLUDED.attributes, hide_download = EXCLUDED.hide_download",
    )
    .bind(share_id)
    .bind(Value::Array(s.attributes.clone()))
    .bind(s.hide_download)
    .execute(pool)
    .await
    .map(|_| ())
    .map_err(db)
}

pub async fn load(pool: &PgPool, ids: &[Uuid]) -> HashMap<Uuid, Stored> {
    let rows: Vec<(Uuid, Value, bool)> = sqlx::query_as(
        "SELECT share_id, attributes, hide_download FROM inplace.nc_share_attributes
          WHERE share_id = ANY($1)",
    )
    .bind(ids)
    .fetch_all(pool)
    .await
    .unwrap_or_default();
    rows.into_iter()
        .map(|(id, a, hide_download)| {
            let attributes = match a {
                Value::Array(l) => l,
                _ => Vec::new(),
            };
            (
                id,
                Stored {
                    attributes,
                    hide_download,
                },
            )
        })
        .collect()
}

pub async fn load_one(state: &AppState, id: Uuid) -> Option<Stored> {
    let pool = state.db_pool.as_deref()?;
    load(pool, &[id]).await.remove(&id)
}

/// What a public link says about downloading what it shows.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct LinkDownload {
    pub attributes: Vec<Value>,
    /// `hideDownload`, kept with the link's label and note.
    pub hidden: bool,
}

impl LinkDownload {
    /// The link's list says no: `/s/{token}/download` answers 403.
    pub fn forbidden(&self) -> bool {
        forbids_download(&self.attributes)
    }

    /// Whether the link's page offers a download button. Nextcloud's page
    /// shows none when the list forbids it or the link hides it; viewing
    /// stays either way.
    pub fn offered(&self) -> bool {
        !self.forbidden() && !self.hidden
    }
}

/// The link `id`'s list and `hideDownload`; nothing stored is "allowed".
pub async fn of_link(pool: &PgPool, id: Uuid) -> LinkDownload {
    let row: Option<(Option<Value>, bool)> = sqlx::query_as(
        "SELECT a.attributes, COALESCE(m.hide_download, false) OR COALESCE(a.hide_download, false)
           FROM (SELECT $1::uuid AS id) x
           LEFT JOIN inplace.nc_share_attributes a ON a.share_id = x.id
           LEFT JOIN inplace.nc_share_meta m ON m.share_id = x.id",
    )
    .bind(id)
    .fetch_optional(pool)
    .await
    .ok()
    .flatten();
    let Some((attributes, hidden)) = row else {
        return LinkDownload::default();
    };
    LinkDownload {
        attributes: match attributes {
            Some(Value::Array(l)) => l,
            _ => Vec::new(),
        },
        hidden,
    }
}

/// A list as Nextcloud writes it: each entry `scope`, `key`, `value` in
/// that order (clients compare the text), whatever order JSONB kept.
pub fn to_text(list: &[Value]) -> String {
    let entries: Vec<String> = list
        .iter()
        .map(|a| {
            format!(
                "{{\"scope\":{},\"key\":{},\"value\":{}}}",
                a["scope"], a["key"], a["value"]
            )
        })
        .collect();
    format!("[{}]", entries.join(","))
}

/// Merge the stored list into a rendered share: entries of the same scope
/// and key are replaced, the rest of what the answer carries stays.
pub fn mark(v: &mut Value, s: &Stored) {
    let Value::Object(m) = v else {
        return;
    };
    let mut list: Vec<Value> = m
        .get("attributes")
        .and_then(Value::as_str)
        .and_then(|a| serde_json::from_str(a).ok())
        .unwrap_or_default();
    list.retain(|a| {
        !s.attributes
            .iter()
            .any(|b| a["scope"] == b["scope"] && a["key"] == b["key"])
    });
    list.extend(s.attributes.iter().cloned());
    m.insert("attributes".into(), to_text(&list).into());
    if s.hide_download {
        m.insert("hide_download".into(), 1.into());
    }
}

/// Mark the rendered share `id` with what is stored for it.
pub async fn mark_one(state: &AppState, id: Uuid, v: &mut Value) {
    if let Some(s) = load_one(state, id).await {
        mark(v, &s);
    }
}

/// `nc:share-attributes` of an item below the share: its list as JSON.
pub fn prop(s: Option<&Stored>) -> String {
    to_text(s.map(|s| s.attributes.as_slice()).unwrap_or_default())
}

/// Nextcloud's refusal of a download or copy below a view-only share.
pub fn refusal() -> Response {
    const MESSAGE: &str = "Access to this shared resource has been denied because its download permission is disabled.";
    let body = format!(
        "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<d:error xmlns:d=\"DAV:\" \
         xmlns:s=\"http://sabredav.org/ns\" xmlns:o=\"http://owncloud.org/ns\">\n  \
         <s:exception>OCA\\DAV\\Connector\\Sabre\\Exception\\Forbidden</s:exception>\n  \
         <s:message>{MESSAGE}</s:message>\n  <o:retry xmlns:o=\"o:\">false</o:retry>\n  \
         <o:reason xmlns:o=\"o:\">{MESSAGE}</o:reason>\n</d:error>\n"
    );
    Response::builder()
        .status(StatusCode::FORBIDDEN)
        .header("content-type", "application/xml; charset=utf-8")
        .body(Body::from(body))
        .unwrap_or_default()
}

/// Whether a request below a share with `stored` attributes is refused:
/// every `COPY`, and a `GET` when viewing without download is off.
pub async fn refuses(state: &AppState, method: &str, stored: Option<&Stored>) -> bool {
    if !stored.is_some_and(|s| forbids_download(&s.attributes)) {
        return false;
    }
    match method {
        "COPY" => true,
        "GET" => {
            super::app_config::value_or(
                state,
                "core",
                "shareapi_allow_view_without_download",
                "yes",
            )
            .await
                == "no"
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const OFF: &str = r#"[{"scope":"permissions","key":"download","value":false}]"#;

    #[test]
    fn parse_keeps_own_entries_and_refuses_garbage() {
        assert_eq!(parse(None), Ok(None));
        assert_eq!(parse(Some(&"[]".into())), Ok(Some(vec![])));
        let got = parse(Some(&OFF.into())).unwrap().unwrap();
        assert!(forbids_download(&got));
        let mixed = r#"[{"scope":"fileRequest","key":"enabled","value":true},
                        {"scope":"permissions","key":"download","value":true}]"#;
        let got = parse(Some(&mixed.into())).unwrap().unwrap();
        assert_eq!(got.len(), 1);
        assert!(!forbids_download(&got));
        assert_eq!(parse(Some(&"nope".into())), Err(INVALID));
        assert_eq!(parse(Some(&r#"[{"key":"x"}]"#.into())), Err(INVALID));
    }

    /// A reshare of something view-only stays view-only, whatever was
    /// asked (Behat "download restrictions can not be dropped").
    #[test]
    fn inherited_restriction_cannot_be_dropped() {
        let asked = vec![json!({"scope":"permissions","key":"download","value":true})];
        let s = settle(Some(asked), true).unwrap();
        assert!(forbids_download(&s.attributes) && s.hide_download);
        assert_eq!(s.attributes.len(), 1);
        assert_eq!(settle(None, false), None);
        let s = settle(Some(vec![]), false).unwrap();
        assert!(s.attributes.is_empty() && !s.hide_download);
    }

    #[test]
    fn mark_merges_into_what_the_answer_carries() {
        let mut v = json!({"attributes": r#"[{"scope":"shareWith","key":"emails","value":["a@x"]}]"#,
                           "hide_download": 0});
        let s = Stored {
            attributes: serde_json::from_str(OFF).unwrap(),
            hide_download: true,
        };
        mark(&mut v, &s);
        assert!(
            v["attributes"]
                .as_str()
                .unwrap()
                .ends_with(OFF.trim_start_matches('['))
        );
        let list: Vec<Value> = serde_json::from_str(v["attributes"].as_str().unwrap()).unwrap();
        assert_eq!(list.len(), 2);
        assert_eq!(v["hide_download"], 1);
        let mut empty = json!({"attributes": null});
        mark(&mut empty, &Stored::default());
        assert_eq!(empty["attributes"], "[]");
    }
}
