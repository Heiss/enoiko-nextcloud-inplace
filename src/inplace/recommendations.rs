//! "Recommended files" above the listing of the apps: what was changed or
//! commented on last, shared folders included.
//!
//! Decision: `inplace/docs/decisions/nc-recommendations.md`.

use std::collections::HashSet;
use std::sync::Arc;

use axum::Router;
use axum::extract::State;
use axum::http::{StatusCode, Uri};
use axum::middleware;
use axum::response::Response;
use axum::routing::get;
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

use super::shares::{ocs, ocs_error};
use super::{previews, share_mounts};
use crate::application::ports::scope_ports::{Access, Condition, Op, Scope};
use crate::application::services::scope_table::{PolicyRegistry, Site};
use crate::common::di::AppState;
use crate::interfaces::errors::AppError;
use crate::interfaces::nextcloud::basic_auth_middleware::basic_auth_middleware;
use crate::interfaces::nextcloud::session::SharedNcSession;

/// As many as Nextcloud names.
const MOST: usize = 7;

/// The same list, also for those who switched it off in Nextcloud's page.
/// The other address is upstream's (seam in `nextcloud/routes.rs`).
const ALWAYS: &str = "/ocs/v2.php/apps/recommendations/api/v1/recommendations/always";

pub fn routes(state: Arc<AppState>) -> Router<Arc<AppState>> {
    Router::new()
        .route(ALWAYS, get(list))
        .route_layer(middleware::from_fn_with_state(
            state.clone(),
            crate::interfaces::middleware::policy::policy_gate_layer,
        ))
        .layer(middleware::from_fn_with_state(state, basic_auth_middleware))
}

pub fn declare_policies(reg: &mut PolicyRegistry) {
    reg.declare(
        Site::Exact(Op::Rest("GET", ALWAYS)),
        vec![Condition::scope(Scope::Files, Access::ReadOnly)],
    );
}

pub fn non_spec_ops() -> Vec<Op> {
    vec![Op::Rest("GET", ALWAYS)]
}

#[derive(Debug, sqlx::FromRow)]
struct Row {
    id: Uuid,
    name: String,
    /// Of the folder, below the caller's root or the shared folder.
    inside: String,
    /// The shared folder or file; none in the caller's own tree.
    mount: Option<i32>,
    mime_type: String,
    size: i64,
    at: i64,
    commented: bool,
}

pub struct Recommended {
    pub number: i64,
    pub name: String,
    pub directory: String,
    pub mime: String,
    pub size: u64,
    pub at: i64,
    pub commented: bool,
}

/// The newest changes and comments in `$1` (the root folder of the caller's
/// drive), in the folders `$2` and of the files `$3`. The caller's drive is
/// read newest first (index of step 213); a shared folder may be a small
/// corner of a big drive, so there its folders come first.
///
/// Hidden files and folders are left out, as Nextcloud does.
const NEWEST: &str = r"
WITH home AS MATERIALIZED (
    SELECT id, drive_id, path, lpath FROM storage.folders WHERE id = $1
), inside AS MATERIALIZED (
    SELECT fo.id, m.ord::int AS mount, substr(fo.path, length(top.path) + 1) AS rest
      FROM unnest($2::uuid[]) WITH ORDINALITY AS m(id, ord)
      JOIN storage.folders top ON top.id = m.id
      JOIN storage.folders fo ON fo.lpath <@ top.lpath
     WHERE NOT fo.is_trashed
       AND substr(fo.path, length(top.path) + 1) !~ '/\.'
), single AS MATERIALIZED (
    SELECT id, ord::int AS mount FROM unnest($3::uuid[]) WITH ORDINALITY AS m(id, ord)
), own_edited AS (
    SELECT f.id, f.name, substr(fo.path, length(h.path) + 1) AS inside, NULL::int AS mount,
           f.mime_type, f.size, f.content_modified_at AS at, FALSE AS commented
      FROM home h
      JOIN storage.files f ON f.drive_id = h.drive_id
      JOIN storage.folders fo ON fo.id = f.folder_id
     WHERE NOT f.is_trashed AND NOT fo.is_trashed AND f.name NOT LIKE '.%'
       AND substr(fo.path, length(h.path) + 1) !~ '/\.'
     ORDER BY f.content_modified_at DESC LIMIT $4
), shared_edited AS (
    SELECT f.id, f.name, i.rest, i.mount, f.mime_type, f.size, f.content_modified_at, FALSE
      FROM inside i JOIN storage.files f ON f.folder_id = i.id
     WHERE NOT f.is_trashed AND f.name NOT LIKE '.%'
     ORDER BY f.content_modified_at DESC LIMIT $4
), single_edited AS (
    SELECT f.id, f.name, '', -s.mount, f.mime_type, f.size, f.content_modified_at, FALSE
      FROM single s JOIN storage.files f ON f.id = s.id
     WHERE NOT f.is_trashed
     ORDER BY f.content_modified_at DESC LIMIT $4
), commented AS (
    SELECT f.id, f.name, COALESCE(i.rest, CASE WHEN s.id IS NULL
                                               THEN substr(fo.path, length(h.path) + 1) ELSE '' END),
           COALESCE(i.mount, -s.mount), f.mime_type, f.size, c.created_at, TRUE
      FROM inplace.nc_comments c
      JOIN storage.files f ON f.id = c.file_id
      JOIN storage.folders fo ON fo.id = f.folder_id
      LEFT JOIN home h ON h.drive_id = f.drive_id
      LEFT JOIN inside i ON i.id = f.folder_id
      LEFT JOIN single s ON s.id = f.id
     WHERE NOT f.is_trashed AND NOT fo.is_trashed AND f.name NOT LIKE '.%'
       AND (i.id IS NOT NULL OR s.id IS NOT NULL
            OR (h.id IS NOT NULL AND substr(fo.path, length(h.path) + 1) !~ '/\.'))
     ORDER BY c.created_at DESC LIMIT $4
)
SELECT id, name, inside, mount, mime_type, size,
       EXTRACT(EPOCH FROM at)::bigint AS at, commented
  FROM (SELECT * FROM own_edited UNION ALL SELECT * FROM shared_edited
        UNION ALL SELECT * FROM single_edited UNION ALL SELECT * FROM commented) AS e
 ORDER BY at DESC, commented DESC, id";

