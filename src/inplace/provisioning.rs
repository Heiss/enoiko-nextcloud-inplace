//! Nextcloud's provisioning API: `/ocs/v{1,2}.php/cloud/users…` and
//! `/ocs/v{1,2}.php/cloud/groups…`.
//!
//! Administrators script user management against it (create, disable,
//! delete, group membership, quota), and Nextcloud's own test suites set
//! up their accounts through it. Upstream answers only `GET
//! cloud/users/{userid}`; the rest is here, over upstream's services, so
//! every refusal those services make (rank, self, owner) still holds.
//! Measured on the 35.0.4 reference (decision
//! `inplace/docs/decisions/nc-provisioning.md`):
//!
//! * Administrators only, as Nextcloud's admins (sub-admins do not exist
//!   here). Anyone else is refused with 403 "Logged in account must be at
//!   least a sub admin" (v1: HTTP 200, statuscode 403). The role and the
//!   area are declared on the operations; the gate's refusal is rewritten
//!   into Nextcloud's envelope by [`ocs_refusal`].
//! * An administrator's app password reads (the `sharing` area, like
//!   upstream's `cloud/users/{userid}`) but does not change anything: the
//!   changes need the `admin` area, which no app password carries, and
//!   are refused with Nextcloud's own 403 "Password confirmation is
//!   required" for that case.
//! * Failures carry Nextcloud's statuscodes (101 invalid, 102 exists,
//!   103 unknown user, 104 unknown group at create, 105 removing yourself
//!   from `admin`, 107 password refused, 113 unknown key, 998 not found);
//!   v2 answers HTTP 400 for them and 404 for 998.
//! * The group `admin` is the administrator role, as the importer reads
//!   it: listed among the groups, its members are the administrators, and
//!   adding to or removing from it changes the role.
//! * `cloud/users/{userid}/groups` is open to the account itself; another
//!   account's groups are 998 to a non-administrator (Nextcloud hides
//!   whether the account exists).

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use axum::{
    Router,
    body::Bytes,
    extract::{Path, Request, State},
    http::{HeaderMap, Method, StatusCode, Uri},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, put},
};
use serde_json::{Map, Value, json};
use sqlx::PgPool;
use uuid::Uuid;

use super::app_config;
use super::shares::params;
use crate::application::dtos::settings_dto::AdminCreateUserDto;
use crate::application::dtos::user_dto::UserRoleDto;
use crate::application::ports::scope_ports::{Access, Condition, MinRole, Op, Scope};
use crate::application::services::scope_table::{PolicyRegistry, Site};
use crate::common::di::AppState;
use crate::domain::entities::subject_group::{GroupMember, INTERNAL_GROUP_ID};
use crate::domain::entities::user::UserRole;
use crate::domain::errors::{DomainError, ErrorKind};
use crate::interfaces::middleware::auth::AuthUser;
use crate::interfaces::nextcloud::basic_auth_middleware::basic_auth_middleware;
use crate::interfaces::nextcloud::ocs_handler;

const USERS_V1: &str = "/ocs/v1.php/cloud/users";
const USERS_V2: &str = "/ocs/v2.php/cloud/users";
const DETAILS_V1: &str = "/ocs/v1.php/cloud/users/details";
const DETAILS_V2: &str = "/ocs/v2.php/cloud/users/details";
const USER_V1: &str = "/ocs/v1.php/cloud/users/{userid}";
const USER_V2: &str = "/ocs/v2.php/cloud/users/{userid}";
const USER_MAILS_V1: &str = "/ocs/v1.php/cloud/users/{userid}/additional_mail";
const USER_MAILS_V2: &str = "/ocs/v2.php/cloud/users/{userid}/additional_mail";
const ENABLE_V1: &str = "/ocs/v1.php/cloud/users/{userid}/enable";
const ENABLE_V2: &str = "/ocs/v2.php/cloud/users/{userid}/enable";
const DISABLE_V1: &str = "/ocs/v1.php/cloud/users/{userid}/disable";
const DISABLE_V2: &str = "/ocs/v2.php/cloud/users/{userid}/disable";
const USER_GROUPS_V1: &str = "/ocs/v1.php/cloud/users/{userid}/groups";
const USER_GROUPS_V2: &str = "/ocs/v2.php/cloud/users/{userid}/groups";
const GROUPS_V1: &str = "/ocs/v1.php/cloud/groups";
const GROUPS_V2: &str = "/ocs/v2.php/cloud/groups";
const GROUP_V1: &str = "/ocs/v1.php/cloud/groups/{groupid}";
const GROUP_V2: &str = "/ocs/v2.php/cloud/groups/{groupid}";
const GROUP_USERS_V1: &str = "/ocs/v1.php/cloud/groups/{groupid}/users";
const GROUP_USERS_V2: &str = "/ocs/v2.php/cloud/groups/{groupid}/users";
const GROUP_DETAILS_V1: &str = "/ocs/v1.php/cloud/groups/details";
const GROUP_DETAILS_V2: &str = "/ocs/v2.php/cloud/groups/details";
const MEMBER_DETAILS_V1: &str = "/ocs/v1.php/cloud/groups/{groupid}/users/details";
const MEMBER_DETAILS_V2: &str = "/ocs/v2.php/cloud/groups/{groupid}/users/details";
const APPS_V1: &str = "/ocs/v1.php/cloud/apps";
const APP_V1: &str = "/ocs/v1.php/cloud/apps/{app}";
const OWN_APPS_V1: &str = "/ocs/v1.php/cloud/user/apps";
const USER_SUBADMINS_V1: &str = "/ocs/v1.php/cloud/users/{userid}/subadmins";
const GROUP_SUBADMINS_V1: &str = "/ocs/v1.php/cloud/groups/{groupid}/subadmins";
const APPS_V2: &str = "/ocs/v2.php/cloud/apps";
const APP_V2: &str = "/ocs/v2.php/cloud/apps/{app}";
const OWN_APPS_V2: &str = "/ocs/v2.php/cloud/user/apps";
const USER_SUBADMINS_V2: &str = "/ocs/v2.php/cloud/users/{userid}/subadmins";
const GROUP_SUBADMINS_V2: &str = "/ocs/v2.php/cloud/groups/{groupid}/subadmins";
const CONFIG_V1: &str = "/ocs/v1.php/apps/provisioning_api/api/v1/config/apps";
const CONFIG_V2: &str = "/ocs/v2.php/apps/provisioning_api/api/v1/config/apps";
const CONFIG_APP_V1: &str = "/ocs/v1.php/apps/provisioning_api/api/v1/config/apps/{app}";
const CONFIG_APP_V2: &str = "/ocs/v2.php/apps/provisioning_api/api/v1/config/apps/{app}";
const CONFIG_KEY_V1: &str = "/ocs/v1.php/apps/provisioning_api/api/v1/config/apps/{app}/{key}";
const CONFIG_KEY_V2: &str = "/ocs/v2.php/apps/provisioning_api/api/v1/config/apps/{app}/{key}";

/// Who may call an operation.
#[derive(Clone, Copy)]
enum Who {
    /// Administrators, with a credential that may read the control surface.
    AdminRead,
    /// Administrators, with a credential that may change it.
    AdminWrite,
    /// Any account: the answer depends on whose groups are asked for.
    Roster,
}

