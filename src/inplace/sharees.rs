//! The share sheet's recipient search, `GET …/files_sharing/api/v1/sharees`.
//!
//! Every app's share sheet asks it while a name is typed. Upstream answers
//! with lowercase usernames only, so the apps offered `alice` where
//! Nextcloud offered "Alice Uppercase" and shared with an id the share API
//! then could not find as typed, and offered no groups or addresses at
//! all. Here, as measured on the reference (decision
//! `inplace/docs/decisions/nc-sharees.md`):
//!
//! * users by uid, display name or address, with the Nextcloud uid as
//!   `shareWith`; the caller never; an exact match under `exact`;
//! * groups by name (Nextcloud's group id);
//! * a typed address as a share by mail, under `exact.emails`;
//! * `shareType[]` narrows, a missing `itemType` is 400.
//!
//! Only internal, active accounts are offered, the same people upstream's
//! own share picker offers (`USER_SEARCH_PREDICATE` without externals).

use std::sync::Arc;

use axum::extract::State;
use axum::http::{StatusCode, Uri};
use axum::response::Response;
use serde_json::{Value, json};
use uuid::Uuid;

use super::share_mail;
use super::shares::{ocs, ocs_error};
use crate::common::di::AppState;
use crate::interfaces::middleware::auth::AuthUser;

const USER: i64 = 0;
const GROUP: i64 = 1;

/// What the request asks for.
#[derive(Debug, PartialEq)]
struct Query {
    search: String,
    item_type: Option<String>,
    /// Empty: every type.
    share_types: Vec<i64>,
    per_page: i64,
}

impl Query {
    fn parse(uri: &Uri) -> Self {
        let mut q = Query {
            search: String::new(),
            item_type: None,
            share_types: Vec::new(),
            per_page: 200,
        };
        for (k, v) in url::form_urlencoded::parse(uri.query().unwrap_or("").as_bytes()) {
            match k.as_ref() {
                "search" => q.search = v.trim().to_string(),
                "itemType" if !v.is_empty() => q.item_type = Some(v.into_owned()),
                "shareType" | "shareType[]" => q.share_types.extend(v.parse::<i64>().ok()),
                "perPage" => q.per_page = v.parse().unwrap_or(200).clamp(1, 200),
                _ => {}
            }
        }
        q
    }

    fn wants(&self, kind: i64) -> bool {
        self.share_types.is_empty() || self.share_types.contains(&kind)
    }
}

/// A person who could receive a share.
#[derive(Debug, Clone)]
struct Person {
    id: Uuid,
    uid: String,
    display: String,
    email: String,
}

impl Person {
    fn exact(&self, search: &str) -> bool {
        [&self.uid, &self.display, &self.email]
            .iter()
            .any(|v| v.eq_ignore_ascii_case(search))
    }

    fn entry(&self) -> Value {
        json!({
            "label": self.display,
            "subline": "",
            "icon": "icon-user",
            "value": { "shareType": USER, "shareWith": self.uid },
            "shareWithDisplayNameUnique":
                if self.email.is_empty() { &self.uid } else { &self.email },
            "status": [],
        })
    }
}

fn group_entry(name: &str) -> Value {
    json!({ "label": name, "value": { "shareType": GROUP, "shareWith": name } })
}

fn mail_entry(email: &str) -> Value {
    json!({
        "label": email,
        "uuid": email,
        "value": { "shareType": share_mail::SHARE_TYPE_MAIL, "shareWith": email },
    })
}

/// `%`, `_` and `\` literal in an ILIKE pattern.
fn like_pattern(search: &str) -> String {
    let mut out = String::from("%");
    for c in search.chars() {
        if matches!(c, '%' | '_' | '\\') {
            out.push('\\');
        }
        out.push(c);
    }
    out.push('%');
    out
}

/// id, username, Nextcloud uid, display name, address.
type PersonRow = (Uuid, String, Option<String>, Option<String>, String);

async fn people(state: &AppState, search: &str, limit: i64) -> Vec<Person> {
    let Some(pool) = state.db_pool.as_deref() else {
        return Vec::new();
    };
    let rows: Result<Vec<PersonRow>, sqlx::Error> = sqlx::query_as(
        "SELECT u.id, coalesce(u.username, ''), n.nc_uid, p.display_name, u.email
               FROM auth.users u
               LEFT JOIN inplace.nc_uids n ON n.user_id = u.id
               LEFT JOIN inplace.nc_profiles p ON p.user_id = u.id
              WHERE u.active AND u.is_external = FALSE AND u.username IS NOT NULL
                AND (u.username ILIKE $1 OR u.email ILIKE $1 OR n.nc_uid ILIKE $1
                     OR p.display_name ILIKE $1
                     OR coalesce(u.given_name, '') ILIKE $1
                     OR coalesce(u.family_name, '') ILIKE $1
                     OR trim(coalesce(u.given_name, '') || ' ' || coalesce(u.family_name, ''))
                        ILIKE $1)
              ORDER BY lower(coalesce(p.display_name, n.nc_uid, u.username))
              LIMIT $2",
    )
    .bind(like_pattern(search))
    .bind(limit)
    .fetch_all(pool)
    .await;
    let rows = match rows {
        Ok(r) => r,
        Err(e) => {
            tracing::warn!(target: "oxicloud::inplace", error = %e, "sharee search failed");
            return Vec::new();
        }
    };
    let mut out = Vec::with_capacity(rows.len());
    for (id, username, nc_uid, display, email) in rows {
        let uid = nc_uid.unwrap_or(username);
        let display = match display {
            Some(d) => d,
            None => super::nc_profile::display_name(Some(pool), id, &uid)
                .await
                .to_string(),
        };
        out.push(Person {
            id,
            uid,
            display,
            email,
        });
    }
    out
}

