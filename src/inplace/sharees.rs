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
//! * addresses from the caller's own address books, by name or address,
//!   as shares by mail;
//! * `shareType[]` narrows, a missing `itemType` is 400.
//!
//! Only internal, active accounts are offered, the same people upstream's
//! own share picker offers (`USER_SEARCH_PREDICATE` without externals).

use std::sync::Arc;

use axum::extract::State;
use axum::http::{StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use serde_json::{Value, json};
use uuid::Uuid;

use super::federation::outgoing;
use super::language::Language;
use super::share_mail;
use super::shares::{ocs, ocs_error};
use crate::application::ports::scope_ports::{Access, Condition, Op, Scope};
use crate::application::services::scope_table::{PolicyRegistry, Site};
use crate::common::di::AppState;
use crate::interfaces::nextcloud::basic_auth_middleware::basic_auth_middleware;

/// v2 is upstream's route (seam in `interfaces/nextcloud/routes.rs`); v1,
/// which scripts and Nextcloud's own suites use, is served here.
const V1: &str = "/ocs/v1.php/apps/files_sharing/api/v1/sharees";

pub fn routes(state: Arc<AppState>) -> axum::Router<Arc<AppState>> {
    axum::Router::new()
        .route(V1, axum::routing::get(search))
        .route_layer(axum::middleware::from_fn_with_state(
            state.clone(),
            crate::interfaces::middleware::policy::policy_gate_layer,
        ))
        .layer(axum::middleware::from_fn_with_state(
            state,
            basic_auth_middleware,
        ))
}

/// The same area as upstream declares for v2.
pub fn declare_policies(reg: &mut PolicyRegistry) {
    reg.declare(
        Site::Exact(Op::Rest("GET", V1)),
        vec![Condition::scope(Scope::Sharing, Access::ReadOnly)],
    );
}

pub fn non_spec_ops() -> Vec<Op> {
    vec![Op::Rest("GET", V1)]
}
use crate::interfaces::middleware::auth::AuthUser;

const USER: i64 = 0;
const GROUP: i64 = 1;
/// Entries of each kind in `complete`, when the client names no limit.
const COMPLETE_LIMIT: i64 = 10;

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
                "shareType" | "shareType[]" | "shareTypes" | "shareTypes[]" => {
                    q.share_types.extend(v.parse::<i64>().ok())
                }
                "perPage" | "limit" => q.per_page = v.parse().unwrap_or(200).clamp(1, 200),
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
    /// What tells two people of the same name apart.
    fn unique(&self) -> &str {
        if self.email.is_empty() {
            &self.uid
        } else {
            &self.email
        }
    }

    fn entry(&self) -> Value {
        json!({
            "label": self.display,
            "subline": "",
            "icon": "icon-user",
            "value": { "shareType": USER, "shareWith": self.uid },
            "shareWithDisplayNameUnique":
                self.unique(),
            "status": [],
        })
    }
}

fn group_entry(name: &str) -> Value {
    json!({ "label": name, "value": { "shareType": GROUP, "shareWith": name } })
}

/// An address from one of the caller's address books. A contact that is
/// found is offered with all of its addresses.
#[derive(Debug, Clone, sqlx::FromRow)]
struct Contact {
    uid: String,
    name: String,
    email: String,
}

impl Contact {
    fn entry(&self) -> Value {
        let label = if self.name.is_empty() {
            self.email.clone()
        } else {
            format!("{} ({})", self.name, self.email)
        };
        json!({
            "label": label,
            "uuid": self.uid,
            "name": self.name,
            "type": "",
            "value": { "shareType": share_mail::SHARE_TYPE_MAIL, "shareWith": self.email },
        })
    }
}

