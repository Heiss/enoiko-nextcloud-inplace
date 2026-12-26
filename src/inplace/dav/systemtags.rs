//! Nextcloud's system tags: `/remote.php/dav/systemtags/` and
//! `/remote.php/dav/systemtags-relations/files/<fileid>/`.
//!
//! Upstream has no tags. The layer keeps them in `inplace.nc_systemtags` and
//! their assignments in `inplace.nc_systemtag_objects` (schema step 9). The
//! behaviour below was measured on the Nextcloud 35.0.4 reference
//! ([decision](../../../inplace/docs/decisions/nc-system-tags.md)):
//!
//! | request | who | answer |
//! |---|---|---|
//! | `PROPFIND systemtags/` | anyone | the visible tags (all of them for an admin), by name |
//! | `POST systemtags/` JSON `{name, userVisible, userAssignable}` | anyone for a visible, assignable tag; an admin for any | 201, `Content-Location` names the tag; 409 for a name taken in any case; 400 otherwise |
//! | `PROPPATCH` / `DELETE systemtags/<id>` | an admin | 207 / 204, otherwise 403 |
//! | `PROPFIND systemtags-relations/files/<id>` | read access to the file | the visible tags on it |
//! | `PUT` / `DELETE systemtags-relations/files/<id>/<tag>` | update access to the file, and the tag assignable | 201 / 204; 409 already assigned, 412 no such tag, 404 not assigned |
//!
//! A tag a caller cannot see is answered as absent (404 or 412), never 403,
//! so tag names do not leak. Externals may read and assign the tags they
//! see but not create any: Nextcloud lets every account create one, and
//! the deny-by-default reading for a guest is that it is not an account of
//! the instance.

use std::sync::Arc;

