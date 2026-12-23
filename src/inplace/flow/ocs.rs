//! Nextcloud's API for the rules:
//! `/ocs/v{1,2}.php/apps/workflowengine/api/v1/workflows/{global,user}`.
//!
//! `global` is for administrators. Changes need a confirmed password on
//! Nextcloud, so an app password reads and does not write; an
//! administrator's login password opens the door the provisioning API has
//! (`admin_password`). A user's own rules are changed on Enoiko's page.

use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::{Path, Request, State};
use axum::http::{Method, StatusCode, Uri};
use axum::middleware::{self, Next};
use axum::response::Response;
use axum::routing::{get, put};
use axum::{Router, response::IntoResponse};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::PgPool;

use super::rule::Check;
use super::store::{self, Action, Draft, Rule, Scope as Whose};
use crate::application::ports::scope_ports::{Access, Condition, MinRole, Op, Scope};
use crate::application::services::scope_table::{PolicyRegistry, Site};
use crate::common::di::AppState;
use crate::domain::entities::user::UserRole;
use crate::inplace::nc_uid;
use crate::inplace::provisioning::door;
use crate::inplace::shares::{ocs, ocs_error};
use crate::interfaces::errors::AppError;
use crate::interfaces::middleware::auth::AuthUser;
use crate::interfaces::middleware::policy::policy_gate_layer;

const OPERATION: &str = "OCA\\FilesAutomatedTagging\\Operation";
const SCRIPT: &str = "OCA\\WorkflowScript\\Operation";
const ENTITY: &str = "OCA\\WorkflowEngine\\Entity\\File";

const GLOBAL_V1: &str = "/ocs/v1.php/apps/workflowengine/api/v1/workflows/global";
const GLOBAL_V2: &str = "/ocs/v2.php/apps/workflowengine/api/v1/workflows/global";
const GLOBAL_ONE_V1: &str = "/ocs/v1.php/apps/workflowengine/api/v1/workflows/global/{id}";
const GLOBAL_ONE_V2: &str = "/ocs/v2.php/apps/workflowengine/api/v1/workflows/global/{id}";
const USER_V1: &str = "/ocs/v1.php/apps/workflowengine/api/v1/workflows/user";
const USER_V2: &str = "/ocs/v2.php/apps/workflowengine/api/v1/workflows/user";
const USER_ONE_V1: &str = "/ocs/v1.php/apps/workflowengine/api/v1/workflows/user/{id}";
const USER_ONE_V2: &str = "/ocs/v2.php/apps/workflowengine/api/v1/workflows/user/{id}";

const COLLECTIONS: [(&str, bool); 4] = [
    (GLOBAL_V1, true),
    (GLOBAL_V2, true),
    (USER_V1, false),
    (USER_V2, false),
];
const ONES: [(&str, bool); 4] = [
    (GLOBAL_ONE_V1, true),
    (GLOBAL_ONE_V2, true),
    (USER_ONE_V1, false),
    (USER_ONE_V2, false),
];

pub fn routes(state: Arc<AppState>) -> Router<Arc<AppState>> {
    let mut inner = Router::new();
    for (path, _) in COLLECTIONS {
        inner = inner.route(path, get(list).post(create));
    }
    for (path, _) in ONES {
        inner = inner.route(path, put(update).get(list_type).delete(remove));
    }
    inner
        .route_layer(middleware::from_fn_with_state(
            state.clone(),
            policy_gate_layer,
        ))
        .layer(middleware::from_fn(refusal))
        .layer(middleware::from_fn_with_state(state, door))
}

fn policies() -> impl Iterator<Item = (&'static str, &'static str, bool)> {
    let of = |methods: &'static [&'static str]| {
        move |(path, global): (&'static str, bool)| methods.iter().map(move |m| (*m, path, global))
    };
    COLLECTIONS
        .into_iter()
        .flat_map(of(&["GET", "POST"]))
        .chain(ONES.into_iter().flat_map(of(&["GET", "PUT", "DELETE"])))
}

