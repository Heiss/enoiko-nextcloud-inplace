//! The profile on Enoiko's own pages: `/api/profile` for one's own, with
//! everything about every field, `/api/profile/<uid>` for what someone
//! shows to people with an account, `/api/public-profile/<uid>` for what they
//! show to everybody.

use std::sync::Arc;

use axum::Json;
use axum::extract::{Path, Request, State};
use axum::http::StatusCode;
use axum::middleware::Next;
use axum::response::Response;
use serde::{Deserialize, Serialize};
use sqlx::PgPool;
use utoipa::ToSchema;

use super::{
    Change, FIELDS, Profile, Viewer, Visibility, cleaned, field_of, links, ocs, save, scope_of,
};
use crate::application::ports::scope_ports::{Condition, MinRole, Scope};
use crate::common::di::AppState;
use crate::interfaces::api::policy_router::{GatedRouter, get, put};
use crate::interfaces::errors::AppError;
use crate::interfaces::middleware::auth::AuthUser;
use crate::interfaces::middleware::rate_limit::{
    RateLimiter, extract_client_ip, too_many_requests,
};

/// Seam (routes.rs): nested at `/api/profile`.
pub fn routes() -> GatedRouter<Arc<AppState>> {
    let own = || {
        [
            Condition::scope_by_verb(Scope::Account),
            Condition::role(MinRole::Internal),
        ]
    };
    let others = [
        Condition::scope_by_verb(Scope::Sharing),
        Condition::role(MinRole::Internal),
    ];
    GatedRouter::new()
        .route("/", get(get_own_profile).policy(own()))
        .route("/", put(update_own_profile).policy(own()))
        .route("/{uid}", get(get_profile).policy(others))
}

/// Seam (routes.rs): nested at `/api/public-profile`, for visitors. Asking
/// for one name after the other is slowed down, as looking up accounts is.
pub fn public_routes(state: &AppState) -> GatedRouter<Arc<AppState>> {
    let limits = &state.core.config.auth.rate_limit;
    let limiter = Arc::new(RateLimiter::new(
        limits.user_profile_max_requests,
        limits.user_profile_window_secs,
        100_000,
    ));
    GatedRouter::new().route(
        "/{uid}",
        get(get_public_profile)
            .policy([Condition::public(), Condition::scopeless()])
            .layer(axum::middleware::from_fn_with_state(limiter, limit)),
    )
}

async fn limit(State(limiter): State<Arc<RateLimiter>>, req: Request, next: Next) -> Response {
    let ip = extract_client_ip(&req);
    if limiter.check_and_increment(&ip).is_err() {
        tracing::warn!(ip = %ip, endpoint = "public-profile", "Rate limit exceeded");
        return too_many_requests(limiter.retry_after());
    }
    next.run(req).await
}

/// A field of one's own profile.
#[derive(Debug, Serialize, ToSchema)]
pub struct ProfileFieldDto {
    /// `phone`, `address`, `website`, …; `profile_enabled` is `1` or `0`.
    pub name: String,
    pub value: String,
    /// How far it may travel: `v2-private`, `v2-local`, `v2-federated` or
    /// `v2-published`.
    pub scope: String,
    /// Who sees it on the profile page; missing where the page has no such
    /// field.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(value_type = Visibility, required = false)]
    pub visibility: Option<Visibility>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct OwnProfileDto {
    /// The name in the address of the page.
    pub uid: String,
    /// Whether this server has profile pages.
    pub pages: bool,
    pub fields: Vec<ProfileFieldDto>,
}

/// What to change of a field; what is missing stays.
#[derive(Debug, Deserialize, ToSchema)]
pub struct ChangeProfileFieldDto {
    pub name: String,
    #[serde(default)]
    pub value: Option<String>,
    #[serde(default)]
    pub scope: Option<String>,
    #[serde(default)]
    #[schema(value_type = Visibility, required = false)]
    pub visibility: Option<Visibility>,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct UpdateProfileFieldsDto {
    pub fields: Vec<ChangeProfileFieldDto>,
}

/// A way to reach someone.
#[derive(Debug, Serialize, ToSchema)]
pub struct ProfileLinkDto {
    /// `email`, `phone`, `website`, `twitter`, `bluesky` or `fediverse`.
    pub id: String,
    /// What it says there.
    pub text: String,
    pub target: String,
}

/// What someone shows of themselves.
#[derive(Debug, Serialize, ToSchema)]
pub struct PublicProfileDto {
    pub uid: String,
    /// Null when hidden.
    pub display_name: Option<String>,
    /// Null when there is none or it is hidden.
    pub image: Option<String>,
    pub pronouns: Option<String>,
    pub organisation: Option<String>,
    pub role: Option<String>,
    pub headline: Option<String>,
    pub biography: Option<String>,
    pub address: Option<String>,
    pub links: Vec<ProfileLinkDto>,
    /// Whether it is the caller's own.
    pub own: bool,
}

fn pool(state: &AppState) -> Result<&PgPool, AppError> {
    state
        .db_pool
        .as_deref()
        .ok_or_else(|| AppError::internal_error("no database"))
}

fn db_error(e: sqlx::Error) -> AppError {
    AppError::internal_error(format!("profile: {e}"))
}

async fn own(state: &AppState, user: &AuthUser) -> Result<OwnProfileDto, AppError> {
    let gone = || AppError::not_found("no such account");
    let seen = ocs::look(state, user.id, &user.username)
        .await
        .ok_or_else(gone)?;
    let fields = FIELDS.iter().map(|f| ProfileFieldDto {
        name: f.name.into(),
        value: match f.name {
            "displayname" => seen.name.to_string(),
            "email" => seen.email.clone().unwrap_or_default(),
            _ => seen.profile.value(f.name).into(),
        },
        scope: seen.profile.scope(f).into(),
        visibility: f.visibility.map(|_| seen.profile.visibility(f)),
    });
    Ok(OwnProfileDto {
        fields: fields.collect(),
        pages: super::on_here(),
        uid: seen.uid,
    })
}

/// One's own profile, everything about it.
#[utoipa::path(
    get,
    path = "/api/profile",
    responses((status = 200, body = OwnProfileDto)),
    tag = "profile"
)]
pub async fn get_own_profile(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
) -> Result<Json<OwnProfileDto>, AppError> {
    own(&state, &user).await.map(Json)
}