use axum::{
    extract::{Request, State},
    http::{HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use sqlx::PgPool;
use uuid::Uuid;

use super::collection;
use super::xml::{self, DAV, NC, OC, Value, qn};
use crate::application::adapters::webdav_adapter::{PropFindType, QualifiedName};
use crate::application::dtos::user_dto::CurrentCaller;
use crate::application::ports::authorization_ports::AuthorizationEngine;
use crate::application::ports::file_ports::FileRetrievalUseCase;
use crate::application::ports::folder_ports::FolderUseCase;
use crate::common::di::AppState;
use crate::domain::entities::user::UserRole;
use crate::domain::errors::{DomainError, ErrorKind};
use crate::domain::services::authorization::{Permission, Resource, Subject};
use crate::interfaces::errors::AppError;

pub const TAGS_PREFIX: &str = "/remote.php/dav/systemtags";
pub const RELATIONS_PREFIX: &str = "/remote.php/dav/systemtags-relations";

/// The longest name Nextcloud's `systemtag.name` column holds.
const MAX_NAME: usize = 64;
const MAX_BODY: usize = 64 * 1024;

#[derive(sqlx::FromRow, Debug, Clone)]
pub struct Tag {
    pub id: i64,
    pub name: String,
    pub user_visible: bool,
    pub user_assignable: bool,
    pub color: String,
    pub etag: String,
    /// The groups that may assign it although others may not, `|` between.
    pub groups: String,
    /// Whether the caller may assign it, an administrator aside.
    pub open: bool,
}

/// `$1` is the caller.
const TAG_COLUMNS: &str = "t.id, t.name, t.user_visible, t.user_assignable, t.color,
        md5(t.id::text || ':' || t.revision::text) AS etag,
        inplace.nc_may_assign_tag(t.id, $1) AS open,
        CASE WHEN t.user_visible AND NOT t.user_assignable THEN
             COALESCE((SELECT string_agg(g.group_name, '|' ORDER BY g.group_name COLLATE \"C\")
                         FROM inplace.nc_systemtag_groups g WHERE g.tag_id = t.id), '')
             ELSE '' END AS groups
   FROM inplace.nc_systemtags t";

/// A file or folder, as a tag assignment names it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::inplace) enum Object {
    File(Uuid),
    Folder(Uuid),
}

impl Object {
    pub(in crate::inplace) fn resource(self) -> Resource {
        match self {
            Object::File(id) => Resource::File(id),
            Object::Folder(id) => Resource::Folder(id),
        }
    }

    /// `(file_id, folder_id)`, one of them NULL.
    pub(in crate::inplace) fn columns(self) -> (Option<Uuid>, Option<Uuid>) {
        match self {
            Object::File(id) => (Some(id), None),
            Object::Folder(id) => (None, Some(id)),
        }
    }
}

/// A refusal in Nextcloud's words: the status and sabre's message.
fn refuse(status: StatusCode, message: &str) -> AppError {
    match status {
        StatusCode::FORBIDDEN => AppError::forbidden(message),
        StatusCode::NOT_FOUND => AppError::not_found(message),
        StatusCode::CONFLICT => AppError::conflict(message),
        StatusCode::PRECONDITION_FAILED => AppError::precondition_failed(message),
        _ => AppError::bad_request(message),
    }
}

fn db_error(e: sqlx::Error) -> AppError {
    AppError::internal_error(format!("system tags: {e}"))
}

/// What a caller asked to change on a tag (PROPPATCH).
#[derive(Debug, Default, PartialEq, Eq)]
struct TagChanges {
    name: Option<String>,
    user_visible: Option<bool>,
    user_assignable: Option<bool>,
    color: Option<String>,
    groups: Option<Vec<String>>,
}

/// The file or folder with Nextcloud id `nc_id`, if `caller` may read it.
pub(in crate::inplace) async fn find_object(
    state: &AppState,
    pool: &PgPool,
    caller: Uuid,
    nc_id: i64,
) -> Result<Option<Object>, AppError> {
    let row: Option<(String, Uuid)> = sqlx::query_as(
        "SELECT object_type, object_id FROM storage.nextcloud_object_ids WHERE id = $1",
    )
    .bind(nc_id)
    .fetch_optional(pool)
    .await
    .map_err(db_error)?;
    // "May not" is as good as "is not"; "could not find out" is neither.
    let hidden = |e: DomainError| match e.kind {
        ErrorKind::NotFound | ErrorKind::AccessDenied => Ok(None),
        _ => Err(AppError::from(e)),
    };
    let subject = Subject::User(caller);
    let apps = &state.applications;
    Ok(match row {
        Some((kind, id)) if kind == "file" => apps
            .file_retrieval_service
            .get_file_with_perms(&id.to_string(), subject)
            .await
            .map(|_| Some(Object::File(id)))
            .or_else(hidden)?,
        Some((kind, id)) if kind == "folder" => apps
            .folder_service
            .get_folder_with_perms(&id.to_string(), subject)
            .await
            .map(|_| Some(Object::Folder(id)))
            .or_else(hidden)?,
        _ => None,
    })
}

/// An admin sees and assigns every tag, as in Nextcloud.
pub(super) fn is_admin(caller: &CurrentCaller) -> bool {
    caller.kind.is_internal() && caller.kind.role().at_least(UserRole::Admin)
}

/// The tag operations, each authorised for `caller`.
struct SystemTags<'a> {
    state: &'a Arc<AppState>,
    pool: &'a PgPool,
    caller: &'a CurrentCaller,
}

impl SystemTags<'_> {
    fn is_admin(&self) -> bool {
        is_admin(self.caller)
    }

    fn can_see(&self, t: &Tag) -> bool {
        self.is_admin() || t.user_visible
    }

    fn can_assign(&self, t: &Tag) -> bool {
        self.is_admin() || t.open
    }

    fn deny(&self, reason: &'static str, tag_id: Option<i64>, message: &str) -> AppError {
        tracing::info!(
            target: "audit",
            event = "systemtag.denied",
            reason,
            caller_id = %self.caller.id,
            tag_id = tag_id.unwrap_or_default(),
            "👮🏻‍♂️ system tag operation refused: {message}",
        );
        AppError::forbidden(message.to_owned())
    }

    /// Nextcloud refuses the whole request when somebody else than an
    /// administrator asks which groups a tag is for.
    fn may_ask(&self, props: &PropFindType) -> Result<(), AppError> {
        let groups = |n: &QualifiedName| n.namespace == OC && n.name == "groups";
        match props {
            PropFindType::Prop(names) if !self.is_admin() && names.iter().any(groups) => {
                Err(self.deny("groups_need_admin", None, ""))
            }
            _ => Ok(()),
        }
    }

    async fn list(&self) -> Result<Vec<Tag>, AppError> {
        let tags = sqlx::query_as::<_, Tag>(&format!(
            "SELECT {TAG_COLUMNS} WHERE t.user_visible OR $2 ORDER BY LOWER(t.name), t.id"
        ))
        .bind(self.caller.id)
        .bind(self.is_admin())
        .fetch_all(self.pool)
        .await
        .map_err(db_error)?;
        Ok(tags)
    }

    /// The tag, if it exists and the caller may see it.
    async fn find(&self, id: i64) -> Result<Option<Tag>, AppError> {
        let tag = sqlx::query_as::<_, Tag>(&format!("SELECT {TAG_COLUMNS} WHERE t.id = $2"))
            .bind(self.caller.id)
            .bind(id)
            .fetch_optional(self.pool)
            .await
            .map_err(db_error)?;
        Ok(tag.filter(|t| self.can_see(t)))
    }

    async fn get(&self, id: i64) -> Result<Tag, AppError> {
        self.find(id)
            .await?
            .ok_or_else(|| AppError::not_found(format!("Tag with id {id} not found")))
    }

    async fn create(&self, new: &NewTag) -> Result<i64, AppError> {
        let (visible, assignable) = (new.visible, new.assignable);
        // Nextcloud refuses a guest-made restricted tag in these words and
        // with 400, not 403; an external is refused the same way.
        if !self.is_admin() && (!visible || !assignable || !self.caller.kind.is_internal()) {
            let reason = if self.caller.kind.is_internal() {
                "restricted_tag_needs_admin"
            } else {
                "external_caller"
            };
            tracing::info!(
                target: "audit",
                event = "systemtag.denied",
                reason,
                caller_id = %self.caller.id,
                "👮🏻‍♂️ system tag creation refused",
            );
            return Err(AppError::bad_request("Not sufficient permissions"));
        }
        let mut tx = self.pool.begin().await.map_err(db_error)?;
        let id: Option<i64> = sqlx::query_scalar(
            "INSERT INTO inplace.nc_systemtags (name, user_visible, user_assignable)
             VALUES ($1, $2, $3)
             ON CONFLICT (LOWER(name)) DO NOTHING
             RETURNING id",
        )
        .bind(&new.name)
        .bind(visible)
        .bind(assignable)
        .fetch_optional(&mut *tx)
        .await
        .map_err(db_error)?;
        let id = id.ok_or_else(|| AppError::conflict("Tag already exists"))?;
        set_groups(&mut tx, id, &new.groups)
            .await
            .map_err(db_error)?;
        tx.commit().await.map_err(db_error)?;
        Ok(id)
    }

    async fn update(&self, tag: &Tag, changes: &TagChanges) -> Result<(), AppError> {
        if !self.is_admin() {
            let message = format!("No permission to update tag {}", tag.id);
            return Err(self.deny("not_admin", Some(tag.id), &message));
        }
        let mut tx = self.pool.begin().await.map_err(db_error)?;
        let r = sqlx::query(
            "UPDATE inplace.nc_systemtags SET
                 name            = COALESCE($2, name),
                 user_visible    = COALESCE($3, user_visible),
                 user_assignable = COALESCE($4, user_assignable),
                 color           = COALESCE($5, color)
             WHERE id = $1",
        )
        .bind(tag.id)
        .bind(changes.name.as_deref())
        .bind(changes.user_visible)
        .bind(changes.user_assignable)
        .bind(changes.color.as_deref())
        .execute(&mut *tx)
        .await;
        match r {
            Ok(_) => {}
            Err(sqlx::Error::Database(e)) if e.is_unique_violation() => {
                return Err(AppError::conflict("Tag already exists"));
            }
            Err(e) => return Err(db_error(e)),
        }
        if let Some(groups) = &changes.groups {
            set_groups(&mut tx, tag.id, groups)
                .await
                .map_err(db_error)?;
        }
        tx.commit().await.map_err(db_error)
    }

    async fn delete(&self, tag: &Tag) -> Result<(), AppError> {
        if !self.is_admin() {
            let message = format!("No permission to delete tag {}", tag.id);
            return Err(self.deny("not_admin", Some(tag.id), &message));
        }
        sqlx::query("DELETE FROM inplace.nc_systemtags WHERE id = $1")
            .bind(tag.id)
            .execute(self.pool)
            .await
            .map_err(db_error)?;
        Ok(())
    }

    async fn object(&self, nc_id: i64) -> Result<Object, AppError> {
        find_object(self.state, self.pool, self.caller.id, nc_id)
            .await?
            .ok_or_else(|| {
                refuse(
                    StatusCode::NOT_FOUND,
                    "Entity does not exist or is not available",
                )
            })
    }

    async fn tags_of(&self, object: Object) -> Result<Vec<Tag>, AppError> {
        let (file, folder) = object.columns();
        sqlx::query_as::<_, Tag>(&format!(
            "SELECT {TAG_COLUMNS}
               JOIN inplace.nc_systemtag_objects o ON o.tag_id = t.id
              WHERE (o.file_id = $2 OR o.folder_id = $3)
                AND (t.user_visible OR $4)
              ORDER BY LOWER(t.name), t.id"
        ))
        .bind(self.caller.id)
        .bind(file)
        .bind(folder)
        .bind(self.is_admin())
        .fetch_all(self.pool)
        .await
        .map_err(db_error)
    }

    /// The tag `tag_id` for (un)assigning on `object`: visible to the
    /// caller, assignable by them, and the object writable by them.
    async fn assignable(&self, nc_id: i64, object: Object, tag_id: i64) -> Result<Tag, AppError> {
        let tag = self.find(tag_id).await?.ok_or_else(|| {
            refuse(
                StatusCode::PRECONDITION_FAILED,
                &format!("Tag with id {tag_id} does not exist, cannot assign"),
            )
        })?;
        if !self.can_assign(&tag) {
            let message = format!("No permission to assign tag {tag_id}");
            return Err(self.deny("tag_not_assignable", Some(tag_id), &message));
        }
        if self
            .state
            .authorization
            .require(
                Subject::User(self.caller.id),
                Permission::Update,
                object.resource(),
            )
            .await
            .is_err()
        {
            // `require` has already written the `authz.denied` line.
            return Err(AppError::forbidden(format!(
                "No permission to assign tag to {nc_id}"
            )));
        }
        Ok(tag)
    }

    async fn assign(&self, nc_id: i64, object: Object, tag_id: i64) -> Result<(), AppError> {
        let tag = self.assignable(nc_id, object, tag_id).await?;
        let mut tx = self.pool.begin().await.map_err(db_error)?;
        let set = attach(&mut tx, Some(self.caller.id), object, &[tag.id])
            .await
            .map_err(db_error)?;
        if set.is_empty() {
            return Err(AppError::conflict("PUT is not allowed on non-files."));
        }
        touch(&mut tx, &set).await.map_err(db_error)?;
        tx.commit().await.map_err(db_error)
    }

    async fn unassign(&self, nc_id: i64, object: Object, tag_id: i64) -> Result<(), AppError> {
        let not_present = || {
            AppError::not_found(format!(
                "Tag with id {tag_id} not present for object {nc_id}"
            ))
        };
        // Nextcloud answers "not present" before it checks permissions.
        let present = self.tags_of(object).await?.iter().any(|t| t.id == tag_id);
        if !present {
            return Err(not_present());
        }
        let tag = self.assignable(nc_id, object, tag_id).await?;
        let (file, folder) = object.columns();
        let mut tx = self.pool.begin().await.map_err(db_error)?;
        let deleted = sqlx::query(
            "DELETE FROM inplace.nc_systemtag_objects
              WHERE tag_id = $1 AND (file_id = $2 OR folder_id = $3)",
        )
        .bind(tag.id)
        .bind(file)
        .bind(folder)
        .execute(&mut *tx)
        .await
        .map_err(db_error)?
        .rows_affected();
        if deleted == 0 {
            return Err(not_present());
        }
        touch(&mut tx, &[tag.id]).await.map_err(db_error)?;
        tx.commit().await.map_err(db_error)
    }
}

