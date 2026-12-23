//! `/ocs/v{1,2}.php/profile/<uid>`, the card a client opens at a name
//! (`hovercard/v1`), and the list of fields an account has.
//!
//! Who may see a profile at all is upstream's rule for looking at an
//! account (`get_user_profile`). Visitors have the page only (`web`), as on
//! Nextcloud: these addresses are 401 to them.

use std::sync::Arc;

use axum::Router;
use axum::extract::{Path, State};
use axum::http::{StatusCode, Uri};
use axum::middleware;
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::get;
use chrono::Duration;
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

use super::{Profile, Viewer, links};
use crate::application::dtos::user_dto::PublicUserDto;
use crate::application::ports::scope_ports::{Access, Condition, Op, Scope};
use crate::application::services::scope_table::{PolicyRegistry, Site};
use crate::common::di::AppState;
use crate::domain::entities::user::UserRole;
use crate::inplace::language::{Language, phrase, time_of_day};
use crate::inplace::provisioning;
use crate::inplace::shares::{ocs, ocs_error};
use crate::interfaces::middleware::auth::AuthUser;
use crate::interfaces::nextcloud::basic_auth_middleware::basic_auth_middleware;

const PROFILE: [&str; 2] = ["/ocs/v1.php/profile/{uid}", "/ocs/v2.php/profile/{uid}"];
const CARD: [&str; 2] = [
    "/ocs/v1.php/hovercard/v1/{uid}",
    "/ocs/v2.php/hovercard/v1/{uid}",
];
const FIELDS: [&str; 4] = [
    "/ocs/v1.php/cloud/user/fields",
    "/ocs/v2.php/cloud/user/fields",
    "/ocs/v1.php/cloud/user/fields/{uid}",
    "/ocs/v2.php/cloud/user/fields/{uid}",
];

/// Everyone who has an account sees names and faces, so this is the area
/// of sharing, as the search for people to share with.
fn read() -> Vec<Condition> {
    vec![Condition::scope(Scope::Sharing, Access::ReadOnly)]
}

fn ops() -> impl Iterator<Item = Op> {
    PROFILE
        .into_iter()
        .chain(CARD)
        .chain(FIELDS)
        .map(|p| Op::Rest("GET", p))
        .chain(PROFILE.map(|p| Op::Rest("PUT", p)))
}

pub fn routes(state: Arc<AppState>) -> Router<Arc<AppState>> {
    let mut router = Router::new();
    for path in PROFILE {
        router = router.route(path, get(profile).put(set_visibility));
    }
    for path in CARD {
        router = router.route(path, get(card));
    }
    for path in FIELDS {
        router = if path.ends_with("{uid}") {
            router.route(path, get(fields_of))
        } else {
            router.route(path, get(fields))
        };
    }
    router
        .route_layer(middleware::from_fn_with_state(
            state.clone(),
            crate::interfaces::middleware::policy::policy_gate_layer,
        ))
        .layer(middleware::from_fn_with_state(state, basic_auth_middleware))
}

/// Without pretty URLs Nextcloud's address of a profile page.
pub fn public_routes() -> Router<Arc<AppState>> {
    Router::new().route("/index.php/u/{uid}", get(page))
}

async fn page(Path(uid): Path<String>) -> Redirect {
    Redirect::temporary(&address(&uid))
}

pub fn declare_policies(reg: &mut PolicyRegistry) {
    for op in ops() {
        reg.declare(Site::Exact(op), read());
    }
}

pub fn non_spec_ops() -> Vec<Op> {
    ops().collect()
}

/// The path of someone's profile page.
fn address(uid: &str) -> String {
    format!(
        "{}/u/{}",
        crate::common::config::server_base_path(),
        urlencoding::encode(uid)
    )
}

/// An account the caller may look at, with what it says about itself.
pub struct Seen {
    pub id: Uuid,
    pub uid: String,
    pub name: Arc<str>,
    pub email: Option<String>,
    pub image: Option<String>,
    pub profile: Profile,
}

