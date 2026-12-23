//! Nextcloud's integration_paperless app: send a file to the account's
//! Paperless-ngx. Decision `inplace/docs/decisions/nc-paperless.md`.
//!
//! As Nextcloud 1.0.14 (read and measured):
//!
//! * `PUT /ocs/v2.php/apps/integration_paperless/config` with `url` and
//!   `token` stores both for the caller (400 with an empty body when one
//!   is missing), answering `data: null`;
//! * `POST …/upload/{fileId}` posts the file to
//!   `<url>/api/documents/post_document/` as multipart `document` (file
//!   name, its MIME type) and `title` (the file name), with
//!   `Authorization: Token <token>`. Anything that goes wrong (no such
//!   file, a folder, no configuration, Paperless refusing) is a 500 with
//!   `data: null`;
//! * the server reaches no address on its own network unless the operator
//!   allows it (Nextcloud's `allow_local_remote_servers`, here
//!   `ENOIKO_NEXTCLOUD_ALLOW_LOCAL_REMOTE_SERVERS`), and Paperless usually
//!   is on the own network, so that is the switch an operator sets.
//!
//! The web client has the same through `/api/auth/nextcloud/paperless`.

use std::collections::HashMap;
use std::sync::{Arc, LazyLock};

use axum::{
    Json, Router,
    body::Bytes,
    extract::{Path, State},
    http::{HeaderMap, StatusCode, Uri},
    middleware,
    response::{IntoResponse, Response},
    routing::{post, put},
};
use futures::StreamExt;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::PgPool;
use utoipa::ToSchema;
use uuid::Uuid;

use super::shares::{ocs, params};
use crate::application::ports::file_ports::FileRetrievalUseCase;
use crate::application::ports::scope_ports::{Access, Condition, Op, Scope};
use crate::application::services::scope_table::{PolicyRegistry, Site};
use crate::common::di::AppState;
use crate::domain::services::authorization::Subject;
use crate::interfaces::api::policy_router::{
    GatedRouter, get as gated_get, post as gated_post, put as gated_put,
};
use crate::interfaces::errors::AppError;
use crate::interfaces::middleware::auth::AuthUser;
use crate::interfaces::nextcloud::basic_auth_middleware::basic_auth_middleware;

const CONFIG: &str = "/ocs/v2.php/apps/integration_paperless/config";
const UPLOAD: &str = "/ocs/v2.php/apps/integration_paperless/upload/{file_id}";
const CONFIG_V1: &str = "/ocs/v1.php/apps/integration_paperless/config";
const UPLOAD_V1: &str = "/ocs/v1.php/apps/integration_paperless/upload/{file_id}";

/// Configuring is the account's own setting; sending reads the file.
const POLICIES: [(&str, &str, Scope, Access); 4] = [
    ("PUT", CONFIG, Scope::Files, Access::ReadOnly),
    ("POST", UPLOAD, Scope::Files, Access::ReadOnly),
    ("PUT", CONFIG_V1, Scope::Files, Access::ReadOnly),
    ("POST", UPLOAD_V1, Scope::Files, Access::ReadOnly),
];

pub fn routes(state: Arc<AppState>) -> Router<Arc<AppState>> {
    Router::new()
        .route(CONFIG, put(ocs_config))
        .route(CONFIG_V1, put(ocs_config))
        .route(UPLOAD, post(ocs_upload))
        .route(UPLOAD_V1, post(ocs_upload))
        .route_layer(middleware::from_fn_with_state(
            state.clone(),
            crate::interfaces::middleware::policy::policy_gate_layer,
        ))
        .layer(middleware::from_fn_with_state(state, basic_auth_middleware))
}

pub fn declare_policies(reg: &mut PolicyRegistry) {
    for (method, path, scope, access) in POLICIES {
        reg.declare(
            Site::Exact(Op::Rest(method, path)),
            vec![Condition::scope(scope, access)],
        );
    }
}

pub fn non_spec_ops() -> Vec<Op> {
    POLICIES.iter().map(|(m, p, _, _)| Op::Rest(m, p)).collect()
}