/// Let the groups named, and no others, assign a tag that is not for all.
pub(in crate::inplace) async fn set_groups(
    tx: &mut sqlx::PgConnection,
    tag: i64,
    groups: &[String],
) -> sqlx::Result<()> {
    sqlx::query("DELETE FROM inplace.nc_systemtag_groups WHERE tag_id = $1")
        .bind(tag)
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "INSERT INTO inplace.nc_systemtag_groups (tag_id, group_name)
         SELECT $1, g FROM unnest($2::text[]) AS g WHERE g <> ''
         ON CONFLICT DO NOTHING",
    )
    .bind(tag)
    .bind(groups)
    .execute(tx)
    .await?;
    Ok(())
}

/// Put tags on a file or folder; returns the ones it did not have yet. A
/// tag or an item that is gone by now is left out. The caller [`touch`]es
/// what comes back before it commits. `actor` is whoever does it, for rules
/// that wait for a tag.
pub(in crate::inplace) async fn attach(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    actor: Option<uuid::Uuid>,
    object: Object,
    tags: &[i64],
) -> sqlx::Result<Vec<i64>> {
    let (file, folder) = object.columns();
    sqlx::query("SELECT set_config('inplace.actor', $1, true)")
        .bind(actor.map_or_else(String::new, |a| a.to_string()))
        .execute(&mut **tx)
        .await?;
    sqlx::query_scalar(
        "WITH file AS (
             SELECT id FROM storage.files WHERE id = $2 FOR KEY SHARE
         ), folder AS (
             SELECT id FROM storage.folders WHERE id = $3 FOR KEY SHARE
         ), item AS (
             SELECT id AS file_id, NULL::uuid AS folder_id FROM file
             UNION ALL SELECT NULL, id FROM folder
         ), tag AS (
             SELECT id FROM inplace.nc_systemtags WHERE id = ANY($1) ORDER BY id FOR KEY SHARE
         )
         INSERT INTO inplace.nc_systemtag_objects (tag_id, file_id, folder_id)
         SELECT tag.id, item.file_id, item.folder_id FROM tag, item
         ON CONFLICT DO NOTHING
         RETURNING tag_id",
    )
    .bind(tags)
    .bind(file)
    .bind(folder)
    .fetch_all(&mut **tx)
    .await
}

