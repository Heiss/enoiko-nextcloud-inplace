//! Nextcloud's web addresses of files and folders, which lead into
//! Enoiko's web client. Decision `inplace/docs/decisions/nc-web-links.md`.
//!
//! People keep internal links (`/index.php/f/<id>`), the desktop client
//! opens them for "Open in browser", the iOS app copies them, and the
//! activity stream links folders as `/apps/files/?dir=<path>`. Nextcloud
//! answers each with its Files page; here they redirect to the web
//! client's `/nextcloud/open` page, which asks `GET
//! /api/auth/nextcloud/locate` where the item is in Enoiko and goes there.
//! The redirect itself reveals nothing: the lookup is the signed-in
//! caller's, with their permissions.

use std::collections::HashMap;
use std::sync::Arc;

use axum::{
    Json, Router,
    extract::{Path, Query, State},
    response::Redirect,
    routing::get,
};
use serde::{Deserialize, Serialize};
use utoipa::{IntoParams, ToSchema};

use crate::application::ports::file_ports::FileRetrievalUseCase;
use crate::application::ports::scope_ports::{Access, Condition, Scope};
use crate::common::di::AppState;
use crate::domain::services::authorization::Subject;
use crate::interfaces::api::policy_router::{GatedRouter, get as gated_get};
use crate::interfaces::errors::AppError;
use crate::interfaces::middleware::auth::AuthUser;
use crate::interfaces::nextcloud::session::{NcSession, SharedNcSession};

use super::dav::systemtags::{Object, find_object};

/// The web client's page that finishes the redirect.
const OPEN: &str = "/nextcloud/open";

pub fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/index.php/f/{id}", get(by_number))
        .route("/f/{id}", get(by_number))
        .route("/index.php/apps/files", get(files_page))
        .route("/index.php/apps/files/", get(files_page))
        .route("/apps/files", get(files_page))
        .route("/apps/files/", get(files_page))
        .route("/index.php/apps/files/files/{id}", get(files_page_of))
        .route("/apps/files/files/{id}", get(files_page_of))
        .route("/index.php/apps/files/files", get(files_page))
        .route("/apps/files/files", get(files_page))
}

pub fn api_routes() -> GatedRouter<Arc<AppState>> {
    GatedRouter::new().route(
        "/nextcloud/locate",
        gated_get(locate).policy([Condition::scope(Scope::Files, Access::ReadOnly)]),
    )
}

/// `/nextcloud/open` with only the parameters the page reads, so the
/// address cannot carry anything else along.
fn open(fileid: Option<&str>, dir: Option<&str>, openfile: bool) -> Redirect {
    let mut q = url::form_urlencoded::Serializer::new(String::new());
    if let Some(f) = fileid.filter(|f| !f.is_empty() && f.bytes().all(|b| b.is_ascii_digit())) {
        q.append_pair("fileid", f);
    }
    if let Some(d) = dir.filter(|d| !d.is_empty()) {
        q.append_pair("dir", d);
    }
    if openfile {
        q.append_pair("openfile", "true");
    }
    let q = q.finish();
    let base = crate::common::config::server_base_path();
    Redirect::to(&if q.is_empty() {
        format!("{base}{OPEN}")
    } else {
        format!("{base}{OPEN}?{q}")
    })
}

fn wants_file(q: &HashMap<String, String>) -> bool {
    q.get("openfile").is_some_and(|v| v == "true" || v == "1")
}

/// `/f/<id>`: Nextcloud's internal link, the file shown in its folder.
async fn by_number(Path(id): Path<String>) -> Redirect {
    open(Some(&id), None, true)
}

/// `/apps/files/?dir=…&fileid=…&openfile=…`
async fn files_page(Query(q): Query<HashMap<String, String>>) -> Redirect {
    open(
        q.get("fileid").map(String::as_str),
        q.get("dir").map(String::as_str),
        wants_file(&q),
    )
}

/// `/apps/files/files/<id>?dir=…`, the address since Nextcloud 28.
async fn files_page_of(
    Path(id): Path<String>,
    Query(q): Query<HashMap<String, String>>,
) -> Redirect {
    open(Some(&id), q.get("dir").map(String::as_str), wants_file(&q))
}