const POLICIES: [(&str, &str, Who); 56] = [
    ("PUT", USER_MAILS_V1, Who::AdminWrite),
    ("PUT", USER_MAILS_V2, Who::AdminWrite),
    ("GET", USERS_V1, Who::AdminRead),
    ("GET", USERS_V2, Who::AdminRead),
    ("POST", USERS_V1, Who::AdminWrite),
    ("POST", USERS_V2, Who::AdminWrite),
    ("GET", DETAILS_V1, Who::AdminRead),
    ("GET", DETAILS_V2, Who::AdminRead),
    ("PUT", USER_V1, Who::AdminWrite),
    ("PUT", USER_V2, Who::AdminWrite),
    ("DELETE", USER_V1, Who::AdminWrite),
    ("DELETE", USER_V2, Who::AdminWrite),
    ("PUT", ENABLE_V1, Who::AdminWrite),
    ("PUT", ENABLE_V2, Who::AdminWrite),
    ("PUT", DISABLE_V1, Who::AdminWrite),
    ("PUT", DISABLE_V2, Who::AdminWrite),
    ("GET", USER_GROUPS_V1, Who::Roster),
    ("GET", USER_GROUPS_V2, Who::Roster),
    ("POST", USER_GROUPS_V1, Who::AdminWrite),
    ("POST", USER_GROUPS_V2, Who::AdminWrite),
    ("DELETE", USER_GROUPS_V1, Who::AdminWrite),
    ("DELETE", USER_GROUPS_V2, Who::AdminWrite),
    ("GET", GROUPS_V1, Who::AdminRead),
    ("GET", GROUPS_V2, Who::AdminRead),
    ("POST", GROUPS_V1, Who::AdminWrite),
    ("POST", GROUPS_V2, Who::AdminWrite),
    ("GET", GROUP_V1, Who::AdminRead),
    ("GET", GROUP_V2, Who::AdminRead),
    ("DELETE", GROUP_V1, Who::AdminWrite),
    ("DELETE", GROUP_V2, Who::AdminWrite),
    ("GET", GROUP_USERS_V1, Who::AdminRead),
    ("GET", GROUP_USERS_V2, Who::AdminRead),
    ("GET", APPS_V1, Who::AdminRead),
    ("GET", APPS_V2, Who::AdminRead),
    ("GET", APP_V1, Who::AdminRead),
    ("GET", APP_V2, Who::AdminRead),
    ("GET", OWN_APPS_V1, Who::Roster),
    ("GET", OWN_APPS_V2, Who::Roster),
    ("GET", USER_SUBADMINS_V1, Who::AdminRead),
    ("GET", USER_SUBADMINS_V2, Who::AdminRead),
    ("GET", GROUP_SUBADMINS_V1, Who::AdminRead),
    ("GET", GROUP_SUBADMINS_V2, Who::AdminRead),
    ("GET", GROUP_DETAILS_V1, Who::AdminRead),
    ("GET", GROUP_DETAILS_V2, Who::AdminRead),
    ("GET", MEMBER_DETAILS_V1, Who::AdminRead),
    ("GET", MEMBER_DETAILS_V2, Who::AdminRead),
    // Nextcloud's app config (src/inplace/app_config.rs).
    ("GET", CONFIG_V1, Who::AdminRead),
    ("GET", CONFIG_V2, Who::AdminRead),
    ("GET", CONFIG_APP_V1, Who::AdminRead),
    ("GET", CONFIG_APP_V2, Who::AdminRead),
    ("GET", CONFIG_KEY_V1, Who::AdminRead),
    ("GET", CONFIG_KEY_V2, Who::AdminRead),
    ("POST", CONFIG_KEY_V1, Who::AdminWrite),
    ("POST", CONFIG_KEY_V2, Who::AdminWrite),
    ("DELETE", CONFIG_KEY_V1, Who::AdminWrite),
    ("DELETE", CONFIG_KEY_V2, Who::AdminWrite),
];

/// Nextcloud's administrators, a role here.
const ADMIN_GROUP: &str = "admin";
const NOT_ADMIN: &str = "Logged in account must be at least a sub admin";
const NEEDS_PASSWORD: &str = "Password confirmation is required";
const MAX_BODY: usize = 64 * 1024;

pub fn routes(state: Arc<AppState>) -> Router<Arc<AppState>> {
    let mut inner = Router::new();
    for (users, details, user, enable, disable, user_groups, groups, group, group_users) in [
        (
            USERS_V1,
            DETAILS_V1,
            USER_V1,
            ENABLE_V1,
            DISABLE_V1,
            USER_GROUPS_V1,
            GROUPS_V1,
            GROUP_V1,
            GROUP_USERS_V1,
        ),
        (
            USERS_V2,
            DETAILS_V2,
            USER_V2,
            ENABLE_V2,
            DISABLE_V2,
            USER_GROUPS_V2,
            GROUPS_V2,
            GROUP_V2,
            GROUP_USERS_V2,
        ),
    ] {
        inner = inner
            .route(users, get(list_users).post(create_user))
            .route(details, get(user_details))
            // `GET` is declared by upstream (`policy_declarations`).
            .route(user, get(one_user).put(edit_user).delete(delete_user))
            .route(enable, put(enable_user))
            .route(disable, put(disable_user))
            .route(
                user_groups,
                get(groups_of).post(add_to_group).delete(remove_from_group),
            )
            .route(groups, get(list_groups).post(create_group))
            .route(group, get(group_members).delete(delete_group))
            .route(group_users, get(group_members));
    }
    inner
        .route(USER_MAILS_V1, put(edit_mails))
        .route(USER_MAILS_V2, put(edit_mails))
        .route(APPS_V1, get(super::apps::list))
        .route(APPS_V2, get(super::apps::list))
        .route(APP_V1, get(super::apps::one))
        .route(APP_V2, get(super::apps::one))
        .route(OWN_APPS_V1, get(super::apps::list))
        .route(OWN_APPS_V2, get(super::apps::list))
        .route(USER_SUBADMINS_V1, get(subadmin_groups))
        .route(USER_SUBADMINS_V2, get(subadmin_groups))
        .route(GROUP_SUBADMINS_V1, get(group_subadmins))
        .route(GROUP_SUBADMINS_V2, get(group_subadmins))
        .route(GROUP_DETAILS_V1, get(group_details))
        .route(GROUP_DETAILS_V2, get(group_details))
        .route(MEMBER_DETAILS_V1, get(member_details))
        .route(MEMBER_DETAILS_V2, get(member_details))
        .route(CONFIG_V1, get(app_config::apps))
        .route(CONFIG_V2, get(app_config::apps))
        .route(CONFIG_APP_V1, get(app_config::keys))
        .route(CONFIG_APP_V2, get(app_config::keys))
        .route(
            CONFIG_KEY_V1,
            get(app_config::get_value)
                .post(app_config::set_value)
                .delete(app_config::delete_key),
        )
        .route(
            CONFIG_KEY_V2,
            get(app_config::get_value)
                .post(app_config::set_value)
                .delete(app_config::delete_key),
        )
        .route_layer(middleware::from_fn_with_state(
            state.clone(),
            crate::interfaces::middleware::policy::policy_gate_layer,
        ))
        .layer(middleware::from_fn(ocs_refusal))
        .layer(middleware::from_fn_with_state(state, door))
}