async fn newest(
    pool: &PgPool,
    home: Uuid,
    folders: &[Uuid],
    files: &[Uuid],
) -> sqlx::Result<Vec<Row>> {
    sqlx::query_as(NEWEST)
        .bind(home)
        .bind(folders)
        .bind(files)
        // One file may be both, commented on twice and shared twice.
        .bind(4 * MOST as i64)
        .fetch_all(pool)
        .await
}

/// The files to recommend to the session's account, newest first.
pub async fn recommended(
    state: &Arc<AppState>,
    session: &SharedNcSession,
) -> Result<Vec<Recommended>, AppError> {
    let failed = |e: &dyn std::fmt::Display| AppError::internal_error(format!("recommended: {e}"));
    let pool = state
        .db_pool
        .as_deref()
        .ok_or_else(|| failed(&"no database"))?;
    let home = Uuid::parse_str(&session.require_chroot()?.id).map_err(|e| failed(&e))?;
    let (folders, files): (Vec<_>, Vec<_>) = share_mounts::mounts(state, session)
        .await?
        .into_iter()
        .partition(|m| m.is_folder);
    let ids = |of: &[share_mounts::Mount]| of.iter().map(|m| m.resource_id).collect::<Vec<_>>();
    let rows = newest(pool, home, &ids(&folders), &ids(&files))
        .await
        .map_err(|e| failed(&e))?;

    let mut seen = HashSet::new();
    let rows: Vec<Row> = rows
        .into_iter()
        .filter(|r| seen.insert(r.id))
        .take(MOST)
        .collect();
    let keys: Vec<String> = rows.iter().map(|r| r.id.to_string()).collect();
    let keys: Vec<&str> = keys.iter().map(String::as_str).collect();
    let numbers = match state.nextcloud.as_ref() {
        Some(nc) => nc
            .file_ids
            .get_or_create_file_ids(&keys)
            .await
            .unwrap_or_default(),
        None => Default::default(),
    };
    Ok(rows
        .into_iter()
        .filter_map(|r| {
            let place = |of: &[share_mounts::Mount], n: i32| {
                of.get(usize::try_from(n).ok()?.checked_sub(1)?)
                    .map(|m| m.target.clone())
            };
            // A single file may have another name here.
            let (path, name) = match r.mount {
                None => (r.inside, r.name),
                Some(n) if n > 0 => (format!("{}{}", place(&folders, n)?, r.inside), r.name),
                Some(n) => {
                    let target = place(&files, -n)?;
                    let (path, name) = target.rsplit_once('/')?;
                    (path.to_owned(), name.to_owned())
                }
            };
            Some(Recommended {
                number: *numbers.get(&r.id)?,
                name,
                directory: if path.is_empty() { "/".into() } else { path },
                mime: r.mime_type,
                size: r.size.max(0) as u64,
                at: r.at,
                commented: r.commented,
            })
        })
        .collect())
}

/// Seam (nextcloud/routes.rs): `GET …/recommendations/api/v1/recommendations`.
pub async fn list(
    State(state): State<Arc<AppState>>,
    session: SharedNcSession,
    uri: Uri,
) -> Response {
    let files = match recommended(&state, &session).await {
        Ok(files) => files,
        Err(e) => return ocs_error(&uri, e.status_code, &e.message),
    };
    let list: Vec<Value> = files
        .iter()
        .map(|f| {
            json!({
                "id": f.number.to_string(),
                "timestamp": f.at,
                "name": f.name,
                "directory": f.directory,
                "extension": f.name.rsplit_once('.').map_or("", |(_, e)| e),
                "mimeType": f.mime,
                "hasPreview": previews::has(&f.mime, &f.name, f.size),
                "reason": if f.commented { "recently-commented" } else { "recently-edited" },
            })
        })
        .collect();
    ocs(
        &uri,
        StatusCode::OK,
        "OK",
        json!({ "enabled": true, "recommendations": list }),
    )
}
