//! The rules for Enoiko's own pages: `/api/admin/nextcloud/tag-rules` for
//! everyone's, `/api/tag-rules` for the caller's own.
//!
//! Pages name tags instead of numbering them: a tag that does not exist yet
//! is made when a rule with it is saved.

use std::collections::HashMap;
use std::sync::Arc;

use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use serde::{Deserialize, Serialize};
use sqlx::PgPool;
use utoipa::ToSchema;

use super::rule::{CHECK_PREFIX, Check};
use super::script;
use super::store::{self, ADMIN_GROUP, Action, Draft, Rule, Scope as Whose};
use crate::application::ports::scope_ports::{Condition, MinRole, Scope};
use crate::common::di::AppState;
use crate::domain::entities::subject_group::INTERNAL_GROUP_ID;
use crate::interfaces::api::policy_router::{GatedRouter, delete, get, post, put};
use crate::interfaces::errors::AppError;
use crate::interfaces::middleware::auth::AuthUser;

/// A rule writes tags on files, whoever they came from.
fn own() -> [Condition; 2] {
    [
        Condition::scope_by_verb(Scope::Files),
        Condition::role(MinRole::Internal),
    ]
}

/// Seam (routes.rs): nested at `/api/tag-rules`.
pub fn routes() -> GatedRouter<Arc<AppState>> {
    GatedRouter::new()
        .route("/", get(list_own_tag_rules).policy(own()))
        .route("/", post(create_own_tag_rule).policy(own()))
        .route("/{id}", put(update_own_tag_rule).policy(own()))
        .route("/{id}", delete(delete_own_tag_rule).policy(own()))
}

/// Seam (routes.rs): merged into the admin router, which carries the
/// admin role and scope for everything under it.
pub fn admin_routes() -> GatedRouter<Arc<AppState>> {
    GatedRouter::new()
        .route("/nextcloud/tag-rules", get(list_tag_rules))
        .route("/nextcloud/tag-rules", post(create_tag_rule))
        .route("/nextcloud/tag-rules/{id}", put(update_tag_rule))
        .route("/nextcloud/tag-rules/{id}", delete(delete_tag_rule))
}

/// What a condition looks at.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub enum TagRuleCheckKind {
    FileName,
    FileMimeType,
    FileSize,
    /// A tag of the file or of a folder above it; the value is its name.
    FileSystemTags,
    RequestRemoteAddress,
    RequestTime,
    #[serde(rename = "RequestURL")]
    RequestUrl,
    RequestUserAgent,
    UserGroupMembership,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct TagRuleCheckDto {
    pub kind: TagRuleCheckKind,
    /// `is`, `matches`, `less`, `greater`, `in`, `matchesIPv4` or
    /// `matchesIPv6`, with a leading `!` for the opposite.
    pub operator: String,
    pub value: String,
}

/// What happens to a file. `Deleted` also happens to folders.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub enum TagRuleEvent {
    Created,
    /// Also after `Created`.
    Written,
    /// Or moved.
    Renamed,
    Copied,
    Deleted,
    Tagged,
}

const EVENTS: [(TagRuleEvent, &str); 6] = [
    (TagRuleEvent::Created, script::CREATED),
    (TagRuleEvent::Written, script::WRITTEN),
    (TagRuleEvent::Renamed, script::RENAMED),
    (TagRuleEvent::Copied, script::COPIED),
    (TagRuleEvent::Deleted, script::DELETED),
    (TagRuleEvent::Tagged, script::TAGGED),
];