/// The account with this Nextcloud uid, if the caller may see it.
pub async fn look(state: &AppState, caller: Uuid, uid: &str) -> Option<Seen> {
    let pool = state.db_pool.as_ref()?;
    let username: Option<String> = sqlx::query_scalar(
        "SELECT u.username::text FROM auth.users u JOIN inplace.nc_uids n ON n.user_id = u.id
          WHERE lower(n.nc_uid) = lower($1)",
    )
    .bind(uid)
    .fetch_optional(pool.as_ref())
    .await
    .ok()?;
    let account = state
        .auth_service
        .as_ref()?
        .auth_application_service
        .get_user_profile_by_username_with_perms(
            caller,
            &username.unwrap_or_else(|| uid.to_lowercase()),
            state.core.config.features.expose_system_users,
            pool,
        )
        .await
        .ok()?;
    seen(pool, Uuid::parse_str(&account.id).ok()?, account).await
}

/// The account with this Nextcloud uid as a visitor may see it: a person's,
/// in use, with a page. Where the operator hides accounts from each other,
/// visitors see none.
pub async fn visit(state: &AppState, uid: &str) -> Option<Seen> {
    if !super::on_here() || !state.core.config.features.expose_system_users {
        return None;
    }
    let pool = state.db_pool.as_ref()?;
    let username: String = sqlx::query_scalar(
        "SELECT u.username::text
           FROM auth.users u LEFT JOIN inplace.nc_uids n ON n.user_id = u.id
          WHERE u.active AND NOT u.is_external AND u.username IS NOT NULL
            AND lower(coalesce(n.nc_uid, u.username)) = lower($1)",
    )
    .bind(uid)
    .fetch_optional(pool.as_ref())
    .await
    .ok()??;
    let account = state
        .auth_service
        .as_ref()?
        .auth_application_service
        .get_user_by_username(&username)
        .await
        .ok()?;
    seen(pool, Uuid::parse_str(&account.id).ok()?, account)
        .await
        .filter(|s| s.profile.is_on())
}

async fn seen(pool: &PgPool, id: Uuid, account: PublicUserDto) -> Option<Seen> {
    let username = Arc::from(account.username.as_deref()?);
    let uid = crate::inplace::nc_uid::resolve(Some(pool), id, &username).await;
    Some(Seen {
        id,
        name: crate::inplace::nc_profile::display_name(Some(pool), id, &uid).await,
        uid: uid.to_string(),
        email: Some(account.email).filter(|e| !e.ends_with("@no-email.invalid")),
        image: account.image,
        profile: Profile::load(pool, id).await.ok()?,
    })
}

fn icon(state: &AppState, name: &str) -> String {
    format!(
        "{}/core/img/actions/{name}.svg",
        state.core.config.base_url()
    )
}

/// `data` is `null` here where the other addresses say `[]`.
fn refused(uri: &Uri, status: StatusCode) -> Response {
    ocs(uri, status, "", Value::Null)
}

async fn profile(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    Language(language): Language,
    uri: Uri,
    Path(uid): Path<String>,
) -> Response {
    let Some(seen) = look(&state, user.id, &uid).await else {
        return refused(&uri, StatusCode::NOT_FOUND);
    };
    let p = &seen.profile;
    if !p.is_on() {
        return refused(&uri, StatusCode::BAD_REQUEST);
    }
    let viewer = Viewer::of(user.id, seen.id);
    let said = |field: &str| {
        let value = p.value(field);
        (!value.is_empty() && p.shows(field, viewer)).then_some(value)
    };
    let actions: Vec<Value> = links(p, seen.email.as_deref(), viewer, language)
        .into_iter()
        .map(|l| {
            json!({
                "id": l.id,
                "icon": icon(&state, l.icon),
                "title": l.title,
                "target": l.target,
            })
        })
        .collect();
    let answer = json!({
        "userId": seen.uid,
        "address": said("address"),
        "biography": said("biography"),
        "displayname": p.shows("displayname", viewer).then_some(&*seen.name),
        "headline": said("headline"),
        "isUserAvatarVisible": p.shows("avatar", viewer),
        "organisation": said("organisation"),
        "pronouns": said("pronouns"),
        "role": said("role"),
        "actions": actions,
        "timezone": p.zone().name(),
        "timezoneOffset": p.clock(),
    });
    ocs(&uri, StatusCode::OK, "", answer)
}

/// Nextcloud asks for the login password here, and everyone at this door
/// came with an app password. Enoiko's own page changes it.
async fn set_visibility(uri: Uri) -> Response {
    ocs_error(
        &uri,
        StatusCode::FORBIDDEN,
        "Password confirmation is required",
    )
}