/// Two doors to the same routes: an administrator's login password
/// (`admin_password`), else upstream's app-password door, which answers
/// 401 for anything else.
pub(super) async fn door(
    State(state): State<Arc<AppState>>,
    mut req: Request,
    next: Next,
) -> Response {
    if let Some((login, password)) = super::admin_password::basic_credentials(req.headers()) {
        let ip = crate::interfaces::middleware::rate_limit::extract_client_ip(&req);
        if let Some(caller) = super::admin_password::verify(&state, &login, &password, &ip).await {
            req.extensions_mut().insert(caller);
            return next.run(req).await;
        }
    }
    match basic_auth_middleware(State(state), req, next).await {
        Ok(res) => res,
        Err(e) => e.into_response(),
    }
}

pub fn declare_policies(reg: &mut PolicyRegistry) {
    for (method, path, who) in POLICIES {
        let conds = match who {
            // Reading the roster is the sharing area (as upstream's
            // `cloud/users/{userid}`), so an administrator's app password
            // reads, as on Nextcloud.
            Who::AdminRead => vec![
                Condition::role(MinRole::Admin),
                Condition::scope(Scope::Sharing, Access::ReadOnly),
            ],
            // Changes need the control area, which no app password carries:
            // Nextcloud refuses them over an app password too ("Password
            // confirmation is required").
            Who::AdminWrite => vec![
                Condition::role(MinRole::Admin),
                Condition::scope(Scope::Admin, Access::ReadWrite),
            ],
            // The same area as upstream's `cloud/users/{userid}`.
            Who::Roster => vec![Condition::scope(Scope::Sharing, Access::ReadOnly)],
        };
        reg.declare(Site::Exact(Op::Rest(method, path)), conds);
    }
}

pub fn non_spec_ops() -> Vec<Op> {
    POLICIES.iter().map(|(m, p, _)| Op::Rest(m, p)).collect()
}

// ───────────────────────────── envelope ────────────────────────────

/// Marks an answer this module wrote, so [`ocs_refusal`] leaves it alone.
#[derive(Clone, Copy)]
struct Answered;

fn is_v1(uri: &Uri) -> bool {
    uri.path().starts_with("/ocs/v1.php/")
}

pub(super) fn envelope(
    uri: &Uri,
    http: StatusCode,
    code: u16,
    message: &str,
    data: Value,
) -> Response {
    let ok = http.is_success() && (code == 100 || code == 200);
    let body = json!({
        "ocs": {
            "meta": {
                "status": if ok { "ok" } else { "failure" },
                "statuscode": code,
                "message": if ok { "OK" } else { message },
            },
            "data": data,
        }
    });
    let http = if is_v1(uri) { StatusCode::OK } else { http };
    let mut res = (http, axum::Json(body)).into_response();
    res.extensions_mut().insert(Answered);
    res
}

pub(super) fn ok(uri: &Uri, data: Value) -> Response {
    let code = if is_v1(uri) { 100 } else { 200 };
    envelope(uri, StatusCode::OK, code, "OK", data)
}

/// A failure with Nextcloud's statuscode: v2 answers 403 and 404 as
/// themselves, 998 as 404, every other code as 400.
pub(super) fn fail(uri: &Uri, code: u16, message: &str) -> Response {
    let http = match code {
        403 => StatusCode::FORBIDDEN,
        404 | 998 => StatusCode::NOT_FOUND,
        997 => StatusCode::UNAUTHORIZED,
        _ => StatusCode::BAD_REQUEST,
    };
    envelope(uri, http, code, message, json!([]))
}

/// The policy gate refuses in upstream's shape; Nextcloud's clients and
/// scripts read the OCS envelope. An administrator refused is one whose
/// credential lacks the control area: Nextcloud's words for that.
async fn ocs_refusal(auth: AuthUser, req: Request, next: Next) -> Response {
    let uri = req.uri().clone();
    let method = req.method().clone();
    let res = next.run(req).await;
    if res.status() == StatusCode::FORBIDDEN && res.extensions().get::<Answered>().is_none() {
        // Everyone may change their own account, with the login password.
        let own = method == Method::PUT
            && uri
                .path()
                .rsplit_once("/cloud/users/")
                .and_then(|(_, uid)| urlencoding::decode(uid).ok())
                .is_some_and(|uid| uid.eq_ignore_ascii_case(&auth.username));
        let message = if own || auth.kind.role().at_least(UserRole::Admin) {
            NEEDS_PASSWORD
        } else {
            NOT_ADMIN
        };
        return fail(&uri, 403, message);
    }
    res
}

/// `groups[]` from the query and the body, form or JSON.
fn group_list(uri: &Uri, headers: &HeaderMap, body: &[u8]) -> Vec<String> {
    let mut out: Vec<String> = url::form_urlencoded::parse(uri.query().unwrap_or("").as_bytes())
        .filter(|(k, _)| k == "groups[]" || k == "groups")
        .map(|(_, v)| v.into_owned())
        .collect();
    let is_json = headers
        .get(axum::http::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|ct| ct.contains("json"));
    if is_json {
        if let Ok(v) = serde_json::from_slice::<Value>(body)
            && let Some(list) = v.get("groups").and_then(Value::as_array)
        {
            out.extend(list.iter().filter_map(Value::as_str).map(str::to_owned));
        }
    } else {
        out.extend(
            url::form_urlencoded::parse(body)
                .filter(|(k, _)| k == "groups[]" || k == "groups")
                .map(|(_, v)| v.into_owned()),
        );
    }
    out.retain(|g| !g.is_empty());
    out
}

/// Nextcloud's rule for a login name.
fn valid_uid(uid: &str) -> bool {
    !uid.trim().is_empty()
        && uid
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || " _.@-'".contains(c))
}

fn paging(p: &HashMap<String, String>) -> (Option<usize>, usize) {
    let limit = p
        .get("limit")
        .and_then(|v| v.parse::<i64>().ok())
        .filter(|l| *l >= 0)
        .map(|l| l as usize);
    let offset = p
        .get("offset")
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(0);
    (limit, offset)
}

fn page<T>(items: Vec<T>, (limit, offset): (Option<usize>, usize)) -> Vec<T> {
    let it = items.into_iter().skip(offset);
    match limit {
        Some(l) => it.take(l).collect(),
        None => it.collect(),
    }
}

// ───────────────────────────── lookups ─────────────────────────────

/// An account as the provisioning API names it.
#[derive(sqlx::FromRow)]
pub(super) struct Account {
    pub(super) id: Uuid,
    pub(super) uid: String,
    role: String,
}

impl Account {
    fn is_admin(&self) -> bool {
        UserRole::from_stored(&self.role).is_some_and(|r| r.at_least(UserRole::Admin))
    }
}