/// Move the ETags of tags: their set of objects changed. In one order
/// everywhere, because items with the same tags are tagged at the same time
/// all the time.
pub(in crate::inplace) async fn touch(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    tags: &[i64],
) -> sqlx::Result<()> {
    sqlx::query(
        "UPDATE inplace.nc_systemtags SET revision = revision + 1
          WHERE id IN (SELECT id FROM inplace.nc_systemtags
                        WHERE id = ANY($1) ORDER BY id FOR NO KEY UPDATE)",
    )
    .bind(tags)
    .execute(&mut **tx)
    .await
    .map(|_| ())
}

// ─── DAV ─────────────────────────────────────────────────────────────────

fn base() -> &'static str {
    crate::common::config::server_base_path()
}

fn tag_href(id: i64) -> String {
    format!("{}{TAGS_PREFIX}/{id}/", base())
}

fn relations_href(nc_id: i64, tag: Option<i64>) -> String {
    match tag {
        Some(t) => format!("{}{RELATIONS_PREFIX}/files/{nc_id}/{t}", base()),
        None => format!("{}{RELATIONS_PREFIX}/files/{nc_id}/", base()),
    }
}

fn parse_id(s: &str) -> Option<i64> {
    s.parse().ok().filter(|i: &i64| *i > 0)
}