/// Seam (routes.rs): beside app passwords under `/api/auth`.
pub fn api_routes() -> GatedRouter<Arc<AppState>> {
    const FILES_RO: [Condition; 1] = [Condition::scope(Scope::Files, Access::ReadOnly)];
    GatedRouter::new()
        .route(
            "/nextcloud/paperless",
            gated_get(get_paperless).policy(FILES_RO),
        )
        .route(
            "/nextcloud/paperless",
            gated_put(set_paperless).policy(FILES_RO),
        )
        .route(
            "/nextcloud/paperless/send/{file_id}",
            gated_post(send_to_paperless).policy(FILES_RO),
        )
}

// ───────────────────────────── storage ─────────────────────────────

struct Config {
    url: String,
    token: String,
}

fn pool(state: &AppState) -> Result<&PgPool, AppError> {
    state
        .db_pool
        .as_deref()
        .ok_or_else(|| AppError::internal_error("no database"))
}

async fn load(pool: &PgPool, user: Uuid) -> Result<Option<Config>, AppError> {
    let row: Option<(String, String)> =
        sqlx::query_as("SELECT url, token FROM inplace.nc_paperless WHERE user_id = $1")
            .bind(user)
            .fetch_optional(pool)
            .await
            .map_err(|e| AppError::internal_error(format!("paperless config: {e}")))?;
    Ok(row.map(|(url, token)| Config { url, token }))
}

/// Also the importer's (Nextcloud keeps both in the account's preferences).
pub(crate) async fn store(
    pool: &PgPool,
    user: Uuid,
    url: &str,
    token: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO inplace.nc_paperless (user_id, url, token) VALUES ($1, $2, $3)
         ON CONFLICT (user_id) DO UPDATE SET url = EXCLUDED.url, token = EXCLUDED.token",
    )
    .bind(user)
    .bind(url)
    .bind(token)
    .execute(pool)
    .await?;
    Ok(())
}

// ───────────────────────────── sending ─────────────────────────────

/// Nextcloud's `allow_local_remote_servers`.
fn allow_local() -> bool {
    static ALLOWED: LazyLock<bool> = LazyLock::new(|| {
        std::env::var("ENOIKO_NEXTCLOUD_ALLOW_LOCAL_REMOTE_SERVERS")
            .is_ok_and(|v| v == "true" || v == "1")
    });
    *ALLOWED
}

static HTTP: LazyLock<reqwest::Client> = LazyLock::new(|| {
    super::outbound::public_only(allow_local())
        // A redirect could lead to an address the check never saw.
        .redirect(reqwest::redirect::Policy::none())
        .user_agent("Nextcloud-Server-Crawler/35.0.4")
        .connect_timeout(std::time::Duration::from_secs(10))
        // Between two signs of life; a large document may take its time.
        .read_timeout(std::time::Duration::from_secs(120))
        .build()
        .unwrap_or_default()
});

/// Whether the server may send to this address at all. For the importer, whose
/// operator can still change the switch.
pub(crate) fn may_reach(base: &str) -> bool {
    endpoint(base).is_some()
}

/// The endpoint documents go to, or `None` for a URL the server must not
/// reach.
fn endpoint(base: &str) -> Option<reqwest::Url> {
    let url = reqwest::Url::parse(&format!(
        "{}/api/documents/post_document/",
        base.trim_end_matches('/')
    ))
    .ok()?;
    let web = matches!(url.scheme(), "http" | "https");
    (web && super::outbound::host_permitted(&url, allow_local())).then_some(url)
}

/// The multipart framing around the file, as Nextcloud's client sends it.
fn framing(boundary: &str, name: &str, mime: &str) -> (String, String) {
    let quoted = name.replace(['"', '\r', '\n'], "_");
    let head = format!(
        "--{boundary}\r\nContent-Type: {mime}\r\n\
         Content-Disposition: form-data; name=\"document\"; filename=\"{quoted}\"\r\n\r\n"
    );
    let tail = format!(
        "\r\n--{boundary}\r\nContent-Disposition: form-data; name=\"title\"\r\n\r\n\
         {name}\r\n--{boundary}--\r\n"
    );
    (head, tail)
}