/// The internal account whose Nextcloud uid is `uid` (any case, as
/// Nextcloud's lookup).
pub(super) async fn account(pool: &PgPool, uid: &str) -> Result<Option<Account>, sqlx::Error> {
    sqlx::query_as(
        "SELECT u.id, coalesce(n.nc_uid, u.username) AS uid, u.role::text AS role
           FROM auth.users u LEFT JOIN inplace.nc_uids n ON n.user_id = u.id
          WHERE NOT u.is_external AND u.username IS NOT NULL
            AND lower(coalesce(n.nc_uid, u.username)) = lower($1)",
    )
    .bind(uid)
    .fetch_optional(pool)
    .await
}

/// A group by its Nextcloud id (= its name here), never the implicit one.
async fn group_id(pool: &PgPool, name: &str) -> Result<Option<Uuid>, sqlx::Error> {
    sqlx::query_scalar("SELECT id FROM auth.subject_groups WHERE name = $1 AND id <> $2")
        .bind(name)
        .bind(INTERNAL_GROUP_ID)
        .fetch_optional(pool)
        .await
}

/// The groups `user` belongs to directly, `admin` for an administrator.
async fn groups_of_account(pool: &PgPool, a: &Account) -> Result<Vec<String>, sqlx::Error> {
    let mut names: Vec<String> = sqlx::query_scalar(
        "SELECT g.name::text FROM auth.subject_group_members m
           JOIN auth.subject_groups g ON g.id = m.group_id
          WHERE m.member_user_id = $1 AND g.id <> $2",
    )
    .bind(a.id)
    .bind(INTERNAL_GROUP_ID)
    .fetch_all(pool)
    .await?;
    if a.is_admin() && !names.iter().any(|n| n == ADMIN_GROUP) {
        names.push(ADMIN_GROUP.to_owned());
    }
    names.sort_by_key(|n| n.to_lowercase());
    Ok(names)
}

pub(super) fn internal(uri: &Uri, e: impl std::fmt::Display) -> Response {
    tracing::error!(target: "oxicloud::inplace", error = %e, "provisioning API failed");
    envelope(
        uri,
        StatusCode::INTERNAL_SERVER_ERROR,
        500,
        "Internal error",
        json!([]),
    )
}

macro_rules! pool_or_500 {
    ($state:expr, $uri:expr) => {
        match $state.db_pool.as_deref() {
            Some(p) => p,
            None => return internal(&$uri, "no database"),
        }
    };
}

macro_rules! auth_or_500 {
    ($state:expr, $uri:expr) => {
        match $state.auth_service.as_ref() {
            Some(a) => &a.auth_application_service,
            None => return internal(&$uri, "authentication is not configured"),
        }
    };
}

macro_rules! try_db {
    ($e:expr, $uri:expr) => {
        match $e {
            Ok(v) => v,
            Err(e) => return internal(&$uri, e),
        }
    };
}

/// An upstream service's refusal with the statuscode Nextcloud gives the
/// same case; `invalid` is the code for invalid input at this call.
fn refused(uri: &Uri, e: &DomainError, invalid: u16) -> Response {
    match e.kind {
        ErrorKind::NotFound => fail(uri, 998, ""),
        ErrorKind::AlreadyExists => fail(uri, 102, &e.message),
        ErrorKind::AccessDenied => fail(uri, 403, &e.message),
        ErrorKind::InvalidInput => fail(uri, invalid, &e.message),
        _ => internal(uri, e),
    }
}

// ───────────────────────────── users ───────────────────────────────

/// `GET cloud/users`: uids, sorted as Nextcloud sorts them, `search`
/// over uid, display name and e-mail address.
async fn list_users(State(state): State<Arc<AppState>>, uri: Uri, headers: HeaderMap) -> Response {
    let pool = pool_or_500!(state, uri);
    let p = params(&uri, &headers, &[]);
    let uids = try_db!(search_uids(pool, p.get("search")).await, uri);
    ok(&uri, json!({ "users": page(uids, paging(&p)) }))
}

async fn search_uids(pool: &PgPool, search: Option<&String>) -> Result<Vec<String>, sqlx::Error> {
    let pattern = format!(
        "%{}%",
        search
            .map(|s| s
                .replace('\\', "\\\\")
                .replace('%', "\\%")
                .replace('_', "\\_"))
            .unwrap_or_default()
    );
    sqlx::query_scalar(
        "SELECT coalesce(n.nc_uid, u.username) AS uid
           FROM auth.users u
           LEFT JOIN inplace.nc_uids n ON n.user_id = u.id
           LEFT JOIN inplace.nc_profiles p ON p.user_id = u.id
          WHERE NOT u.is_external AND u.username IS NOT NULL
            AND (coalesce(n.nc_uid, u.username) ILIKE $1
                 OR (u.email ILIKE $1 AND u.email NOT LIKE '%@no-email.invalid')
                 OR coalesce(p.display_name, '') ILIKE $1)
          ORDER BY lower(coalesce(n.nc_uid, u.username))",
    )
    .bind(pattern)
    .fetch_all(pool)
    .await
}

/// `GET cloud/users/{userid}`, in place of upstream's route:
/// the whole account to itself and to an administrator. What anyone else
/// may see of it stays upstream's answer.
async fn one_user(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Path(uid): Path<String>,
    uri: Uri,
) -> Response {
    let pool = pool_or_500!(state, uri);
    // An unknown account is "User does not exist" to every caller, 404 on
    // v2: scripts (Nextcloud's own test suites among them) create an
    // account only when this lookup fails.
    let Some(a) = try_db!(account(pool, &uid).await, uri) else {
        return fail(&uri, 404, "User does not exist");
    };
    if a.id == auth.id || auth.kind.role().at_least(UserRole::Admin) {
        return ok(&uri, try_db!(details(pool, auth.id, &a).await, uri));
    }
    let (state, uid) = (State(state), Path(uid));
    let res = if is_v1(&uri) {
        ocs_handler::handle_user_provisioning_v1(state, uid, auth).await
    } else {
        ocs_handler::handle_user_provisioning_v2(state, uid, auth).await
    };
    // Upstream says so over HTTP 200 in version 2 as well, where scripts
    // that look for an account go by the status alone.
    let (parts, body) = res.into_parts();
    let body = try_db!(axum::body::to_bytes(body, MAX_BODY).await, uri);
    let code = serde_json::from_slice::<Value>(&body)
        .ok()
        .and_then(|v| v.pointer("/ocs/meta/statuscode")?.as_u64());
    if code == Some(404) {
        return fail(&uri, 404, "User does not exist");
    }
    Response::from_parts(parts, body.into())
}

/// `GET cloud/users/details`: the same search, each account in the shape
/// of `cloud/users/{userid}`.
async fn user_details(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let pool = pool_or_500!(state, uri);
    let p = params(&uri, &headers, &[]);
    let uids = page(
        try_db!(search_uids(pool, p.get("search")).await, uri),
        paging(&p),
    );
    let users = try_db!(details_of_all(pool, auth.id, uids).await, uri);
    ok(&uri, json!({ "users": users }))
}

async fn details_of_all(
    pool: &PgPool,
    caller: Uuid,
    uids: Vec<String>,
) -> Result<Map<String, Value>, sqlx::Error> {
    let mut users = Map::new();
    for uid in uids {
        if let Some(a) = account(pool, &uid).await? {
            let v = details(pool, caller, &a).await?;
            users.insert(a.uid.clone(), v);
        }
    }
    Ok(users)
}