#[derive(Debug, Serialize, ToSchema)]
pub struct TagRuleDto {
    pub id: i64,
    pub name: String,
    /// All of them have to hold.
    pub checks: Vec<TagRuleCheckDto>,
    /// Names of the tags it sets.
    pub tags: Vec<String>,
    /// What it runs instead of setting tags; null for a rule that tags.
    pub command: Option<String>,
    /// What a command waits for.
    pub events: Vec<TagRuleEvent>,
    /// False when one of its tags was deleted, or the server's operator does
    /// not allow commands: the rule then does nothing
    /// until it is saved again.
    pub active: bool,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct TagRulesDto {
    pub rules: Vec<TagRuleDto>,
    /// Tags to choose from.
    pub tags: Vec<String>,
    /// Groups to choose from: all for an administrator, else the caller's.
    pub groups: Vec<String>,
    /// Whether rules can run commands: only those for everyone, and only if
    /// the server's operator allows it.
    pub commands: bool,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct SaveTagRuleDto {
    #[serde(default)]
    pub name: String,
    pub checks: Vec<TagRuleCheckDto>,
    #[serde(default)]
    pub tags: Vec<String>,
    /// Run this instead of setting tags.
    #[serde(default)]
    pub command: Option<String>,
    #[serde(default)]
    pub events: Vec<TagRuleEvent>,
}

fn pool(state: &AppState) -> Result<&PgPool, AppError> {
    state
        .db_pool
        .as_deref()
        .ok_or_else(|| AppError::internal_error("no database"))
}

fn db_error(e: sqlx::Error) -> AppError {
    AppError::internal_error(format!("tag rules: {e}"))
}

fn class_of(kind: TagRuleCheckKind) -> String {
    let name = serde_json::to_value(kind).unwrap_or_default();
    format!("{CHECK_PREFIX}{}", name.as_str().unwrap_or_default())
}

/// Number and name of every tag `whose` rules may use.
async fn tags(pool: &PgPool, whose: Whose) -> Result<Vec<(i64, String)>, AppError> {
    sqlx::query_as(
        "SELECT id, name FROM inplace.nc_systemtags
          WHERE $1 OR inplace.nc_may_assign_tag(id, $2) ORDER BY LOWER(name)",
    )
    .bind(whose == Whose::Everyone)
    .bind(whose.user())
    .fetch_all(pool)
    .await
    .map_err(db_error)
}

fn dto(rule: Rule, names: &HashMap<i64, String>) -> TagRuleDto {
    let events = rule.event_names();
    let checks = rule.checks.0.into_iter().filter_map(|c| {
        let kind = serde_json::from_value(c.kind().into()).ok()?;
        let value = match kind {
            TagRuleCheckKind::FileSystemTags => c
                .value
                .parse()
                .ok()
                .and_then(|id: i64| names.get(&id).cloned())
                .unwrap_or_default(),
            _ => c.value,
        };
        Some(TagRuleCheckDto {
            kind,
            operator: c.operator,
            value,
        })
    });
    TagRuleDto {
        id: rule.id,
        name: rule.name,
        checks: checks.collect(),
        active: match rule.command {
            Some(_) => script::enabled(),
            None => rule.tags.iter().all(|id| names.contains_key(id)),
        },
        events: EVENTS
            .iter()
            .filter(|(_, name)| events.iter().any(|e| e == name))
            .map(|(event, _)| *event)
            .collect(),
        command: rule.command,
        // A tag deleted since has no name.
        tags: rule
            .tags
            .iter()
            .filter_map(|id| names.get(id).cloned())
            .collect(),
    }
}

async fn listed(
    state: &AppState,
    caller: &AuthUser,
    whose: Whose,
) -> Result<TagRulesDto, AppError> {
    let pool = pool(state)?;
    let tags = tags(pool, whose).await?;
    let mut groups: Vec<String> = sqlx::query_scalar(
        "SELECT g.name::text FROM auth.subject_groups g
          WHERE g.id <> $1 AND ($2 OR EXISTS (
                SELECT 1 FROM auth.subject_group_members m
                 WHERE m.group_id = g.id AND m.member_user_id = $3))
          ORDER BY LOWER(g.name::text)",
    )
    .bind(INTERNAL_GROUP_ID)
    .bind(whose == Whose::Everyone)
    .bind(caller.id)
    .fetch_all(pool)
    .await
    .map_err(db_error)?;
    if whose == Whose::Everyone && !groups.iter().any(|g| g == ADMIN_GROUP) {
        groups.insert(0, ADMIN_GROUP.to_owned());
    }
    let rules = store::list(pool, whose).await?;
    let names = tags.iter().cloned().collect();
    Ok(TagRulesDto {
        rules: rules.into_iter().map(|r| dto(r, &names)).collect(),
        tags: tags.into_iter().map(|(_, name)| name).collect(),
        groups,
        commands: whose == Whose::Everyone && script::enabled(),
    })
}

async fn save(
    state: &AppState,
    caller: &AuthUser,
    whose: Whose,
    id: Option<i64>,
    body: SaveTagRuleDto,
) -> Result<TagRuleDto, AppError> {
    let pool = pool(state)?;
    let known = tags(pool, whose).await?;
    let number = |name: &str| {
        known
            .iter()
            .find(|(_, n)| n.to_lowercase() == name.to_lowercase())
            .map(|(id, _)| *id)
    };
    let checks: Vec<Check> = body
        .checks
        .into_iter()
        .map(|c| Check {
            class: class_of(c.kind),
            operator: c.operator,
            value: match c.kind {
                TagRuleCheckKind::FileSystemTags => {
                    number(c.value.trim()).map_or_else(String::new, |id| id.to_string())
                }
                _ => c.value,
            },
        })
        .collect();
    // Before a tag is made for a rule that is refused anyway.
    for c in &checks {
        c.compile().map_err(AppError::bad_request)?;
    }
    let mut ids = Vec::new();
    let set = if body.command.is_none() {
        &body.tags[..]
    } else {
        &[]
    };
    for name in set.iter().map(|n| n.trim()).filter(|n| !n.is_empty()) {
        let id = match number(name) {
            Some(id) => id,
            None => make_tag(pool, name).await?,
        };
        if !ids.contains(&id) {
            ids.push(id);
        }
    }
    let events = EVENTS
        .iter()
        .filter(|(event, _)| body.events.contains(event))
        .map(|(_, name)| (*name).to_owned())
        .collect();
    let (action, events) = match body.command {
        Some(command) => (Action::Run(command.trim().to_owned()), events),
        None => (Action::Tag(ids), Vec::new()),
    };
    let draft = Draft {
        name: body.name.trim().to_owned(),
        checks,
        action,
        events,
    };
    let rule = store::save(pool, caller.id, whose, id, draft).await?;
    let names = tags(pool, whose).await?.into_iter().collect();
    Ok(dto(rule, &names))
}

/// A new tag that everyone sees and may assign. One of that name the
/// caller may not use exists already, then.
async fn make_tag(pool: &PgPool, name: &str) -> Result<i64, AppError> {
    if name.chars().count() > 64 {
        return Err(AppError::bad_request("The tag name is too long"));
    }
    sqlx::query_scalar(
        "INSERT INTO inplace.nc_systemtags (name) VALUES ($1)
         ON CONFLICT (LOWER(name)) DO NOTHING RETURNING id",
    )
    .bind(name)
    .fetch_optional(pool)
    .await
    .map_err(db_error)?
    .ok_or_else(|| AppError::bad_request("At least one of the given tags is invalid"))
}

async fn removed(
    state: &AppState,
    caller: &AuthUser,
    whose: Whose,
    id: i64,
) -> Result<StatusCode, AppError> {
    store::delete(pool(state)?, caller.id, whose, id).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// GET /api/admin/nextcloud/tag-rules: the rules for everyone.
#[utoipa::path(
    get,
    path = "/api/admin/nextcloud/tag-rules",
    responses((status = 200, description = "The rules, and the tags and groups to choose from", body = TagRulesDto)),
    tag = "admin"
)]
pub async fn list_tag_rules(
    State(state): State<Arc<AppState>>,
    caller: AuthUser,
) -> Result<Json<TagRulesDto>, AppError> {
    listed(&state, &caller, Whose::Everyone).await.map(Json)
}

/// POST /api/admin/nextcloud/tag-rules
#[utoipa::path(
    post,
    path = "/api/admin/nextcloud/tag-rules",
    request_body = SaveTagRuleDto,
    responses(
        (status = 201, description = "The new rule", body = TagRuleDto),
        (status = 400, description = "A condition or tag is not valid", body = crate::interfaces::errors::ApiErrorBody),
    ),
    tag = "admin"
)]
pub async fn create_tag_rule(
    State(state): State<Arc<AppState>>,
    caller: AuthUser,
    Json(body): Json<SaveTagRuleDto>,
) -> Result<(StatusCode, Json<TagRuleDto>), AppError> {
    let rule = save(&state, &caller, Whose::Everyone, None, body).await?;
    Ok((StatusCode::CREATED, Json(rule)))
}