pub async fn handle_tags(State(state): State<Arc<AppState>>, req: Request) -> Response {
    respond(tags_dispatch(&state, req).await)
}

pub async fn handle_relations(State(state): State<Arc<AppState>>, req: Request) -> Response {
    respond(relations_dispatch(&state, req).await)
}

fn respond(r: Result<Response, AppError>) -> Response {
    r.unwrap_or_else(IntoResponse::into_response)
}

fn pool(state: &AppState) -> Result<Arc<PgPool>, AppError> {
    state
        .db_pool
        .clone()
        .ok_or_else(|| AppError::internal_error("no database"))
}

fn options(allow: &'static str) -> Response {
    let mut r = StatusCode::OK.into_response();
    r.headers_mut()
        .insert(header::ALLOW, HeaderValue::from_static(allow));
    r.headers_mut()
        .insert("DAV", HeaderValue::from_static("1, 3"));
    r
}

async fn tags_dispatch(state: &Arc<AppState>, req: Request) -> Result<Response, AppError> {
    let session =
        super::session(&req).ok_or_else(|| AppError::unauthorized("authentication required"))?;
    let segs = collection::segments_after(&req, TAGS_PREFIX)
        .ok_or_else(|| AppError::bad_request("invalid path"))?;
    let pool = pool(state)?;
    let svc = SystemTags {
        state,
        pool: &pool,
        caller: &session.user,
    };
    let method = req.method().as_str().to_owned();
    match (method.as_str(), segs.as_slice()) {
        ("OPTIONS", _) => Ok(options(
            "OPTIONS, GET, HEAD, POST, DELETE, PROPFIND, PROPPATCH",
        )),
        ("PROPFIND", []) => {
            let depth = super::depth(&req);
            let props = super::read_propfind(req)
                .await
                .map_err(|_| AppError::bad_request("invalid PROPFIND body"))?;
            if depth > 0 {
                svc.may_ask(&props)?;
            }
            let tags = if depth == 0 {
                Vec::new()
            } else {
                svc.list().await?
            };
            let names = requested(props, false);
            let mut out = vec![collection_response(
                format!("{}{TAGS_PREFIX}/", base()),
                &names,
            )];
            out.extend(
                tags.iter()
                    .map(|t| tag_response(tag_href(t.id), t, &names, svc.can_assign(t), false)),
            );
            Ok(super::multistatus_response(xml::multistatus(&out)))
        }
        ("POST", []) => {
            let is_json = req
                .headers()
                .get(header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok())
                .is_some_and(|v| v.trim_start().starts_with("application/json"));
            if !is_json {
                return Ok(StatusCode::UNSUPPORTED_MEDIA_TYPE.into_response());
            }
            let body = axum::body::to_bytes(req.into_body(), MAX_BODY)
                .await
                .map_err(|_| AppError::bad_request("body too large"))?;
            let id = svc.create(&parse_create(&body)?).await?;
            let mut r = StatusCode::CREATED.into_response();
            if let Ok(v) = HeaderValue::from_str(&format!("{}{TAGS_PREFIX}/{id}", base())) {
                r.headers_mut().insert(header::CONTENT_LOCATION, v);
            }
            Ok(r)
        }
        ("PROPFIND", [id]) => {
            let props = super::read_propfind(req)
                .await
                .map_err(|_| AppError::bad_request("invalid PROPFIND body"))?;
            let tag = svc.get(parse_id(id).unwrap_or(0)).await?;
            svc.may_ask(&props)?;
            let names = requested(props, true);
            let r = tag_response(tag_href(tag.id), &tag, &names, svc.can_assign(&tag), false);
            Ok(super::multistatus_response(xml::multistatus(&[r])))
        }
        ("PROPPATCH", [id]) => {
            let href = format!("{}{TAGS_PREFIX}/{id}", base());
            let tag = svc.get(parse_id(id).unwrap_or(0)).await?;
            let body = axum::body::to_bytes(req.into_body(), MAX_BODY)
                .await
                .map_err(|_| AppError::bad_request("body too large"))?;
            let updates =
                xml::proppatch(&body).ok_or_else(|| AppError::bad_request("invalid PROPPATCH"))?;
            proppatch(&svc, &tag, href, updates).await
        }
        ("DELETE", [id]) => {
            let tag = svc.get(parse_id(id).unwrap_or(0)).await?;
            svc.delete(&tag).await?;
            Ok(StatusCode::NO_CONTENT.into_response())
        }
        (_, [] | [_]) => Ok(StatusCode::METHOD_NOT_ALLOWED.into_response()),
        _ => Err(AppError::not_found("not found")),
    }
}

