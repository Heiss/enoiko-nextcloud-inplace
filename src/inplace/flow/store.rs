//! The rules in the database, and who may change which.

use sqlx::PgPool;
use sqlx::types::Json;
use uuid::Uuid;

use super::context;
use super::rule::Check;
use super::script;
use crate::interfaces::errors::AppError;

/// Nextcloud's group of administrators, a role here.
pub const ADMIN_GROUP: &str = "admin";

/// Whose rules: everyone's, which an administrator keeps, or one user's own.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scope {
    Everyone,
    User(Uuid),
}

impl Scope {
    pub(super) fn user(self) -> Option<Uuid> {
        match self {
            Scope::Everyone => None,
            Scope::User(id) => Some(id),
        }
    }
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct Rule {
    pub id: i64,
    pub user_id: Option<Uuid>,
    pub name: String,
    pub checks: Json<Vec<Check>>,
    pub tags: Vec<i64>,
    pub events: serde_json::Value,
    /// What it runs, instead of setting tags.
    pub command: Option<String>,
}

impl Rule {
    pub fn event_names(&self) -> Vec<String> {
        serde_json::from_value(self.events.clone()).unwrap_or_default()
    }
}

/// A rule as it is to be stored.
#[derive(Debug)]
pub struct Draft {
    pub name: String,
    pub checks: Vec<Check>,
    pub action: Action,
    pub events: Vec<String>,
}

#[derive(Debug)]
pub enum Action {
    Tag(Vec<i64>),
    Run(String),
}

const COLUMNS: &str = "id, user_id, name, checks, tags, events, command";

fn db_error(e: sqlx::Error) -> AppError {
    AppError::internal_error(format!("tag rules: {e}"))
}

pub(super) async fn all<'e>(db: impl sqlx::PgExecutor<'e>) -> sqlx::Result<Vec<Rule>> {
    sqlx::query_as(&format!(
        "SELECT {COLUMNS} FROM inplace.nc_flow_rules ORDER BY id"
    ))
    .fetch_all(db)
    .await
}

pub async fn list(pool: &PgPool, scope: Scope) -> Result<Vec<Rule>, AppError> {
    sqlx::query_as(&format!(
        "SELECT {COLUMNS} FROM inplace.nc_flow_rules
          WHERE user_id IS NOT DISTINCT FROM $1 ORDER BY id"
    ))
    .bind(scope.user())
    .fetch_all(pool)
    .await
    .map_err(db_error)
}

/// Store a new rule, or in place of the rule `id` of the same scope.
pub async fn save(
    pool: &PgPool,
    caller: Uuid,
    scope: Scope,
    id: Option<i64>,
    draft: Draft,
) -> Result<Rule, AppError> {
    check(pool, scope, &draft).await?;
    let (tags, command) = match draft.action {
        Action::Tag(tags) => (tags, None),
        Action::Run(command) => (Vec::new(), Some(command)),
    };
    let saved: Option<Rule> = sqlx::query_as(&match id {
        None => format!(
            "INSERT INTO inplace.nc_flow_rules (user_id, name, checks, tags, events, command)
             SELECT $1, $2, $3, $4, $5, $7 WHERE $6::bigint IS NULL RETURNING {COLUMNS}"
        ),
        Some(_) => format!(
            "UPDATE inplace.nc_flow_rules SET name = $2, checks = $3, tags = $4, events = $5, command = $7
              WHERE id = $6 AND user_id IS NOT DISTINCT FROM $1 RETURNING {COLUMNS}"
        ),
    })
    .bind(scope.user())
    .bind(&draft.name)
    .bind(Json(&draft.checks))
    .bind(&tags)
    .bind(Json(&draft.events))
    .bind(id)
    .bind(&command)
    .fetch_optional(pool)
    .await
    .map_err(db_error)?;
    let saved = saved.ok_or_else(not_yours)?;
    if scope == Scope::Everyone {
        tracing::info!(
            target: "audit",
            event = "tag_rule.saved",
            caller_id = %caller,
            rule = saved.id,
            command = saved.command.as_deref(),
            "👮🏻‍♂️ rule for everyone's files saved",
        );
    }
    context::refresh(pool).await.map_err(db_error)?;
    Ok(saved)
}