/// PUT /api/admin/nextcloud/tag-rules/{id}
#[utoipa::path(
    put,
    path = "/api/admin/nextcloud/tag-rules/{id}",
    params(("id" = i64, Path, description = "The rule")),
    request_body = SaveTagRuleDto,
    responses(
        (status = 200, description = "The rule as it is now", body = TagRuleDto),
        (status = 400, description = "A condition or tag is not valid", body = crate::interfaces::errors::ApiErrorBody),
        (status = 403, description = "No such rule here", body = crate::interfaces::errors::ApiErrorBody),
    ),
    tag = "admin"
)]
pub async fn update_tag_rule(
    State(state): State<Arc<AppState>>,
    caller: AuthUser,
    Path(id): Path<i64>,
    Json(body): Json<SaveTagRuleDto>,
) -> Result<Json<TagRuleDto>, AppError> {
    save(&state, &caller, Whose::Everyone, Some(id), body)
        .await
        .map(Json)
}

/// DELETE /api/admin/nextcloud/tag-rules/{id}: tags it has set stay.
#[utoipa::path(
    delete,
    path = "/api/admin/nextcloud/tag-rules/{id}",
    params(("id" = i64, Path, description = "The rule")),
    responses(
        (status = 204, description = "Rule deleted"),
        (status = 403, description = "No such rule here", body = crate::interfaces::errors::ApiErrorBody),
    ),
    tag = "admin"
)]
pub async fn delete_tag_rule(
    State(state): State<Arc<AppState>>,
    caller: AuthUser,
    Path(id): Path<i64>,
) -> Result<StatusCode, AppError> {
    removed(&state, &caller, Whose::Everyone, id).await
}