async fn groups(state: &AppState, search: &str, limit: u32) -> Vec<String> {
    let Some(svc) = state.subject_group_service.as_ref() else {
        return Vec::new();
    };
    svc.search_for_share(search, limit)
        .await
        .map(|gs| gs.into_iter().map(|g| g.name.to_string()).collect())
        .unwrap_or_default()
}

/// The answer, split into exact and partial matches as Nextcloud does.
fn answer(q: &Query, caller: Uuid, people: &[Person], groups: &[String]) -> Value {
    let (mut exact_users, mut users) = (Vec::new(), Vec::new());
    if q.wants(USER) {
        for p in people.iter().filter(|p| p.id != caller) {
            if p.exact(&q.search) {
                exact_users.push(p.entry());
            } else {
                users.push(p.entry());
            }
        }
    }
    let (mut exact_groups, mut partial_groups) = (Vec::new(), Vec::new());
    if q.wants(GROUP) {
        for g in groups {
            if g.eq_ignore_ascii_case(&q.search) {
                exact_groups.push(group_entry(g));
            } else {
                partial_groups.push(group_entry(g));
            }
        }
    }
    let mut exact_emails = Vec::new();
    if q.wants(share_mail::SHARE_TYPE_MAIL)
        && share_mail::valid(&q.search)
        && exact_users.is_empty()
    {
        exact_emails.push(mail_entry(&q.search));
    }
    json!({
        "exact": {
            "users": exact_users,
            "groups": exact_groups,
            "remotes": [],
            "remote_groups": [],
            "emails": exact_emails,
            "circles": [],
            "rooms": [],
        },
        "users": users,
        "groups": partial_groups,
        "remotes": [],
        "remote_groups": [],
        "emails": [],
        "lookup": [],
        "circles": [],
        "rooms": [],
        "lookupEnabled": false,
    })
}

/// `GET /ocs/v2.php/apps/files_sharing/api/v1/sharees`.
pub async fn search(State(state): State<Arc<AppState>>, user: AuthUser, uri: Uri) -> Response {
    let q = Query::parse(&uri);
    if q.item_type.is_none() {
        return ocs_error(&uri, StatusCode::BAD_REQUEST, "Missing itemType");
    }
    let people = if q.wants(USER) {
        // One more than a page: the caller is dropped afterwards.
        people(&state, &q.search, q.per_page + 1).await
    } else {
        Vec::new()
    };
    let groups = if q.wants(GROUP) {
        groups(&state, &q.search, q.per_page as u32).await
    } else {
        Vec::new()
    };
    ocs(
        &uri,
        StatusCode::OK,
        "",
        answer(&q, user.id, &people, &groups),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn person(uid: &str, display: &str, email: &str) -> Person {
        Person {
            id: Uuid::new_v4(),
            uid: uid.into(),
            display: display.into(),
            email: email.into(),
        }
    }

    #[test]
    fn query_with_repeated_share_types() {
        let uri: Uri = "/x?search=%20al%20&itemType=file&shareType[]=0&shareType[]=4&perPage=999"
            .parse()
            .unwrap();
        let q = Query::parse(&uri);
        assert_eq!(q.search, "al");
        assert_eq!(q.item_type.as_deref(), Some("file"));
        assert_eq!(q.share_types, vec![0, 4]);
        assert_eq!(q.per_page, 200);
        assert!(q.wants(0) && !q.wants(1));
        assert!(
            Query::parse(&"/x?search=a".parse().unwrap())
                .item_type
                .is_none()
        );
    }

    /// Upstream offered lowercase usernames; the apps then shared with an
    /// id the share API resolved differently from what the reference shows.
    #[test]
    fn nextcloud_uids_and_exact_matches() {
        let alice = person("Alice", "Alice Uppercase", "alice@example.com");
        let admin = person("admin", "admin", "admin@example.com");
        let me = person("bob", "bob", "bob@example.com");
        let q = Query {
            search: "alice".into(),
            item_type: Some("file".into()),
            share_types: vec![],
            per_page: 200,
        };
        let v = answer(&q, me.id, &[alice, admin, me.clone()], &["admins".into()]);
        assert_eq!(v["exact"]["users"][0]["value"]["shareWith"], "Alice");
        assert_eq!(v["exact"]["users"][0]["label"], "Alice Uppercase");
        assert_eq!(
            v["exact"]["users"][0]["shareWithDisplayNameUnique"],
            "alice@example.com"
        );
        assert_eq!(v["users"][0]["value"]["shareWith"], "admin");
        assert_eq!(
            v["groups"][0]["value"],
            json!({"shareType": 1, "shareWith": "admins"})
        );
        assert!(v["exact"]["emails"].as_array().unwrap().is_empty());
        let all = v.to_string();
        assert!(
            !all.contains("\"bob\""),
            "the caller is never offered: {all}"
        );
    }

    #[test]
    fn a_typed_address_is_a_share_by_mail() {
        let q = Query {
            search: "carol@example.com".into(),
            item_type: Some("file".into()),
            share_types: vec![],
            per_page: 200,
        };
        let v = answer(&q, Uuid::new_v4(), &[], &[]);
        assert_eq!(
            v["exact"]["emails"][0]["value"],
            json!({"shareType": 4, "shareWith": "carol@example.com"})
        );
        let q = Query {
            share_types: vec![0],
            ..q
        };
        assert!(
            answer(&q, Uuid::new_v4(), &[], &[])["exact"]["emails"]
                .as_array()
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn like_patterns_are_literal() {
        assert_eq!(like_pattern("a_b%c"), "%a\\_b\\%c%");
    }
}