#[derive(sqlx::FromRow)]
struct DetailRow {
    email: String,
    active: bool,
    quota: i64,
    used: i64,
    created: i64,
    last_login: i64,
    display_name: Option<String>,
}

/// One account in Nextcloud's shape. An unlimited quota is Nextcloud's
/// `-3` ("unlimited") in `quota`, `total` and `free`.
async fn details(pool: &PgPool, caller: Uuid, a: &Account) -> Result<Value, sqlx::Error> {
    let r: DetailRow = sqlx::query_as(
        "SELECT u.email, u.active, coalesce(u.storage_quota_bytes, 0) AS quota,
                coalesce(u.storage_used_bytes, 0) AS used,
                EXTRACT(EPOCH FROM u.created_at)::bigint AS created,
                coalesce(EXTRACT(EPOCH FROM u.last_login_at)::bigint, 0) AS last_login,
                p.display_name
           FROM auth.users u LEFT JOIN inplace.nc_profiles p ON p.user_id = u.id
          WHERE u.id = $1",
    )
    .bind(a.id)
    .fetch_one(pool)
    .await?;
    let groups = groups_of_account(pool, a).await?;
    let shown = r
        .display_name
        .filter(|n| !n.trim().is_empty())
        .unwrap_or_else(|| a.uid.clone());
    let quota = if r.quota > 0 {
        let relative = (r.used as f64 * 10000.0 / r.quota as f64).round() / 100.0;
        json!({
            "free": (r.quota - r.used).max(0),
            "used": r.used,
            "total": r.quota,
            "relative": relative,
            "quota": r.quota,
        })
    } else {
        json!({ "free": -3, "used": r.used, "total": -3, "relative": 0, "quota": -3 })
    };
    let email = if r.email.ends_with("@no-email.invalid") {
        Value::Null
    } else {
        json!(r.email)
    };
    let mut data = json!({
        "enabled": r.active,
        "id": a.uid,
        "email": email,
        "displayname": shown,
        "display-name": shown,
        "groups": groups,
        "quota": quota,
    });
    if let Value::Object(map) = &mut data {
        let profile = super::profile::Profile::load(pool, a.id).await?;
        super::ocs_user::complete(map, &profile, a.id == caller, r.created, r.last_login);
    }
    Ok(data)
}

/// `POST cloud/users`: `userid`, `password`, `displayName`, `email`,
/// `groups[]`, `quota`.
async fn create_user(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let pool = pool_or_500!(state, uri);
    let svc = auth_or_500!(state, uri);
    if body.len() > MAX_BODY {
        return fail(&uri, 101, "");
    }
    let p = params(&uri, &headers, &body);
    let uid = p.get("userid").map(|s| s.trim()).unwrap_or_default();
    if !valid_uid(uid) {
        return fail(
            &uri,
            101,
            "Only the following characters are allowed in an Login: \"a-z\", \"A-Z\", \"0-9\", spaces and \"_.@-'\"",
        );
    }
    if try_db!(account(pool, uid).await, uri).is_some() {
        return fail(&uri, 102, "User already exists");
    }
    let groups = group_list(&uri, &headers, &body);
    let mut group_ids = Vec::new();
    let mut make_admin = false;
    for g in &groups {
        if g == ADMIN_GROUP {
            make_admin = true;
            continue;
        }
        match try_db!(group_id(pool, g).await, uri) {
            Some(id) => group_ids.push(id),
            None => return fail(&uri, 104, &format!("Group {g} does not exist")),
        }
    }
    let password = p.get("password").cloned().unwrap_or_default();
    let email = p
        .get("email")
        .map(|e| e.trim().to_owned())
        .filter(|e| !e.is_empty());
    if password.is_empty() {
        // Nextcloud mails a link to set the password; that mail does not
        // exist here yet (decision nc-provisioning.md).
        let message = if email.is_none() {
            "An email address is required, to send a password link to the user."
        } else {
            "A password is required"
        };
        return fail(&uri, 108, message);
    }
    let quota = match p.get("quota").filter(|q| !q.is_empty()) {
        None => None,
        Some(q) => match super::import::parse_quota(q) {
            Some(b) => Some(b),
            None => return fail(&uri, 101, "Invalid quota value"),
        },
    };
    // Every account here has an address. The importer's placeholder is not
    // shown as one; upstream's, which it would make up, is.
    let email = email.or_else(|| Some(format!("{}@no-email.invalid", uuid::Uuid::new_v4())));
    let dto = AdminCreateUserDto {
        username: uid.to_ascii_lowercase(),
        password,
        sso_pending: false,
        email,
        role: make_admin.then_some(UserRoleDto::Admin),
        quota_bytes: quota,
        active: Some(true),
        is_external: Some(false),
    };
    let created = match svc.admin_create_user(auth.id, dto).await {
        Ok(u) => u,
        Err(e)
            if e.kind == ErrorKind::InvalidInput
                && e.message.to_lowercase().contains("password") =>
        {
            return fail(&uri, 107, &e.message);
        }
        Err(e) => return refused(&uri, &e, 101),
    };
    let Ok(id) = Uuid::parse_str(&created.user.id) else {
        return internal(&uri, "created account has no id");
    };
    try_db!(
        sqlx::query(
            "INSERT INTO inplace.nc_uids (user_id, nc_uid) VALUES ($1, $2)
             ON CONFLICT (user_id) DO UPDATE SET nc_uid = EXCLUDED.nc_uid"
        )
        .bind(id)
        .bind(uid)
        .execute(pool)
        .await,
        uri
    );
    if let Some(name) = p.get("displayName").filter(|n| !n.trim().is_empty()) {
        try_db!(set_display_name(pool, id, uid, name).await, uri);
    }
    if let Some(gs) = state.subject_group_service.as_ref() {
        for g in group_ids {
            if let Err(e) = gs.add_member(g, GroupMember::User(id), auth.id).await {
                return refused(&uri, &e, 101);
            }
        }
    }
    ok(&uri, json!({ "id": uid }))
}

async fn set_display_name(
    pool: &PgPool,
    id: Uuid,
    uid: &str,
    name: &str,
) -> Result<(), sqlx::Error> {
    super::nc_profile::rename(pool, id, name).await?;
    super::nc_profile::forget(id, uid);
    Ok(())
}

/// May `caller` change `target`'s account? Upstream's rule: oneself, or
/// an account of lower rank. Used where no upstream service does the
/// change (the display name lives in the layer).
pub(super) async fn may_modify(
    state: &AppState,
    caller: Uuid,
    target: Uuid,
) -> Result<bool, DomainError> {
    if caller == target {
        return Ok(true);
    }
    let Some(svc) = state.auth_service.as_ref() else {
        return Ok(false);
    };
    let svc = &svc.auth_application_service;
    let c = svc.get_user_flags(caller).await?;
    let t = svc.get_user_flags(target).await?;
    Ok(c.role.outranks(t.role))
}