/// As in the provisioning API: an administrator's app password reads, and
/// changes need an area no app password carries.
pub fn declare_policies(reg: &mut PolicyRegistry) {
    for (method, path, global) in policies() {
        let area = match (method, global) {
            ("GET", true) => (Scope::Sharing, Access::ReadOnly),
            ("GET", false) => (Scope::Files, Access::ReadOnly),
            (_, true) => (Scope::Admin, Access::ReadWrite),
            (_, false) => (Scope::Security, Access::ReadWrite),
        };
        let mut conds = vec![Condition::scope(area.0, area.1)];
        if global {
            conds.push(Condition::role(MinRole::Admin));
        }
        reg.declare(Site::Exact(Op::Rest(method, path)), conds);
    }
}

pub fn non_spec_ops() -> Vec<Op> {
    policies().map(|(m, p, _)| Op::Rest(m, p)).collect()
}

/// Marks an answer from below the gate, which [`refusal`] leaves alone.
#[derive(Clone, Copy)]
struct Answered;

fn answered(mut r: Response) -> Response {
    r.extensions_mut().insert(Answered);
    r
}

/// The gate's refusals in Nextcloud's words.
async fn refusal(auth: AuthUser, req: Request, next: Next) -> Response {
    let (uri, method) = (req.uri().clone(), req.method().clone());
    let r = next.run(req).await;
    if r.status() != StatusCode::FORBIDDEN || r.extensions().get::<Answered>().is_some() {
        return r;
    }
    let admin = auth.kind.role().at_least(UserRole::Admin);
    let message = if whose(&uri, &auth) == Whose::Everyone && !admin {
        "Logged in account must be an admin"
    } else if method == Method::GET {
        "This credential was not issued for this area"
    } else {
        "Password confirmation is required"
    };
    ocs_error(&uri, StatusCode::FORBIDDEN, message)
}

fn whose(uri: &Uri, caller: &AuthUser) -> Whose {
    if uri.path().contains("/workflows/global") {
        Whose::Everyone
    } else {
        Whose::User(caller.id)
    }
}

fn pool(state: &AppState) -> Result<&PgPool, AppError> {
    state
        .db_pool
        .as_deref()
        .ok_or_else(|| AppError::internal_error("no database"))
}

fn answer(uri: &Uri, result: Result<Value, AppError>) -> Response {
    answered(match result {
        Ok(data) => ocs(uri, StatusCode::OK, "OK", data),
        Err(e) if e.status_code.is_client_error() => ocs_error(uri, e.status_code, &e.message),
        Err(e) => e.into_response(),
    })
}

/// A rule as Nextcloud shows it.
fn shown(r: &Rule) -> Value {
    let (class, operation) = match &r.command {
        Some(command) => (SCRIPT, command.clone()),
        None => {
            let tags: Vec<String> = r.tags.iter().map(i64::to_string).collect();
            (OPERATION, tags.join(","))
        }
    };
    json!({
        "id": r.id,
        "class": class,
        "name": r.name,
        "checks": r.checks.0,
        "operation": operation,
        "entity": ENTITY,
        "events": r.events,
    })
}

async fn listed(state: &AppState, uri: &Uri, caller: &AuthUser) -> Result<Vec<Value>, AppError> {
    let whose = whose(uri, caller);
    let actor = match whose {
        Whose::Everyone => "".into(),
        Whose::User(_) => nc_uid::resolve(Some(pool(state)?), caller.id, &caller.username).await,
    };
    let rules = store::list(pool(state)?, whose).await?;
    Ok(rules
        .iter()
        .map(|r| {
            let mut v = shown(r);
            v["scope_type"] = json!(i32::from(whose != Whose::Everyone));
            v["scope_actor_id"] = json!(&*actor);
            v
        })
        .collect())
}