async fn contacts(state: &AppState, owner: Uuid, search: &str, limit: i64) -> Vec<Contact> {
    let Some(pool) = state.db_pool.as_deref() else {
        return Vec::new();
    };
    sqlx::query_as::<_, Contact>(
        "SELECT c.uid, coalesce(c.full_name, '') AS name, e.value->>'email' AS email
           FROM carddav.contacts c
           JOIN carddav.address_books b ON b.id = c.address_book_id
           CROSS JOIN LATERAL jsonb_array_elements(c.email) WITH ORDINALITY AS e(value, nth)
          WHERE b.owner_id = $1 AND coalesce(e.value->>'email', '') <> ''
            AND (c.full_name ILIKE $2 OR EXISTS (
                SELECT 1 FROM jsonb_array_elements(c.email) a WHERE a.value->>'email' ILIKE $2))
          ORDER BY lower(coalesce(c.full_name, '')), c.uid, e.nth
          LIMIT $3",
    )
    .bind(owner)
    .bind(like_pattern(search))
    .bind(limit)
    .fetch_all(pool)
    .await
    .unwrap_or_else(|e| {
        tracing::warn!(target: "oxicloud::inplace", error = %e, "contact search failed");
        Vec::new()
    })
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

/// Accounts for the calendar programs' search: uid, name and address.
pub(super) async fn accounts(
    state: &AppState,
    search: &str,
    limit: usize,
) -> Vec<(String, String, String)> {
    people(state, search, limit as i64)
        .await
        .into_iter()
        .map(|p| (p.uid, p.display, p.email))
        .collect()
}

pub(super) async fn group_names(state: &AppState, search: &str, limit: usize) -> Vec<String> {
    groups(state, search, limit as u32).await
}

/// The answer, split into exact and partial matches as Nextcloud does.
/// People and groups the share sheet offers for `search`, exact matches
/// apart, under Nextcloud's sharing settings (`share_rules`): nobody when
/// the caller may not share; partial matches only while enumeration is on
/// (only people sharing a group when so restricted); exact matches by the
/// full-match switches; only group members and the caller's own groups
/// when sharing is limited to them. Never the caller.
#[derive(Default)]
struct Found {
    exact: Vec<Person>,
    wide: Vec<Person>,
    exact_groups: Vec<String>,
    groups: Vec<String>,
}

async fn find(
    state: &AppState,
    caller: Uuid,
    search: &str,
    limit: i64,
    users: bool,
    groups: bool,
) -> Found {
    let mut found = Found {
        exact: Vec::new(),
        wide: Vec::new(),
        exact_groups: Vec::new(),
        groups: Vec::new(),
    };
    if super::share_rules::sharing_disabled(state, caller).await {
        return found;
    }
    let rules = super::share_rules::Enumeration::load(state).await;
    let candidates = if users {
        // One more than a page: the caller is dropped afterwards.
        people(state, search, limit + 1).await
    } else {
        Vec::new()
    };
    let group_names = if groups && rules.group_sharing {
        self::groups(state, search, limit as u32).await
    } else {
        Vec::new()
    };
    let needs_groups = rules.group_only || rules.to_group;
    let memberships = match (needs_groups, state.db_pool.as_deref()) {
        (true, Some(pool)) => {
            let mut ids: Vec<Uuid> = candidates.iter().map(|p| p.id).collect();
            ids.push(caller);
            match super::share_rules::groups_of(pool, &ids).await {
                Ok(m) => m,
                // Without the groups, nobody is offered rather than everybody.
                Err(e) => {
                    tracing::warn!(target: "oxicloud::inplace", error = %e, "sharee groups failed");
                    return found;
                }
            }
        }
        _ => Default::default(),
    };
    let none = Default::default();
    let mine = memberships.get(&caller).unwrap_or(&none);
    let allowed: std::collections::HashSet<&String> = mine
        .iter()
        .filter(|g| !rules.group_only_except.contains(*g))
        .collect();
    let shares_group = |id: &Uuid, with: &std::collections::HashSet<&String>| {
        memberships
            .get(id)
            .is_some_and(|gs| gs.iter().any(|g| with.contains(g)))
    };
    let lower = search.to_lowercase();
    for p in candidates {
        if p.id == caller || (rules.group_only && !shares_group(&p.id, &allowed)) {
            continue;
        }
        let exact = rules.full_match
            && !search.is_empty()
            && ((rules.full_match_display && rules.display_matches(&p.display, search))
                || (rules.full_match_uid && p.uid.to_lowercase() == lower)
                || (rules.full_match_email && p.email.to_lowercase() == lower));
        let wide = rules.enumerate
            && if rules.to_group || rules.to_phone {
                rules.to_group && shares_group(&p.id, &allowed)
            } else {
                true
            };
        if exact {
            found.exact.push(p);
        } else if wide {
            found.wide.push(p);
        }
    }
    let own_only = rules.group_only || rules.to_group;
    for g in group_names {
        if own_only
            && !(mine.contains(&g) && !(rules.group_only && rules.group_only_except.contains(&g)))
        {
            continue;
        }
        if g.to_lowercase() == lower {
            found.exact_groups.push(g);
        } else {
            found.groups.push(g);
        }
    }
    found
}

fn answer(q: &Query, found: &Found, contacts: &[Contact]) -> Value {
    let exact_users: Vec<Value> = found.exact.iter().map(Person::entry).collect();
    let users: Vec<Value> = found.wide.iter().map(Person::entry).collect();
    let exact_groups: Vec<Value> = found.exact_groups.iter().map(|g| group_entry(g)).collect();
    let partial_groups: Vec<Value> = found.groups.iter().map(|g| group_entry(g)).collect();
    let (mut exact_emails, mut emails) = (Vec::new(), Vec::new());
    if q.wants(share_mail::SHARE_TYPE_MAIL) {
        for c in contacts {
            if c.email.eq_ignore_ascii_case(&q.search) {
                exact_emails.push(c.entry());
            } else {
                emails.push(c.entry());
            }
        }
        if share_mail::valid(&q.search) && exact_users.is_empty() && exact_emails.is_empty() {
            exact_emails.push(mail_entry(&q.search));
        }
    }
    // A typed cloud id is a share with another server, as on the
    // reference (listed even while sharing with other servers is off).
    let exact_remotes: Vec<Value> = if q.wants(outgoing::SHARE_TYPE_REMOTE) {
        outgoing::sharee(&q.search).into_iter().collect()
    } else {
        Vec::new()
    };
    json!({
        "exact": {
            "users": exact_users,
            "groups": exact_groups,
            "remotes": exact_remotes,
            "remote_groups": [],
            "emails": exact_emails,
            "circles": [],
            "rooms": [],
        },
        "users": users,
        "groups": partial_groups,
        "remotes": [],
        "remote_groups": [],
        "emails": emails,
        "lookup": [],
        "circles": [],
        "rooms": [],
        "lookupEnabled": false,
    })
}

/// `GET /ocs/v{1,2}.php/core/autocomplete/get`: people (and groups or
/// addresses, when asked for) in one list, for mentions and pickers.
pub async fn complete(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    Language(language): Language,
    uri: Uri,
) -> Response {
    let mut q = Query::parse(&uri);
    let named = |key: &str| {
        url::form_urlencoded::parse(uri.query().unwrap_or("").as_bytes()).any(|(k, _)| k == key)
    };
    if !named("search") {
        return StatusCode::BAD_REQUEST.into_response();
    }
    if q.share_types.is_empty() {
        q.share_types.push(USER);
    }
    let limit = if named("limit") {
        q.per_page
    } else {
        COMPLETE_LIMIT
    };
    let mut out = Vec::new();
    let all = find(
        &state,
        user.id,
        &q.search,
        limit,
        q.wants(USER),
        q.wants(GROUP),
    )
    .await;
    if q.wants(USER) {
        let mut found: Vec<&Person> = all.exact.iter().chain(&all.wide).collect();
        found.truncate(limit as usize);
        let ids: Vec<Uuid> = found.iter().map(|p| p.id).collect();
        let statuses = match state.db_pool.as_deref() {
            Some(pool) => super::user_status::beside(pool, &ids, language).await,
            None => Default::default(),
        };
        out.extend(found.iter().map(|p| {
            json!({
                "id": p.uid,
                "label": p.display,
                "icon": "icon-user",
                "source": "users",
                "status": statuses.get(&p.id).cloned().unwrap_or_else(|| "".into()),
                "subline": "",
                "shareWithDisplayNameUnique": p.unique(),
            })
        }));
    }
    if q.wants(GROUP) {
        out.extend(all.exact_groups.iter().chain(&all.groups).map(|g| {
            json!({
                "id": g,
                "label": g,
                "icon": "",
                "source": "groups",
                "status": "",
                "subline": "",
                "shareWithDisplayNameUnique": "",
            })
        }));
    }
    if q.wants(share_mail::SHARE_TYPE_MAIL) {
        let same = |email: &str| email.eq_ignore_ascii_case(&q.search);
        let typed = share_mail::valid(&q.search);
        // The address of an account is shared with as that account.
        let account = typed
            && people(&state, &q.search, limit)
                .await
                .iter()
                .any(|p| same(&p.email));
        if !account {
            let mut found = contacts(&state, user.id, &q.search, limit).await;
            // The address that was typed comes first.
            found.sort_by_key(|c| !same(&c.email));
            let entry = |email: &str, label: &Value| {
                json!({
                    "id": email,
                    "label": label,
                    "icon": "",
                    "source": "emails",
                    "status": "",
                    "subline": "",
                    "shareWithDisplayNameUnique": "",
                })
            };
            if typed && !found.first().is_some_and(|c| same(&c.email)) {
                out.push(entry(&q.search, &json!(q.search)));
            }
            out.extend(found.iter().map(|c| entry(&c.email, &c.entry()["label"])));
        }
    }
    ocs(&uri, StatusCode::OK, "", Value::Array(out))
}

/// `GET /ocs/v2.php/apps/files_sharing/api/v1/sharees`.
pub async fn search(State(state): State<Arc<AppState>>, user: AuthUser, uri: Uri) -> Response {
    let q = Query::parse(&uri);
    if q.item_type.is_none() {
        return ocs_error(&uri, StatusCode::BAD_REQUEST, "Missing itemType");
    }
    let found = find(
        &state,
        user.id,
        &q.search,
        q.per_page,
        q.wants(USER),
        q.wants(GROUP),
    )
    .await;
    let contacts = if q.wants(share_mail::SHARE_TYPE_MAIL)
        && !super::share_rules::sharing_disabled(&state, user.id).await
    {
        contacts(&state, user.id, &q.search, q.per_page).await
    } else {
        Vec::new()
    };
    ocs(&uri, StatusCode::OK, "", answer(&q, &found, &contacts))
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
        let q = Query {
            search: "alice".into(),
            item_type: Some("file".into()),
            share_types: vec![],
            per_page: 200,
        };
        let found = Found {
            exact: vec![alice],
            wide: vec![admin],
            exact_groups: vec![],
            groups: vec!["admins".into()],
        };
        let v = answer(&q, &found, &[]);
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
    }

    #[test]
    fn a_typed_cloud_id_is_a_remote() {
        let q = Query::parse(&"/x?search=bob@peer.example&shareType[]=6".parse().unwrap());
        let v = answer(&q, &Found::default(), &[]);
        assert_eq!(v["exact"]["remotes"][0]["value"]["shareType"], 6);
        assert_eq!(v["exact"]["remotes"][0]["label"], "bob (peer.example)");
        let q = Query::parse(&"/x?search=bob@peer.example&shareType[]=0".parse().unwrap());
        let v = answer(&q, &Found::default(), &[]);
        assert!(v["exact"]["remotes"].as_array().unwrap().is_empty());
    }

    #[test]
    fn a_typed_address_is_a_share_by_mail() {
        let q = Query {
            search: "carol@example.com".into(),
            item_type: Some("file".into()),
            share_types: vec![],
            per_page: 200,
        };
        let v = answer(&q, &Found::default(), &[]);
        assert_eq!(
            v["exact"]["emails"][0]["value"],
            json!({"shareType": 4, "shareWith": "carol@example.com"})
        );
        let q = Query {
            share_types: vec![0],
            ..q
        };
        assert!(
            answer(&q, &Found::default(), &[])["exact"]["emails"]
                .as_array()
                .unwrap()
                .is_empty()
        );
    }

    /// Addresses from the caller's address books, as the reference lists
    /// them: "Name (address)", exact when the whole address was typed.
    #[test]
    fn contacts_are_shares_by_mail() {
        let leon = Contact {
            uid: "c1".into(),
            name: "Leon Green".into(),
            email: "leon@example.com".into(),
        };
        let q = |search: &str| Query {
            search: search.into(),
            item_type: Some("file".into()),
            share_types: vec![],
            per_page: 200,
        };
        let v = answer(&q("leon"), &Found::default(), std::slice::from_ref(&leon));
        assert_eq!(v["emails"][0]["label"], "Leon Green (leon@example.com)");
        assert_eq!(v["emails"][0]["uuid"], "c1");
        assert_eq!(
            v["emails"][0]["value"],
            json!({"shareType": 4, "shareWith": "leon@example.com"})
        );
        let v = answer(&q("leon@example.com"), &Found::default(), &[leon]);
        assert_eq!(v["exact"]["emails"].as_array().unwrap().len(), 1);
        assert_eq!(v["exact"]["emails"][0]["name"], "Leon Green");
        assert!(v["emails"].as_array().unwrap().is_empty());
    }

    #[test]
    fn like_patterns_are_literal() {
        assert_eq!(like_pattern("a_b%c"), "%a\\_b\\%c%");
    }
}