#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct LocateQuery {
    /// The item's Nextcloud number.
    pub fileid: Option<i64>,
    /// The folder's path in the caller's Nextcloud tree, used when there
    /// is no number or the number is not found.
    pub dir: Option<String>,
}

/// Where a Nextcloud address leads in Enoiko.
#[derive(Debug, Serialize, ToSchema)]
pub struct LocationDto {
    /// The folder to open.
    pub folder_id: String,
    /// The file to show in it, when the address named a file.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(value_type = String)]
    pub file_id: Option<String>,
}

/// Find a Nextcloud file or folder address in the caller's files.
#[utoipa::path(
    get,
    path = "/api/auth/nextcloud/locate",
    params(LocateQuery),
    responses(
        (status = 200, description = "Where the item is", body = LocationDto),
        (status = 404, description = "No such item the caller may see", body = crate::interfaces::errors::ApiErrorBody),
    ),
    tag = "auth"
)]
pub async fn locate(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    Query(q): Query<LocateQuery>,
) -> Result<Json<LocationDto>, AppError> {
    let missing = || AppError::not_found("Not found");
    let pool = state.db_pool.clone().ok_or_else(missing)?;
    let mut object = match q.fileid {
        Some(n) => find_object(&state, &pool, user.id, n).await?,
        None => None,
    };
    if object.is_none()
        && let Some(dir) = q.dir.as_deref()
    {
        let session = home_session(&state, &user).await?;
        if let Some((n, _)) = super::files::number_at(&state, &session, dir).await {
            object = find_object(&state, &pool, user.id, n).await?;
        }
    }
    match object.ok_or_else(missing)? {
        Object::Folder(id) => Ok(Json(LocationDto {
            folder_id: id.to_string(),
            file_id: None,
        })),
        Object::File(id) => {
            let file = state
                .applications
                .file_retrieval_service
                .get_file_with_perms(&id.to_string(), Subject::User(user.id))
                .await
                .map_err(|_| missing())?;
            Ok(Json(LocationDto {
                folder_id: file.folder_id.clone().ok_or_else(missing)?,
                file_id: Some(id.to_string()),
            }))
        }
    }
}

/// The caller's Nextcloud files tree, as Basic auth would set it up.
async fn home_session(state: &AppState, user: &AuthUser) -> Result<SharedNcSession, AppError> {
    use crate::application::ports::folder_ports::FolderUseCase;
    use crate::domain::repositories::drive_repository::DriveRepository;
    let missing = || AppError::not_found("Not found");
    let drive = state
        .drive_repo
        .find_default_for_user(user.id)
        .await
        .map_err(|_| missing())?;
    let root = state
        .applications
        .folder_service
        .get_folder(&drive.drive.root_folder_id.to_string())
        .await
        .map_err(|_| missing())?;
    let uid = super::nc_uid::resolve(state.db_pool.as_deref(), user.id, &user.username).await;
    Ok(SharedNcSession::from_arc(Arc::new(NcSession {
        user: user.0.clone(),
        raw_username: uid.to_string(),
        chroot: Some(Arc::new(root)),
    })))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn target(r: Redirect) -> String {
        use axum::response::IntoResponse;
        r.into_response().headers()["location"]
            .to_str()
            .unwrap()
            .to_owned()
    }

    #[tokio::test]
    async fn an_internal_link_opens_the_file() {
        let to = target(by_number(Path("42".into())).await);
        assert!(
            to.ends_with("/nextcloud/open?fileid=42&openfile=true"),
            "{to}"
        );
    }

    #[tokio::test]
    async fn only_the_known_parameters_are_carried_along() {
        let q: HashMap<String, String> = [
            ("dir", "/A b/c"),
            ("fileid", "7"),
            ("redirect_url", "https://evil"),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_owned(), v.to_owned()))
        .collect();
        let to = target(files_page(Query(q)).await);
        assert!(
            to.ends_with("/nextcloud/open?fileid=7&dir=%2FA+b%2Fc"),
            "{to}"
        );
        // A number that is not one is dropped.
        let to = target(by_number(Path("1/../../x".into())).await);
        assert!(to.ends_with("/nextcloud/open?openfile=true"), "{to}");
    }
}