/// GET /api/tag-rules: the caller's own rules.
#[utoipa::path(
    get,
    path = "/api/tag-rules",
    responses((status = 200, description = "The rules, and the tags and groups to choose from", body = TagRulesDto)),
    tag = "files"
)]
pub async fn list_own_tag_rules(
    State(state): State<Arc<AppState>>,
    caller: AuthUser,
) -> Result<Json<TagRulesDto>, AppError> {
    listed(&state, &caller, Whose::User(caller.id))
        .await
        .map(Json)
}

/// POST /api/tag-rules
#[utoipa::path(
    post,
    path = "/api/tag-rules",
    request_body = SaveTagRuleDto,
    responses(
        (status = 201, description = "The new rule", body = TagRuleDto),
        (status = 400, description = "A condition or tag is not valid", body = crate::interfaces::errors::ApiErrorBody),
    ),
    tag = "files"
)]
pub async fn create_own_tag_rule(
    State(state): State<Arc<AppState>>,
    caller: AuthUser,
    Json(body): Json<SaveTagRuleDto>,
) -> Result<(StatusCode, Json<TagRuleDto>), AppError> {
    let rule = save(&state, &caller, Whose::User(caller.id), None, body).await?;
    Ok((StatusCode::CREATED, Json(rule)))
}

/// PUT /api/tag-rules/{id}
#[utoipa::path(
    put,
    path = "/api/tag-rules/{id}",
    params(("id" = i64, Path, description = "The rule")),
    request_body = SaveTagRuleDto,
    responses(
        (status = 200, description = "The rule as it is now", body = TagRuleDto),
        (status = 400, description = "A condition or tag is not valid", body = crate::interfaces::errors::ApiErrorBody),
        (status = 403, description = "No such rule here", body = crate::interfaces::errors::ApiErrorBody),
    ),
    tag = "files"
)]
pub async fn update_own_tag_rule(
    State(state): State<Arc<AppState>>,
    caller: AuthUser,
    Path(id): Path<i64>,
    Json(body): Json<SaveTagRuleDto>,
) -> Result<Json<TagRuleDto>, AppError> {
    save(&state, &caller, Whose::User(caller.id), Some(id), body)
        .await
        .map(Json)
}

/// DELETE /api/tag-rules/{id}: tags it has set stay.
#[utoipa::path(
    delete,
    path = "/api/tag-rules/{id}",
    params(("id" = i64, Path, description = "The rule")),
    responses(
        (status = 204, description = "Rule deleted"),
        (status = 403, description = "No such rule here", body = crate::interfaces::errors::ApiErrorBody),
    ),
    tag = "files"
)]
pub async fn delete_own_tag_rule(
    State(state): State<Arc<AppState>>,
    caller: AuthUser,
    Path(id): Path<i64>,
) -> Result<StatusCode, AppError> {
    removed(&state, &caller, Whose::User(caller.id), id).await
}