/// Send `file_id` to the caller's Paperless. The file is read with the
/// caller's permissions, so nothing they cannot read leaves the server.
async fn send(state: &AppState, user: Uuid, file_id: Uuid) -> Result<(), AppError> {
    let Some(config) = load(pool(state)?, user).await? else {
        return Err(AppError::bad_request("Paperless is not configured"));
    };
    if config.url.is_empty() || config.token.is_empty() {
        return Err(AppError::bad_request("Paperless is not configured"));
    }
    let Some(url) = endpoint(&config.url) else {
        tracing::info!(
            target: "audit",
            event = "paperless.rejected",
            reason = "address_not_allowed",
            caller_id = %user,
            "👮🏻‍♂️ Paperless URL points where the server may not go",
        );
        return Err(AppError::bad_request(
            "The Paperless address is not allowed on this server",
        ));
    };
    let files = &state.applications.file_retrieval_service;
    let id = file_id.to_string();
    let file = files.get_file_with_perms(&id, Subject::User(user)).await?;
    let content = files
        .get_file_stream_with_perms(&id, Subject::User(user))
        .await?;
    let boundary = Uuid::new_v4().simple().to_string();
    let (head, tail) = framing(&boundary, &file.name, &file.mime_type);
    let body = futures::stream::once(async move { Ok(Bytes::from(head)) })
        .chain(Box::into_pin(content))
        .chain(futures::stream::once(async move { Ok(Bytes::from(tail)) }));
    let answer = HTTP
        .post(url)
        .header("Authorization", format!("Token {}", config.token))
        .header(
            "Content-Type",
            format!("multipart/form-data; boundary={boundary}"),
        )
        // reqwest's `stream` feature, on through the dependency tree.
        .body(reqwest::Body::wrap_stream(body))
        .send()
        .await
        .map_err(|e| AppError::internal_error(format!("Paperless unreachable: {e}")))?;
    if !answer.status().is_success() {
        return Err(AppError::internal_error(format!(
            "Paperless answered {}",
            answer.status()
        )));
    }
    Ok(())
}

// ───────────────────────────── OCS ─────────────────────────────────

async fn ocs_config(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let p: HashMap<String, String> = params(&uri, &headers, &body);
    // Nextcloud's controller requires both arguments: 400, empty body.
    let (Some(url), Some(token)) = (p.get("url"), p.get("token")) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let Ok(pool) = pool(&state) else {
        return ocs(&uri, StatusCode::INTERNAL_SERVER_ERROR, "", Value::Null);
    };
    match store(pool, user.id, url.trim(), token.trim()).await {
        Ok(()) => ocs(&uri, StatusCode::OK, "", Value::Null),
        Err(e) => {
            tracing::warn!(target: "oxicloud::inplace", error = %e, "paperless config not stored");
            ocs(&uri, StatusCode::INTERNAL_SERVER_ERROR, "", Value::Null)
        }
    }
}

async fn ocs_upload(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    uri: Uri,
    Path(file_id): Path<String>,
) -> Response {
    let failed = || ocs(&uri, StatusCode::INTERNAL_SERVER_ERROR, "", Value::Null);
    let (Ok(nc_id), Ok(pool)) = (file_id.parse::<i64>(), pool(&state)) else {
        return failed();
    };
    let file = match super::dav::systemtags::find_object(&state, pool, user.id, nc_id).await {
        Ok(Some(super::dav::systemtags::Object::File(id))) => id,
        _ => return failed(),
    };
    match send(&state, user.id, file).await {
        Ok(()) => ocs(&uri, StatusCode::OK, "", Value::Null),
        Err(e) => {
            tracing::warn!(target: "oxicloud::inplace", error = %e.message, "paperless upload failed");
            failed()
        }
    }
}

// ───────────────────────────── web API ─────────────────────────────