/// Change some of one's own profile: all of it, or nothing.
#[utoipa::path(
    put,
    path = "/api/profile",
    request_body = UpdateProfileFieldsDto,
    responses(
        (status = 200, body = OwnProfileDto),
        (status = 400, body = crate::interfaces::errors::ApiErrorBody, description = "A field cannot say that; the message is its name")
    ),
    tag = "profile"
)]
pub async fn update_own_profile(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    Json(body): Json<UpdateProfileFieldsDto>,
) -> Result<Json<OwnProfileDto>, AppError> {
    let mut tx = pool(&state)?.begin().await.map_err(db_error)?;
    let mut renamed = false;
    for change in &body.fields {
        let refused = || AppError::bad_request(change.name.clone());
        let field = field_of(&change.name).ok_or_else(refused)?;
        if let Some(value) = &change.value {
            if field.name == "displayname" {
                let name = value.trim();
                if name.is_empty() || name.chars().count() > 64 {
                    return Err(refused());
                }
                crate::inplace::nc_profile::rename(&mut *tx, user.id, name)
                    .await
                    .map_err(db_error)?;
                renamed = true;
            } else if field.kept {
                let value = cleaned(field.name, value.trim()).ok_or_else(refused)?;
                save(&mut *tx, user.id, field.name, Change::Value(&value))
                    .await
                    .map_err(db_error)?;
            } else {
                // Address and picture change where they always did.
                return Err(refused());
            }
        }
        if let Some(scope) = &change.scope {
            let scope = scope_of(field.name, scope).ok_or_else(refused)?;
            save(&mut *tx, user.id, field.name, Change::Scope(scope))
                .await
                .map_err(db_error)?;
        }
        if let Some(visibility) = change.visibility {
            save(
                &mut *tx,
                user.id,
                field.name,
                Change::Visibility(visibility),
            )
            .await
            .map_err(db_error)?;
        }
    }
    tx.commit().await.map_err(db_error)?;
    if renamed {
        crate::inplace::nc_profile::forget(user.id, &user.username);
    }
    own(&state, &user).await.map(Json)
}

/// What someone shows of themselves. 404 also when they have no profile page.
#[utoipa::path(
    get,
    path = "/api/profile/{uid}",
    params(("uid" = String, Path, description = "The account's name")),
    responses(
        (status = 200, body = PublicProfileDto),
        (status = 404, body = crate::interfaces::errors::ApiErrorBody)
    ),
    tag = "profile"
)]
pub async fn get_profile(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    Path(uid): Path<String>,
) -> Result<Json<PublicProfileDto>, AppError> {
    let seen = ocs::look(&state, user.id, &uid)
        .await
        .filter(|s| s.profile.is_on())
        .ok_or_else(none)?;
    let viewer = Viewer::of(user.id, seen.id);
    Ok(Json(shown(seen, viewer)))
}

/// The same answer whether there is no such account or no page.
fn none() -> AppError {
    AppError::new(StatusCode::NOT_FOUND, "no profile", "NotFound")
}

/// What someone shows to everybody, signed in or not.
#[utoipa::path(
    get,
    path = "/api/public-profile/{uid}",
    params(("uid" = String, Path, description = "The account's name")),
    responses(
        (status = 200, body = PublicProfileDto),
        (status = 404, body = crate::interfaces::errors::ApiErrorBody),
        (status = 429, description = "Too many profiles asked for")
    ),
    tag = "profile"
)]
pub async fn get_public_profile(
    State(state): State<Arc<AppState>>,
    Path(uid): Path<String>,
) -> Result<Json<PublicProfileDto>, AppError> {
    let Some(seen) = ocs::visit(&state, &uid).await else {
        tracing::info!(
            target: "audit",
            event = "nc_profile.rejected",
            reason = "no_public_profile",
            target_uid = %uid,
            "👮🏻‍♂️ profile page refused to a visitor: no such account, or it has no page",
        );
        return Err(none());
    };
    Ok(Json(shown(seen, Viewer::Visitor)))
}

fn shown(seen: ocs::Seen, viewer: Viewer) -> PublicProfileDto {
    let p: &Profile = &seen.profile;
    let said = |field: &str| {
        let value = p.value(field);
        (!value.is_empty() && p.shows(field, viewer)).then(|| value.to_owned())
    };
    let text = |id: &str| match id {
        "email" => seen.email.clone().unwrap_or_default(),
        _ => p.value(id).to_owned(),
    };
    PublicProfileDto {
        display_name: p
            .shows("displayname", viewer)
            .then(|| seen.name.to_string()),
        image: seen.image.clone().filter(|_| p.shows("avatar", viewer)),
        pronouns: said("pronouns"),
        organisation: said("organisation"),
        role: said("role"),
        headline: said("headline"),
        biography: said("biography"),
        address: said("address"),
        links: links(p, seen.email.as_deref(), viewer, "en")
            .into_iter()
            .map(|l| ProfileLinkDto {
                text: text(l.id),
                id: l.id.into(),
                target: l.target,
            })
            .collect(),
        own: viewer == Viewer::Own,
        uid: seen.uid,
    }
}