pub async fn delete(pool: &PgPool, caller: Uuid, scope: Scope, id: i64) -> Result<(), AppError> {
    let gone = sqlx::query(
        "DELETE FROM inplace.nc_flow_rules WHERE id = $2 AND user_id IS NOT DISTINCT FROM $1",
    )
    .bind(scope.user())
    .bind(id)
    .execute(pool)
    .await
    .map_err(db_error)?;
    if gone.rows_affected() == 0 {
        return Err(not_yours());
    }
    if scope == Scope::Everyone {
        tracing::info!(
            target: "audit",
            event = "tag_rule.deleted",
            caller_id = %caller,
            rule = id,
            "👮🏻‍♂️ rule for everyone's files deleted",
        );
    }
    context::refresh(pool).await.map_err(db_error)
}

/// Nextcloud does not tell "none" from "someone else's" either.
fn not_yours() -> AppError {
    AppError::forbidden("Target operation not within scope")
}

/// Everything about a rule that can be wrong, in Nextcloud's words.
async fn check(pool: &PgPool, scope: Scope, draft: &Draft) -> Result<(), AppError> {
    if draft.checks.is_empty() {
        return Err(AppError::bad_request(
            "At least one check needs to be provided",
        ));
    }
    if draft.name.chars().count() > 256 {
        return Err(AppError::bad_request("The provided name is too long"));
    }
    match &draft.action {
        Action::Tag(tags) if tags.is_empty() => {
            return Err(AppError::bad_request("No tags given"));
        }
        Action::Tag(tags) => {
            if !usable(pool, scope, tags).await? {
                return Err(AppError::bad_request(
                    "At least one of the given tags is invalid",
                ));
            }
        }
        Action::Run(command) => {
            if scope != Scope::Everyone || !script::enabled() {
                return Err(AppError::bad_request(
                    "Operation OCA\\WorkflowScript\\Operation is invalid",
                ));
            }
            script::check(command, &draft.events).map_err(AppError::bad_request)?;
        }
    }
    for c in &draft.checks {
        let matcher = c.compile().map_err(AppError::bad_request)?;
        if matcher.needs_tags() {
            let id: i64 = c.value.parse().unwrap_or_default();
            if !visible(pool, scope, id).await? {
                return Err(AppError::bad_request("The given tag id is invalid"));
            }
        }
        if matcher.needs_groups() && !group_exists(pool, &c.value).await? {
            return Err(AppError::bad_request("The given group does not exist"));
        }
    }
    Ok(())
}

/// Whether all of the tags exist, and a user may assign them: a rule must
/// not set what its owner could not.
async fn usable(pool: &PgPool, scope: Scope, tags: &[i64]) -> Result<bool, AppError> {
    sqlx::query_scalar(
        "SELECT NOT EXISTS (
             SELECT 1 FROM unnest($1::bigint[]) AS wanted (id)
              WHERE NOT EXISTS (
                    SELECT 1 FROM inplace.nc_systemtags t
                     WHERE t.id = wanted.id AND ($2 OR inplace.nc_may_assign_tag(t.id, $3))))",
    )
    .bind(tags)
    .bind(scope == Scope::Everyone)
    .bind(scope.user())
    .fetch_one(pool)
    .await
    .map_err(db_error)
}

async fn visible(pool: &PgPool, scope: Scope, tag: i64) -> Result<bool, AppError> {
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM inplace.nc_systemtags
                         WHERE id = $1 AND (user_visible OR $2))",
    )
    .bind(tag)
    .bind(scope == Scope::Everyone)
    .fetch_one(pool)
    .await
    .map_err(db_error)
}

async fn group_exists(pool: &PgPool, name: &str) -> Result<bool, AppError> {
    if name == ADMIN_GROUP {
        return Ok(true);
    }
    sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM auth.subject_groups WHERE name = $1)")
        .bind(name)
        .fetch_one(pool)
        .await
        .map_err(db_error)
}