async fn relations_dispatch(state: &Arc<AppState>, req: Request) -> Result<Response, AppError> {
    let session =
        super::session(&req).ok_or_else(|| AppError::unauthorized("authentication required"))?;
    let segs = collection::segments_after(&req, RELATIONS_PREFIX)
        .ok_or_else(|| AppError::bad_request("invalid path"))?;
    let pool = pool(state)?;
    let svc = SystemTags {
        state,
        pool: &pool,
        caller: &session.user,
    };
    let method = req.method().as_str().to_owned();
    if method == "OPTIONS" {
        return Ok(options("OPTIONS, GET, HEAD, PUT, DELETE, PROPFIND"));
    }
    let (nc_id, tag) = match segs.as_slice() {
        [files, id] if files == "files" => (parse_id(id), None),
        [files, id, tag] if files == "files" => (parse_id(id), Some(parse_id(tag).unwrap_or(0))),
        _ => return Err(AppError::not_found("not found")),
    };
    let nc_id = nc_id.ok_or_else(|| AppError::not_found("not found"))?;
    let object = svc.object(nc_id).await?;
    match (method.as_str(), tag) {
        ("PROPFIND", None) => {
            let depth = super::depth(&req);
            let props = super::read_propfind(req)
                .await
                .map_err(|_| AppError::bad_request("invalid PROPFIND body"))?;
            if depth > 0 {
                svc.may_ask(&props)?;
            }
            let tags = if depth == 0 {
                Vec::new()
            } else {
                svc.tags_of(object).await?
            };
            let names = requested(props, false);
            let mut out = vec![collection_response(relations_href(nc_id, None), &names)];
            out.extend(tags.iter().map(|t| {
                tag_response(
                    relations_href(nc_id, Some(t.id)),
                    t,
                    &names,
                    svc.can_assign(t),
                    true,
                )
            }));
            Ok(super::multistatus_response(xml::multistatus(&out)))
        }
        ("PROPFIND", Some(tag_id)) => {
            let props = super::read_propfind(req)
                .await
                .map_err(|_| AppError::bad_request("invalid PROPFIND body"))?;
            let tag = svc
                .tags_of(object)
                .await?
                .into_iter()
                .find(|t| t.id == tag_id)
                .ok_or_else(|| AppError::not_found("not found"))?;
            svc.may_ask(&props)?;
            let names = requested(props, true);
            let r = tag_response(
                relations_href(nc_id, Some(tag_id)),
                &tag,
                &names,
                svc.can_assign(&tag),
                true,
            );
            Ok(super::multistatus_response(xml::multistatus(&[r])))
        }
        ("PUT", Some(tag_id)) => {
            svc.assign(nc_id, object, tag_id).await?;
            Ok(StatusCode::CREATED.into_response())
        }
        ("DELETE", Some(tag_id)) => {
            svc.unassign(nc_id, object, tag_id).await?;
            Ok(StatusCode::NO_CONTENT.into_response())
        }
        _ => Ok(StatusCode::METHOD_NOT_ALLOWED.into_response()),
    }
}

/// A tag to be made.
#[derive(Debug, PartialEq, Eq)]
struct NewTag {
    name: String,
    visible: bool,
    assignable: bool,
    groups: Vec<String>,
}