/// What a client shows at a name.
async fn card(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    Language(language): Language,
    uri: Uri,
    Path(uid): Path<String>,
) -> Response {
    let Some(seen) = look(&state, user.id, &uid).await else {
        return ocs_error(&uri, StatusCode::NOT_FOUND, "");
    };
    let mine = match state.db_pool.as_deref() {
        Some(pool) => Profile::load(pool, user.id).await.unwrap_or_default(),
        None => Profile::default(),
    };
    let viewer = Viewer::of(user.id, seen.id);
    let mut actions = Vec::new();
    if seen.profile.is_on() {
        actions.push(json!({
            "title": phrase(language, "View profile"),
            "icon": icon(&state, "profile"),
            "hyperlink": format!("{}/u/{}", state.core.config.base_url(),
                urlencoding::encode(&seen.uid)),
            "appId": "profile",
        }));
    }
    let clock = seen.profile.clock();
    let now = chrono::Utc::now() + Duration::seconds(clock.into());
    actions.push(json!({
        "title": format!("{} • {}", time_of_day(language, now.time()), apart(language, clock - mine.clock())),
        "icon": icon(&state, "recent"),
        "hyperlink": "#",
        "appId": "timezone",
    }));
    if let Some(email) = seen.email.filter(|_| seen.profile.shows("email", viewer)) {
        actions.push(json!({
            "title": email,
            "icon": icon(&state, "mail"),
            "hyperlink": format!("mailto:{email}"),
            "appId": "email",
        }));
    }
    let answer = json!({ "userId": seen.uid, "displayName": seen.name, "actions": actions });
    ocs(&uri, StatusCode::OK, "", answer)
}

/// How far a clock is from the reader's.
fn apart(language: &str, seconds: i32) -> String {
    let minutes = seconds.abs() / 60;
    let (h, m) = (minutes / 60, minutes % 60);
    let words = match (h, m, seconds < 0) {
        (0, 0, _) => "same time",
        (0, _, false) => "{m}m ahead",
        (0, _, true) => "{m}m behind",
        (_, 0, false) => "{h}h ahead",
        (_, 0, true) => "{h}h behind",
        (_, _, false) => "{h}h{m}m ahead",
        (_, _, true) => "{h}h{m}m behind",
    };
    phrase(language, words)
        .replace("{h}", &h.to_string())
        .replace("{m}", &m.to_string())
}

/// The fields of an account by its uid: one's own, or anyone's for an
/// administrator.
async fn fields_of(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Path(uid): Path<String>,
    uri: Uri,
) -> Response {
    let Some(pool) = state.db_pool.as_deref() else {
        return provisioning::fail(&uri, 996, "");
    };
    let target = match provisioning::account(pool, &uid).await {
        Ok(a) => a,
        Err(e) => {
            tracing::error!(target: "oxicloud::nc", "fields of an account: {e}");
            return provisioning::fail(&uri, 996, "");
        }
    };
    let caller_admin = auth.kind.role().at_least(UserRole::Admin);
    if !target.is_some_and(|a| a.id == auth.id || caller_admin) {
        tracing::info!(
            target: "audit",
            event = "nc_provisioning.rejected",
            reason = "not_own_fields",
            caller_id = %auth.id,
            "👮🏻‍♂️ field list of another account refused (answered as not found)",
        );
        return provisioning::fail(&uri, 998, "");
    }
    fields(uri).await
}

async fn fields(uri: Uri) -> Response {
    let names = json!([
        "address",
        "biography",
        "birthdate",
        "displayname",
        "email",
        "fediverse",
        "headline",
        "organisation",
        "phone",
        "profile_enabled",
        "pronouns",
        "role",
        "twitter",
        "bluesky",
        "website",
        "additional_mail",
    ]);
    ocs(&uri, StatusCode::OK, "", names).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clocks_are_compared_in_the_references_words() {
        for (seconds, words) in [
            (0, "same time"),
            (3600, "1h ahead"),
            (-5 * 3600, "5h behind"),
            (19_800, "5h30m ahead"),
            (-34_200, "9h30m behind"),
        ] {
            assert_eq!(apart("en", seconds), words);
        }
        assert_eq!(apart("de", 19_800), "5 h30m voraus");
        assert_eq!(apart("zh_TW", -1800), "落後 30分鐘");
    }
}