/// Refuse to change `what` of an account the caller does not outrank.
async fn outranked(
    state: &AppState,
    auth: &AuthUser,
    a: &Account,
    uri: &Uri,
    what: &str,
) -> Result<(), Response> {
    match may_modify(state, auth.id, a.id).await {
        Ok(true) => Ok(()),
        Ok(false) => {
            tracing::info!(
                target: "audit",
                event = "nc_provisioning.rejected",
                reason = "rank",
                caller_id = %auth.id,
                target_id = %a.id,
                what,
                "👮🏻‍♂️ change of an account refused: the caller does not outrank it",
            );
            Err(fail(uri, 403, ""))
        }
        Err(e) => Err(refused(uri, &e, 101)),
    }
}

/// Set the address of an account, or take it away; `false`: another account
/// has it. An administrator's word counts as its confirmation, as it does
/// for the accounts they create.
async fn set_email(pool: &PgPool, id: Uuid, email: &str) -> Result<bool, sqlx::Error> {
    let done = sqlx::query(
        "UPDATE auth.users u
            SET email = CASE WHEN $2 = '' THEN $3 ELSE $2 END,
                email_verified_at = CASE WHEN $2 = '' THEN NULL ELSE now() END,
                updated_at = now()
          WHERE id = $1 AND lower(email) <> $2
            AND NOT ($2 = '' AND email LIKE '%@no-email.invalid')
            AND NOT EXISTS (SELECT 1 FROM auth.users o
                             WHERE o.id <> $1 AND lower(o.email) = $2)",
    )
    .bind(id)
    .bind(email)
    .bind(format!("{}@no-email.invalid", Uuid::new_v4()))
    .execute(pool)
    .await;
    match done {
        Ok(done) if done.rows_affected() > 0 => Ok(true),
        // It was so already, or somebody else has it.
        Ok(_) => {
            sqlx::query_scalar(
                "SELECT NOT EXISTS (SELECT 1 FROM auth.users WHERE id <> $1 AND lower(email) = $2)",
            )
            .bind(id)
            .bind(email)
            .fetch_one(pool)
            .await
        }
        Err(sqlx::Error::Database(e)) if e.is_unique_violation() => Ok(false),
        Err(e) => Err(e),
    }
}

/// Add to the further addresses of an account; `false`: it has it already.
async fn add_mail(pool: &PgPool, id: Uuid, email: &str) -> Result<bool, sqlx::Error> {
    let own: Option<bool> =
        sqlx::query_scalar("SELECT lower(email) = $2 FROM auth.users WHERE id = $1")
            .bind(id)
            .bind(email)
            .fetch_optional(pool)
            .await?;
    if own == Some(true) {
        return Ok(false);
    }
    super::profile::add_mail(pool, id, email).await
}

/// `PUT cloud/users/{userid}/additional_mail`: `key` is one of the further
/// addresses; without a `value` it is taken away.
async fn edit_mails(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Path(uid): Path<String>,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let pool = pool_or_500!(state, uri);
    let p = params(&uri, &headers, &body);
    let Some(a) = try_db!(account(pool, &uid).await, uri) else {
        return fail(&uri, 998, "");
    };
    if let Err(r) = outranked(&state, &auth, &a, &uri, "address").await {
        return r;
    }
    let text = |k: &str| {
        p.get(k)
            .map(|v| v.trim().to_lowercase())
            .unwrap_or_default()
    };
    if !text("value").is_empty() {
        return fail(&uri, 101, "");
    }
    try_db!(
        super::profile::remove_mail(pool, a.id, &text("key")).await,
        uri
    );
    ok(&uri, json!([]))
}

/// `PUT cloud/users/{userid}` with `key` and `value`.
async fn edit_user(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Path(uid): Path<String>,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let pool = pool_or_500!(state, uri);
    let svc = auth_or_500!(state, uri);
    let p = params(&uri, &headers, &body);
    let Some(a) = try_db!(account(pool, &uid).await, uri) else {
        return fail(&uri, 998, "");
    };
    let key = p.get("key").map(String::as_str).unwrap_or_default();
    let value = p.get("value").cloned().unwrap_or_default();
    match key {
        "display" | "displayname" => {
            if let Err(r) = outranked(&state, &auth, &a, &uri, "display name").await {
                return r;
            }
            if value.trim().is_empty() {
                return fail(&uri, 101, "");
            }
            try_db!(set_display_name(pool, a.id, &a.uid, &value).await, uri);
            ok(&uri, json!([]))
        }
        "password" => match svc.admin_reset_password(auth.id, a.id, &value).await {
            Ok(()) => ok(&uri, json!([])),
            Err(e) => refused(&uri, &e, 107),
        },
        "quota" => {
            let Some(bytes) = super::import::parse_quota(&value) else {
                return fail(&uri, 101, "Invalid quota value");
            };
            match svc.update_user_quota(auth.id, a.id, bytes).await {
                Ok(()) => ok(&uri, json!([])),
                Err(e) => refused(&uri, &e, 101),
            }
        }
        "email" | "additional_mail" => {
            let value = value.trim().to_lowercase();
            if !(value.is_empty() && key == "email" || super::share_mail::valid(&value)) {
                return fail(&uri, 101, "");
            }
            if let Err(r) = outranked(&state, &auth, &a, &uri, "address").await {
                return r;
            }
            let done = if key == "email" {
                try_db!(set_email(pool, a.id, &value).await, uri)
            } else {
                try_db!(add_mail(pool, a.id, &value).await, uri)
            };
            if done {
                ok(&uri, json!([]))
            } else {
                fail(&uri, 101, "")
            }
        }
        _ => edit_profile(&state, pool, &auth, &a, &uri, key, &value).await,
    }
}

/// The keys of the profile: `phone` and the like, and `phoneScope`.
async fn edit_profile(
    state: &AppState,
    pool: &PgPool,
    auth: &AuthUser,
    a: &Account,
    uri: &Uri,
    key: &str,
    value: &str,
) -> Response {
    use super::profile::{Change, cleaned, field_of, save, scope_of};
    let (name, scope) = match key.strip_suffix("Scope") {
        Some(name) => (name, true),
        None => (key, false),
    };
    let Some(field) = field_of(name).filter(|f| {
        if scope {
            // How far something travels only the person decides.
            f.name != "timezone" && auth.id == a.id
        } else {
            f.kept
        }
    }) else {
        return fail(uri, 113, "");
    };
    if let Err(r) = outranked(state, auth, a, uri, "profile").await {
        return r;
    }
    let kept;
    let change = if scope {
        match scope_of(name, value) {
            Some(scope) => Change::Scope(scope),
            None => return fail(uri, 101, "Invalid scope"),
        }
    } else {
        match cleaned(name, value).filter(|v| name != "timezone" || !v.is_empty()) {
            Some(value) => {
                kept = value;
                Change::Value(&kept)
            }
            None => return fail(uri, 101, &format!("Invalid {name}")),
        }
    };
    try_db!(save(pool, a.id, field.name, change).await, *uri);
    ok(uri, json!([]))
}

async fn delete_user(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Path(uid): Path<String>,
    uri: Uri,
) -> Response {
    let pool = pool_or_500!(state, uri);
    let svc = auth_or_500!(state, uri);
    let Some(a) = try_db!(account(pool, &uid).await, uri) else {
        return fail(&uri, 998, "");
    };
    if a.id == auth.id {
        return fail(&uri, 101, "");
    }
    match super::account_removal::to_the_end(svc.clone(), auth.id, a.id).await {
        Ok(()) => {
            super::nc_profile::forget(a.id, &a.uid);
            ok(&uri, json!([]))
        }
        Err(e) => refused(&uri, &e, 101),
    }
}