fn group_names(list: &str) -> Vec<String> {
    list.split('|').map(str::to_owned).collect()
}

/// The body of `POST systemtags/`: `name` is required and trimmed;
/// visibility and assignability default to true, as in Nextcloud.
fn parse_create(body: &[u8]) -> Result<NewTag, AppError> {
    let v: serde_json::Value =
        serde_json::from_slice(body).map_err(|_| AppError::bad_request("Invalid JSON"))?;
    let name = v
        .get("name")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|n| !n.is_empty())
        .ok_or_else(|| AppError::bad_request("Missing \"name\" attribute"))?;
    if name.chars().count() > MAX_NAME {
        return Err(AppError::bad_request("Tag name too long"));
    }
    let flag = |k: &str| {
        v.get(k)
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(true)
    };
    // One string with `|` between the names, or a list of them.
    let groups = match v.get("groups") {
        Some(serde_json::Value::String(s)) => group_names(s),
        Some(serde_json::Value::Array(a)) => a
            .iter()
            .filter_map(serde_json::Value::as_str)
            .map(str::to_owned)
            .collect(),
        _ => Vec::new(),
    };
    Ok(NewTag {
        name: name.to_owned(),
        visible: flag("userVisible"),
        assignable: flag("userAssignable"),
        groups,
    })
}

/// PROPPATCH on a tag. Nextcloud's writable properties are the name, the
/// two flags, the groups and the colour; any other makes the whole request fail
/// (403 for it, 424 for the rest) and nothing is changed.
async fn proppatch(
    svc: &SystemTags<'_>,
    tag: &Tag,
    href: String,
    updates: Vec<xml::PropUpdate>,
) -> Result<Response, AppError> {
    let (changes, unknown) = tag_changes(&updates);
    let mut r = xml::Response::new(href);
    if unknown.is_empty() {
        svc.update(tag, &changes).await?;
        for (n, _) in &updates {
            r.found(n, Value::Empty);
        }
    } else {
        for (n, _) in &updates {
            if unknown.contains(n) {
                r.with_status(n, "403 Forbidden");
            } else {
                r.with_status(n, "424 Failed Dependency");
            }
        }
    }
    Ok(super::multistatus_response(xml::multistatus(&[r])))
}

fn tag_changes(updates: &[xml::PropUpdate]) -> (TagChanges, Vec<QualifiedName>) {
    let mut c = TagChanges::default();
    let mut unknown = Vec::new();
    let flag = |v: &Option<String>| {
        v.as_deref()
            .map(|s| matches!(s.trim(), "1" | "true"))
            .unwrap_or(false)
    };
    for (n, v) in updates {
        match (n.namespace.as_str(), n.name.as_str()) {
            (OC, "display-name") => match v.as_deref().map(str::trim) {
                Some(name) if !name.is_empty() && name.chars().count() <= MAX_NAME => {
                    c.name = Some(name.to_owned())
                }
                _ => unknown.push(n.clone()),
            },
            (OC, "user-visible") => c.user_visible = Some(flag(v)),
            (OC, "user-assignable") => c.user_assignable = Some(flag(v)),
            (OC, "groups") => c.groups = Some(group_names(v.as_deref().unwrap_or_default())),
            (NC, "color") => c.color = Some(v.clone().unwrap_or_default()),
            _ => unknown.push(n.clone()),
        }
    }
    (c, unknown)
}

/// The props asked for. `allprop` on a single tag gives what Nextcloud's
/// does: the resource type and the ETag; on a listing, the children get
/// the tag props a client reads.
fn requested(props: PropFindType, single: bool) -> Vec<QualifiedName> {
    match props {
        PropFindType::Prop(names) => names,
        PropFindType::AllProp | PropFindType::PropName if single => {
            vec![qn(DAV, "resourcetype"), qn(DAV, "getetag")]
        }
        PropFindType::AllProp | PropFindType::PropName => vec![
            qn(DAV, "resourcetype"),
            qn(DAV, "getetag"),
            qn(OC, "id"),
            qn(OC, "display-name"),
            qn(OC, "user-visible"),
            qn(OC, "user-assignable"),
            qn(OC, "can-assign"),
            qn(NC, "color"),
        ],
    }
}

fn collection_response(href: String, names: &[QualifiedName]) -> xml::Response {
    let mut r = xml::Response::new(href);
    for n in names {
        if n.namespace == DAV && n.name == "resourcetype" {
            r.found(n, Value::Xml("<d:collection/>".into()));
        } else {
            r.missing(n);
        }
    }
    r
}

fn bool_text(b: bool) -> Value {
    Value::Text(if b { "true" } else { "false" }.into())
}