async fn list(State(state): State<Arc<AppState>>, caller: AuthUser, uri: Uri) -> Response {
    let all = listed(&state, &uri, &caller).await.map(|rules| {
        if rules.is_empty() {
            return json!([]);
        }
        let mut by_class = serde_json::Map::new();
        for r in rules {
            let class = r["class"].as_str().unwrap_or_default().to_owned();
            let of_class = by_class.entry(class).or_insert_with(|| json!([]));
            of_class
                .as_array_mut()
                .into_iter()
                .for_each(|a| a.push(r.clone()));
        }
        Value::Object(by_class)
    });
    answer(&uri, all)
}

/// `GET …/global/{class}`: the rules of one kind of action. Of an
/// unknown one there are none.
async fn list_type(
    State(state): State<Arc<AppState>>,
    caller: AuthUser,
    Path(class): Path<String>,
    uri: Uri,
) -> Response {
    let class = class.trim_start_matches('\\');
    let rules = listed(&state, &uri, &caller).await.map(|mut rules| {
        rules.retain(|r| r["class"] == class);
        rules
    });
    answer(&uri, rules.map(Value::from))
}

#[derive(Deserialize)]
struct Body {
    class: String,
    name: String,
    checks: Vec<Check>,
    operation: String,
    entity: String,
    #[serde(default)]
    events: Vec<String>,
}

fn draft(body: &[u8]) -> Result<Draft, AppError> {
    let b: Body = serde_json::from_slice(body)
        .map_err(|e| AppError::bad_request(format!("invalid rule: {e}")))?;
    let class = |given: &str, known: &str| given.trim_start_matches('\\') == known;
    if class(&b.class, SCRIPT) {
        return Ok(Draft {
            name: b.name,
            checks: b.checks,
            action: Action::Run(b.operation),
            events: b.events,
        });
    }
    if !class(&b.class, OPERATION) {
        return Err(AppError::bad_request("The given operation does not exist"));
    }
    if !class(&b.entity, ENTITY) {
        return Err(AppError::bad_request("The given entity does not exist"));
    }
    if b.operation.is_empty() {
        return Err(AppError::bad_request("No tags given"));
    }
    let tags: Result<_, _> = b.operation.split(',').map(str::parse).collect();
    Ok(Draft {
        name: b.name,
        checks: b.checks,
        action: Action::Tag(
            tags.map_err(|_| AppError::bad_request("At least one of the given tags is invalid"))?,
        ),
        events: b.events,
    })
}

async fn create(
    State(state): State<Arc<AppState>>,
    caller: AuthUser,
    uri: Uri,
    body: Bytes,
) -> Response {
    answer(&uri, put_rule(&state, &caller, &uri, None, &body).await)
}

async fn update(
    State(state): State<Arc<AppState>>,
    caller: AuthUser,
    Path(id): Path<String>,
    uri: Uri,
    body: Bytes,
) -> Response {
    // No number is no rule.
    let id = id.parse().unwrap_or(0);
    answer(&uri, put_rule(&state, &caller, &uri, Some(id), &body).await)
}

async fn put_rule(
    state: &AppState,
    caller: &AuthUser,
    uri: &Uri,
    id: Option<i64>,
    body: &[u8],
) -> Result<Value, AppError> {
    let whose = whose(uri, caller);
    let rule = store::save(pool(state)?, caller.id, whose, id, draft(body)?).await?;
    Ok(shown(&rule))
}

async fn remove(
    State(state): State<Arc<AppState>>,
    caller: AuthUser,
    Path(id): Path<String>,
    uri: Uri,
) -> Response {
    let gone = match pool(&state) {
        Ok(pool) => {
            store::delete(
                pool,
                caller.id,
                whose(&uri, &caller),
                id.parse().unwrap_or(0),
            )
            .await
        }
        Err(e) => Err(e),
    };
    answer(&uri, gone.map(|()| json!(true)))
}