async fn set_active(state: &AppState, auth: &AuthUser, uid: &str, uri: &Uri, on: bool) -> Response {
    let pool = pool_or_500!(state, uri);
    let svc = auth_or_500!(state, uri);
    // Measured: an unknown account is 101 here, not 998.
    let Some(a) = try_db!(account(pool, uid).await, uri) else {
        return fail(uri, 101, "");
    };
    match svc.set_user_active(auth.id, a.id, on).await {
        Ok(()) => ok(uri, json!([])),
        Err(e) => refused(uri, &e, 101),
    }
}

async fn enable_user(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Path(uid): Path<String>,
    uri: Uri,
) -> Response {
    set_active(&state, &auth, &uid, &uri, true).await
}

async fn disable_user(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Path(uid): Path<String>,
    uri: Uri,
) -> Response {
    set_active(&state, &auth, &uid, &uri, false).await
}

// ───────────────────────────── membership ──────────────────────────

/// `GET cloud/users/{userid}/groups`: one's own, or anyone's for an
/// administrator.
async fn groups_of(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Path(uid): Path<String>,
    uri: Uri,
) -> Response {
    let pool = pool_or_500!(state, uri);
    let target = try_db!(account(pool, &uid).await, uri);
    let caller_admin = auth.kind.role().at_least(UserRole::Admin);
    let Some(a) = target.filter(|a| a.id == auth.id || caller_admin) else {
        tracing::info!(
            target: "audit",
            event = "nc_provisioning.rejected",
            reason = "not_own_groups",
            caller_id = %auth.id,
            "👮🏻‍♂️ group list of another account refused (answered as not found)",
        );
        return fail(&uri, 998, "");
    };
    let names = try_db!(groups_of_account(pool, &a).await, uri);
    ok(&uri, json!({ "groups": names }))
}

/// The groups an account administers: none, Enoiko has no group
/// administrators.
async fn subadmin_groups(
    State(state): State<Arc<AppState>>,
    Path(uid): Path<String>,
    uri: Uri,
) -> Response {
    let pool = pool_or_500!(state, uri);
    match try_db!(account(pool, &uid).await, uri) {
        Some(_) => ok(&uri, json!([])),
        None => fail(&uri, 404, "User does not exist"),
    }
}

/// The administrators of one group: none either.
async fn group_subadmins(
    State(state): State<Arc<AppState>>,
    Path(gid): Path<String>,
    uri: Uri,
) -> Response {
    let pool = pool_or_500!(state, uri);
    if gid != ADMIN_GROUP && try_db!(group_id(pool, &gid).await, uri).is_none() {
        return fail(&uri, 101, "Group does not exist");
    }
    ok(&uri, json!([]))
}

pub(super) fn unknown_app(uri: &Uri) -> Response {
    fail(uri, 998, "The request app was not found")
}

/// Adding to (`add`) or removing from a group by `groupid`.
async fn membership(
    state: &AppState,
    auth: &AuthUser,
    uid: &str,
    uri: &Uri,
    headers: &HeaderMap,
    body: &[u8],
    add: bool,
) -> Response {
    let pool = pool_or_500!(state, uri);
    let p = params(uri, headers, body);
    let gid = p.get("groupid").map(|s| s.trim()).unwrap_or_default();
    if gid.is_empty() {
        return fail(uri, 101, "");
    }
    let Some(a) = try_db!(account(pool, uid).await, uri) else {
        return fail(uri, 103, "");
    };
    if gid == ADMIN_GROUP {
        if !add && a.id == auth.id {
            return fail(uri, 105, "Cannot remove yourself from the admin group");
        }
        let svc = auth_or_500!(state, uri);
        if add == a.is_admin() {
            return ok(uri, json!([]));
        }
        let role = if add {
            UserRoleDto::Admin
        } else {
            UserRoleDto::User
        };
        return match svc.change_user_role(auth.id, a.id, role).await {
            Ok(()) => ok(uri, json!([])),
            Err(e) => refused(uri, &e, 101),
        };
    }
    let Some(g) = try_db!(group_id(pool, gid).await, uri) else {
        return fail(uri, 102, "");
    };
    let Some(gs) = state.subject_group_service.as_ref() else {
        return internal(uri, "groups are not configured");
    };
    let res = if add {
        gs.add_member(g, GroupMember::User(a.id), auth.id).await
    } else {
        gs.remove_member(g, GroupMember::User(a.id), auth.id).await
    };
    match res {
        Ok(()) => ok(uri, json!([])),
        // Nextcloud answers success when nothing changes.
        Err(e) if matches!(e.kind, ErrorKind::AlreadyExists | ErrorKind::NotFound) => {
            ok(uri, json!([]))
        }
        Err(e) => refused(uri, &e, 101),
    }
}

async fn add_to_group(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Path(uid): Path<String>,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    membership(&state, &auth, &uid, &uri, &headers, &body, true).await
}

async fn remove_from_group(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Path(uid): Path<String>,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    membership(&state, &auth, &uid, &uri, &headers, &body, false).await
}

// ───────────────────────────── groups ──────────────────────────────

async fn list_groups(State(state): State<Arc<AppState>>, uri: Uri, headers: HeaderMap) -> Response {
    let pool = pool_or_500!(state, uri);
    let p = params(&uri, &headers, &[]);
    let names = try_db!(search_groups(pool, p.get("search")).await, uri);
    ok(&uri, json!({ "groups": page(names, paging(&p)) }))
}

async fn search_groups(pool: &PgPool, search: Option<&String>) -> Result<Vec<String>, sqlx::Error> {
    let mut names: Vec<String> =
        sqlx::query_scalar("SELECT name::text FROM auth.subject_groups WHERE id <> $1")
            .bind(INTERNAL_GROUP_ID)
            .fetch_all(pool)
            .await?;
    if !names.iter().any(|n| n == ADMIN_GROUP) {
        names.push(ADMIN_GROUP.to_owned());
    }
    let needle = search.map(|s| s.to_lowercase()).unwrap_or_default();
    names.retain(|n| n.to_lowercase().contains(&needle));
    names.sort_by_key(|n| n.to_lowercase());
    Ok(names)
}