#[derive(Debug, Serialize, ToSchema)]
pub struct PaperlessConfigDto {
    /// The Paperless-ngx address; empty when not configured.
    pub url: String,
    /// Whether an API token is stored. The token itself is never sent back.
    pub token_set: bool,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct SetPaperlessConfigDto {
    pub url: String,
    /// A new API token; empty keeps the stored one.
    #[serde(default)]
    pub token: String,
}

/// GET /api/auth/nextcloud/paperless — the caller's Paperless settings.
#[utoipa::path(
    get,
    path = "/api/auth/nextcloud/paperless",
    responses((status = 200, description = "The caller's Paperless settings", body = PaperlessConfigDto)),
    tag = "auth"
)]
pub async fn get_paperless(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
) -> Result<Json<PaperlessConfigDto>, AppError> {
    let config = load(pool(&state)?, user.id).await?;
    Ok(Json(PaperlessConfigDto {
        url: config.as_ref().map(|c| c.url.clone()).unwrap_or_default(),
        token_set: config.is_some_and(|c| !c.token.is_empty()),
    }))
}

/// PUT /api/auth/nextcloud/paperless — set the caller's Paperless.
#[utoipa::path(
    put,
    path = "/api/auth/nextcloud/paperless",
    request_body = SetPaperlessConfigDto,
    responses(
        (status = 200, description = "Stored", body = PaperlessConfigDto),
        (status = 400, description = "Not an http(s) address", body = crate::interfaces::errors::ApiErrorBody),
    ),
    tag = "auth"
)]
pub async fn set_paperless(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    Json(body): Json<SetPaperlessConfigDto>,
) -> Result<Json<PaperlessConfigDto>, AppError> {
    let pool = pool(&state)?;
    let url = body.url.trim();
    if !url.is_empty()
        && !reqwest::Url::parse(url).is_ok_and(|u| matches!(u.scheme(), "http" | "https"))
    {
        return Err(AppError::bad_request("Enter an http or https address"));
    }
    let token = match body.token.trim() {
        "" => load(pool, user.id)
            .await?
            .map(|c| c.token)
            .unwrap_or_default(),
        t => t.to_owned(),
    };
    store(pool, user.id, url, &token)
        .await
        .map_err(|e| AppError::internal_error(format!("paperless config: {e}")))?;
    Ok(Json(PaperlessConfigDto {
        url: url.to_owned(),
        token_set: !token.is_empty(),
    }))
}

/// POST /api/auth/nextcloud/paperless/send/{file_id} — send a file.
#[utoipa::path(
    post,
    path = "/api/auth/nextcloud/paperless/send/{file_id}",
    params(("file_id" = Uuid, Path, description = "The file to send")),
    responses(
        (status = 204, description = "Paperless took the file"),
        (status = 400, description = "Paperless is not configured, or its address is not allowed", body = crate::interfaces::errors::ApiErrorBody),
        (status = 404, description = "No such file", body = crate::interfaces::errors::ApiErrorBody),
        (status = 500, description = "Paperless refused or was unreachable", body = crate::interfaces::errors::ApiErrorBody),
    ),
    tag = "auth"
)]
pub async fn send_to_paperless(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    Path(file_id): Path<Uuid>,
) -> Result<StatusCode, AppError> {
    send(&state, user.id, file_id).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_document_goes_where_nextcloud_sends_it() {
        let u = endpoint("https://paper.example/").unwrap();
        assert_eq!(
            u.as_str(),
            "https://paper.example/api/documents/post_document/"
        );
        // Not a web address, or the server's own network without the switch.
        assert!(endpoint("file:///etc/passwd").is_none());
        assert!(endpoint("http://169.254.169.254").is_none() || allow_local());
    }

    #[test]
    fn framing_matches_nextclouds_parts() {
        let (head, tail) = framing("b", "a\"b.pdf", "application/pdf");
        assert!(head.starts_with("--b\r\nContent-Type: application/pdf\r\n"));
        assert!(head.contains("name=\"document\"; filename=\"a_b.pdf\""));
        assert!(tail.contains("name=\"title\"\r\n\r\na\"b.pdf\r\n--b--"));
    }
}