/// One tag. Under `systemtags/` a tag is a collection; under
/// `systemtags-relations/` its assignment is a plain resource.
fn tag_response(
    href: String,
    t: &Tag,
    names: &[QualifiedName],
    can_assign: bool,
    is_relation: bool,
) -> xml::Response {
    let mut r = xml::Response::new(href);
    for n in names {
        let value = match (n.namespace.as_str(), n.name.as_str()) {
            (DAV, "resourcetype") if is_relation => Some(Value::Empty),
            (DAV, "resourcetype") => Some(Value::Xml("<d:collection/>".into())),
            (DAV, "getetag") => Some(Value::Text(format!("\"{}\"", t.etag))),
            (OC, "id") => Some(Value::Text(t.id.to_string())),
            (OC, "display-name") => Some(Value::Text(t.name.clone())),
            (OC, "user-visible") => Some(bool_text(t.user_visible)),
            (OC, "user-assignable") => Some(bool_text(t.user_assignable)),
            (OC, "can-assign") => Some(bool_text(can_assign)),
            (OC, "groups") => Some(Value::Text(t.groups.clone())),
            (NC, "color") => Some(Value::Text(t.color.clone())),
            _ => None,
        };
        match value {
            Some(v) => r.found(n, v),
            None => r.missing(n),
        }
    }
    r
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn create_body_follows_nextcloud() {
        let new = |name: &str, visible, assignable, groups: &[&str]| NewTag {
            name: name.to_owned(),
            visible,
            assignable,
            groups: groups.iter().map(|g| (*g).to_owned()).collect(),
        };
        assert_eq!(
            parse_create(br#"{"name":"  a b  "}"#).unwrap(),
            new("a b", true, true, &[])
        );
        assert_eq!(
            parse_create(br#"{"name":"x","userVisible":false,"userAssignable":false}"#).unwrap(),
            new("x", false, false, &[])
        );
        for groups in [r#""a|b""#, r#"["a","b"]"#] {
            let body = format!(r#"{{"name":"x","userAssignable":false,"groups":{groups}}}"#);
            assert_eq!(
                parse_create(body.as_bytes()).unwrap(),
                new("x", true, false, &["a", "b"])
            );
        }
        assert!(parse_create(br#"{"userVisible":true}"#).is_err());
        assert!(parse_create(br#"{"name":"   "}"#).is_err());
        assert!(parse_create(b"not json").is_err());
        assert!(parse_create(format!(r#"{{"name":"{}"}}"#, "x".repeat(65)).as_bytes()).is_err());
    }

    #[test]
    fn proppatch_names_the_writable_props_and_refuses_the_rest() {
        let updates = vec![
            (qn(OC, "display-name"), Some(" new ".to_owned())),
            (qn(OC, "user-visible"), Some("false".to_owned())),
            (qn(OC, "user-assignable"), Some("1".to_owned())),
            (qn(NC, "color"), None),
            (qn(OC, "groups"), Some("a|b".to_owned())),
        ];
        let (c, unknown) = tag_changes(&updates);
        assert!(unknown.is_empty());
        assert_eq!(
            c,
            TagChanges {
                name: Some("new".into()),
                user_visible: Some(false),
                user_assignable: Some(true),
                color: Some(String::new()),
                groups: Some(vec!["a".into(), "b".into()]),
            }
        );
        let (_, unknown) = tag_changes(&[
            (qn(OC, "id"), Some("7".into())),
            (qn(OC, "display-name"), Some(" ".into())),
        ]);
        assert_eq!(unknown, vec![qn(OC, "id"), qn(OC, "display-name")]);
    }

    #[test]
    fn a_relation_is_a_resource_and_a_tag_a_collection() {
        let t = Tag {
            id: 3,
            name: "a&b".into(),
            user_visible: true,
            user_assignable: false,
            color: String::new(),
            etag: "e".into(),
            groups: String::new(),
            open: false,
        };
        let names = requested(PropFindType::AllProp, true);
        let tag = xml::multistatus(&[tag_response(tag_href(3), &t, &names, false, false)]);
        assert!(tag.contains("<d:resourcetype><d:collection/></d:resourcetype>"));
        assert!(tag.contains("/remote.php/dav/systemtags/3/</d:href>"));
        let rel = xml::multistatus(&[tag_response(
            relations_href(9, Some(3)),
            &t,
            &requested(PropFindType::AllProp, false),
            false,
            true,
        )]);
        assert!(rel.contains("<d:resourcetype/>"));
        assert!(rel.contains("<oc:display-name>a&amp;b</oc:display-name>"));
        assert!(rel.contains("<oc:can-assign>false</oc:can-assign>"));
    }
}