/// `GET cloud/groups/details`: the groups with how many accounts are in
/// each, and how many of those are disabled.
async fn group_details(
    State(state): State<Arc<AppState>>,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let pool = pool_or_500!(state, uri);
    let p = params(&uri, &headers, &[]);
    let names = page(
        try_db!(search_groups(pool, p.get("search")).await, uri),
        paging(&p),
    );
    let counts: Vec<(String, i64, i64)> = try_db!(
        sqlx::query_as(
            "SELECT g.name::text, count(u.id), count(u.id) FILTER (WHERE NOT u.active)
               FROM auth.subject_groups g
               LEFT JOIN auth.subject_group_members m ON m.group_id = g.id
               LEFT JOIN auth.users u ON u.id = m.member_user_id AND u.username IS NOT NULL
              WHERE g.name::text = ANY($1) AND g.name::text <> $2
              GROUP BY g.name
             UNION ALL
             SELECT $2, count(*), count(*) FILTER (WHERE NOT active)
               FROM auth.users
              WHERE role::text IN ('admin', 'owner') AND username IS NOT NULL",
        )
        .bind(&names)
        .bind(ADMIN_GROUP)
        .fetch_all(pool)
        .await,
        uri
    );
    let groups: Vec<Value> = names
        .iter()
        .map(|name| {
            let (all, disabled) = counts
                .iter()
                .find(|(n, _, _)| n == name)
                .map_or((0, 0), |(_, all, disabled)| (*all, *disabled));
            json!({
                "id": name,
                "displayname": name,
                "usercount": all,
                "disabled": disabled,
                "canAdd": true,
                "canRemove": true,
            })
        })
        .collect();
    ok(&uri, json!({ "groups": groups }))
}

async fn create_group(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let pool = pool_or_500!(state, uri);
    let p = params(&uri, &headers, &body);
    let gid = p.get("groupid").map(|s| s.trim()).unwrap_or_default();
    if gid.is_empty() {
        return fail(&uri, 101, "Invalid group name");
    }
    if gid == ADMIN_GROUP || try_db!(group_id(pool, gid).await, uri).is_some() {
        return fail(&uri, 102, "group exists");
    }
    let Some(gs) = state.subject_group_service.as_ref() else {
        return internal(&uri, "groups are not configured");
    };
    let description = p.get("displayname").filter(|d| !d.is_empty()).cloned();
    match gs.create(gid, description, auth.id).await {
        Ok(_) => ok(&uri, json!([])),
        Err(e) => refused(&uri, &e, 101),
    }
}

/// `GET cloud/groups/{groupid}[/users]`: the accounts directly in it.
async fn group_members(
    State(state): State<Arc<AppState>>,
    Path(gid): Path<String>,
    uri: Uri,
) -> Response {
    let pool = pool_or_500!(state, uri);
    match try_db!(members(pool, &gid).await, uri) {
        Some(users) => ok(&uri, json!({ "users": users })),
        None => fail(&uri, 404, "The requested group could not be found"),
    }
}

/// `GET cloud/groups/{groupid}/users/details`.
async fn member_details(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Path(gid): Path<String>,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let pool = pool_or_500!(state, uri);
    let p = params(&uri, &headers, &[]);
    let Some(mut uids) = try_db!(members(pool, &gid).await, uri) else {
        return fail(&uri, 998, "The requested group could not be found");
    };
    if p.contains_key("search") {
        let found: HashSet<String> = try_db!(search_uids(pool, p.get("search")).await, uri)
            .into_iter()
            .collect();
        uids.retain(|u| found.contains(u));
    }
    let users = try_db!(
        details_of_all(pool, auth.id, page(uids, paging(&p))).await,
        uri
    );
    ok(&uri, json!({ "users": users }))
}

/// The accounts directly in a group, `None` when there is no such group.
async fn members(pool: &PgPool, gid: &str) -> Result<Option<Vec<String>>, sqlx::Error> {
    if gid == ADMIN_GROUP {
        return sqlx::query_scalar(
            "SELECT coalesce(n.nc_uid, u.username) FROM auth.users u
               LEFT JOIN inplace.nc_uids n ON n.user_id = u.id
              WHERE u.role::text IN ('admin', 'owner') AND u.username IS NOT NULL
              ORDER BY lower(coalesce(n.nc_uid, u.username))",
        )
        .fetch_all(pool)
        .await
        .map(Some);
    }
    let Some(g) = group_id(pool, gid).await? else {
        return Ok(None);
    };
    sqlx::query_scalar(
        "SELECT coalesce(n.nc_uid, u.username) FROM auth.subject_group_members m
           JOIN auth.users u ON u.id = m.member_user_id
           LEFT JOIN inplace.nc_uids n ON n.user_id = u.id
          WHERE m.group_id = $1 AND u.username IS NOT NULL
          ORDER BY lower(coalesce(n.nc_uid, u.username))",
    )
    .bind(g)
    .fetch_all(pool)
    .await
    .map(Some)
}

async fn delete_group(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Path(gid): Path<String>,
    uri: Uri,
) -> Response {
    let pool = pool_or_500!(state, uri);
    if gid == ADMIN_GROUP {
        return fail(&uri, 102, "");
    }
    let Some(g) = try_db!(group_id(pool, &gid).await, uri) else {
        return fail(&uri, 101, "");
    };
    let Some(gs) = state.subject_group_service.as_ref() else {
        return internal(&uri, "groups are not configured");
    };
    match gs.delete(g, auth.id).await {
        Ok(()) => ok(&uri, json!([])),
        Err(e) => refused(&uri, &e, 101),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Nextcloud's login-name rule, which a provisioning script relies on
    // to get a 101 rather than a half-made account.
    #[test]
    fn uids_follow_nextclouds_rule() {
        assert!(valid_uid("prov1"));
        assert!(valid_uid("Jane O'Neil"));
        assert!(valid_uid("a.b@c-d_e"));
        assert!(!valid_uid("bad id!"));
        assert!(!valid_uid("  "));
        assert!(!valid_uid("ümlaut"));
    }

    // v1 answers every failure as HTTP 200; v2 maps 998 to 404 and the
    // other codes to 400. A collapse would make scripts that check the
    // HTTP status treat a refused change as done.
    #[test]
    fn failures_carry_nextclouds_codes() {
        let v1: Uri = "/ocs/v1.php/cloud/users".parse().unwrap();
        let v2: Uri = "/ocs/v2.php/cloud/users".parse().unwrap();
        assert_eq!(fail(&v1, 102, "").status(), StatusCode::OK);
        assert_eq!(fail(&v2, 102, "").status(), StatusCode::BAD_REQUEST);
        assert_eq!(fail(&v2, 998, "").status(), StatusCode::NOT_FOUND);
        assert_eq!(fail(&v2, 403, "").status(), StatusCode::FORBIDDEN);
        assert_eq!(ok(&v2, json!([])).status(), StatusCode::OK);
    }

    #[test]
    fn groups_come_from_query_form_and_json() {
        let uri: Uri = "/ocs/v2.php/cloud/users?groups[]=a".parse().unwrap();
        let form = HeaderMap::new();
        assert_eq!(
            group_list(&uri, &form, b"groups%5B%5D=b&groups%5B%5D=c"),
            ["a", "b", "c"]
        );
        let mut json_h = HeaderMap::new();
        json_h.insert(
            axum::http::header::CONTENT_TYPE,
            "application/json".parse().unwrap(),
        );
        assert_eq!(
            group_list(&uri, &json_h, br#"{"groups":["d"]}"#),
            ["a", "d"]
        );
    }

    #[test]
    fn paging_skips_then_takes() {
        let p = HashMap::from([
            ("limit".to_owned(), "1".to_owned()),
            ("offset".to_owned(), "1".to_owned()),
        ]);
        assert_eq!(page(vec![1, 2, 3], paging(&p)), [2]);
        assert_eq!(page(vec![1, 2, 3], paging(&HashMap::new())), [1, 2, 3]);
    }
}
