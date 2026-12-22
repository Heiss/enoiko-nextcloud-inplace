//! Nextcloud file versions: `/remote.php/dav/versions/<uid>/…`.
//!
//! Upstream keeps no history: an overwrite drops the old content's
//! reference. The layer keeps it instead. A trigger on `storage.files`
//! (layer schema step 7) turns the old content into a row of
//! `inplace.nc_file_versions` inside the overwrite's own transaction, takes
//! a reference on its blob there, and thins the file's versions with
//! Nextcloud's automatic expiry. Deleting a version row releases the
//! reference (upstream's `storage.decrement_blob_ref`), and the rows go with
//! their file (`ON DELETE CASCADE`).
//!
//! Upstream's garbage collector and consistency jobs only count references
//! from tables they are told about. [`reference_registry`] is upstream's
//! built-in registry plus [`VersionsReferenceSource`], handed to the blob
//! handler at construction (seam in `common/di.rs`). Without it the first
//! `blobs_consistency` repair would "fix" every version's reference away
//! and the collector would then delete the content.
//!
//! The DAV surface, as Nextcloud's clients use it:
//!
//! | request | meaning |
//! |---|---|
//! | `PROPFIND versions/<fileid>` | the file's old versions, named by mtime |
//! | `GET versions/<fileid>/<ts>` | a version's content |
//! | `MOVE versions/<fileid>/<ts>` to `restore/target` | restore it |
//! | `PROPPATCH versions/<fileid>/<ts>` `nc:version-label` | label it |
//! | `DELETE versions/<fileid>/<ts>` | delete it |
//!
//! Reading needs read access to the file, everything else update access,
//! both checked by upstream's services or authorization engine below.

use std::sync::Arc;

use async_trait::async_trait;
use axum::{
    body::Body,
    extract::{Request, State},
    http::{HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use sqlx::PgPool;
use uuid::Uuid;

use super::collection;
use super::xml::{self, DAV, NC, OC, Value, qn};
use crate::application::adapters::webdav_adapter::{PropFindType, QualifiedName};
use crate::application::dtos::file_dto::FileDto;
use crate::application::ports::authorization_ports::AuthorizationEngine;
use crate::application::ports::blob_reference_ports::{
    BlobReferenceRegistry, BlobReferenceSource, RefLevel,
};
use crate::application::ports::file_ports::{FileRetrievalUseCase, StoredBlob};
use crate::common::di::AppState;
use crate::domain::errors::DomainError;
use crate::domain::services::authorization::{Permission, Resource, Subject};
use crate::interfaces::errors::AppError;

pub const PREFIX: &str = "/remote.php/dav/versions/";

// ─── blob references ─────────────────────────────────────────────────────

const ALIAS: &str = "cnt_nv";
const MANIFEST_ALIAS: &str = "cnt_nvm";

/// References held by `inplace.nc_file_versions.blob_hash`.
///
/// The same two levels as upstream's `storage.files` source, for the same
/// reason: a version's hash is a file's old content hash, so it names a
/// manifest (CDC content) or, for pre-CDC content, a whole-file blob. The
/// chunk-level term counts only the latter; counting a single-chunk
/// manifest there too would count it twice (its hash equals its chunk's).
pub struct VersionsReferenceSource {
    pool: Arc<PgPool>,
}

fn ref_sql(level: RefLevel, outer: &str) -> String {
    match level {
        RefLevel::Chunk => format!(
            "(SELECT COUNT(*) FROM inplace.nc_file_versions {ALIAS} \
             WHERE {ALIAS}.blob_hash = {outer} \
             AND NOT EXISTS (SELECT 1 FROM storage.chunk_manifests {MANIFEST_ALIAS} \
             WHERE {MANIFEST_ALIAS}.file_hash = {ALIAS}.blob_hash))"
        ),
        RefLevel::Manifest => format!(
            "(SELECT COUNT(*) FROM inplace.nc_file_versions {ALIAS} \
             WHERE {ALIAS}.blob_hash = {outer})"
        ),
    }
}

fn exists_sql(level: RefLevel, outer: &str) -> String {
    match level {
        RefLevel::Chunk => format!(
            "EXISTS (SELECT 1 FROM inplace.nc_file_versions {ALIAS} \
             WHERE {ALIAS}.blob_hash = {outer} \
             AND NOT EXISTS (SELECT 1 FROM storage.chunk_manifests {MANIFEST_ALIAS} \
             WHERE {MANIFEST_ALIAS}.file_hash = {ALIAS}.blob_hash))"
        ),
        RefLevel::Manifest => format!(
            "EXISTS (SELECT 1 FROM inplace.nc_file_versions {ALIAS} \
             WHERE {ALIAS}.blob_hash = {outer})"
        ),
    }
}

#[async_trait]
impl BlobReferenceSource for VersionsReferenceSource {
    fn source_name(&self) -> &'static str {
        "nc_file_versions"
    }

    fn ref_count_sql(&self, level: RefLevel, outer_hash_expr: &str) -> Option<String> {
        Some(ref_sql(level, outer_hash_expr))
    }

    fn ref_exists_sql(&self, level: RefLevel, outer_hash_expr: &str) -> Option<String> {
        Some(exists_sql(level, outer_hash_expr))
    }

    async fn count_references(&self, blob_hash: &str) -> Result<u64, DomainError> {
        let n: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM inplace.nc_file_versions WHERE blob_hash = $1",
        )
        .bind(blob_hash)
        .fetch_one(self.pool.as_ref())
        .await
        .map_err(|e| {
            DomainError::internal_error("BlobRefSource", format!("versions count: {e}"))
        })?;
        Ok(n.max(0) as u64)
    }

    async fn list_referenced_blobs(
        &self,
        cursor: Option<Vec<u8>>,
        limit: usize,
    ) -> Result<(Vec<String>, Option<Vec<u8>>), DomainError> {
        // Paged by the row id: stable under concurrent inserts.
        let after: i64 = match cursor {
            Some(bytes) => {
                let arr: [u8; 8] = bytes.as_slice().try_into().map_err(|_| {
                    DomainError::internal_error("BlobRefSource", "bad versions cursor")
                })?;
                i64::from_be_bytes(arr)
            }
            None => 0,
        };
        let rows: Vec<(i64, String)> = sqlx::query_as(
            "SELECT id, blob_hash FROM inplace.nc_file_versions
              WHERE id > $1 ORDER BY id LIMIT $2",
        )
        .bind(after)
        .bind(limit as i64)
        .fetch_all(self.pool.as_ref())
        .await
        .map_err(|e| DomainError::internal_error("BlobRefSource", format!("versions page: {e}")))?;
        let next = rows
            .last()
            .map(|(id, _)| id.to_be_bytes().to_vec())
            .filter(|_| rows.len() == limit);
        Ok((rows.into_iter().map(|(_, h)| h).collect(), next))
    }
}

/// Upstream's built-in reference registry plus the versions table: what the
/// blob handler, the collector and the consistency jobs must all agree on
/// (seam in `common/di.rs`, where the blob handler is built).
pub fn reference_registry(pool: Arc<PgPool>) -> Arc<BlobReferenceRegistry> {
    let mut registry =
        crate::infrastructure::repositories::pg::blob_reference_sources::built_in_registry(
            pool.clone(),
        );
    registry.register(Arc::new(VersionsReferenceSource { pool }));
    Arc::new(registry)
}

/// Record a version that did not come from an overwrite (the Nextcloud
/// importer), taking its blob reference in the same transaction. `blob_hash`
/// must already be in the blob store. Returns `false`, writing nothing, when
/// it is not.
#[allow(clippy::too_many_arguments)]
pub async fn insert_version(
    pool: &PgPool,
    file_id: Uuid,
    blob_hash: &str,
    size: i64,
    mime_type: &str,
    version_ts: i64,
    author: Option<Uuid>,
    label: &str,
) -> Result<bool, sqlx::Error> {
    let mut tx = pool.begin().await?;
    let unmatched: Vec<String> = sqlx::query_scalar("SELECT storage.add_blob_references($1)")
        .bind(vec![blob_hash.to_owned()])
        .fetch_one(&mut *tx)
        .await?;
    if !unmatched.is_empty() {
        tx.rollback().await?;
        return Ok(false);
    }
    sqlx::query(
        "INSERT INTO inplace.nc_file_versions
             (file_id, blob_hash, size, mime_type, version_ts, author, label)
         VALUES ($1, $2, $3, $4, $5, $6, $7)",
    )
    .bind(file_id)
    .bind(blob_hash)
    .bind(size)
    .bind(mime_type)
    .bind(version_ts)
    .bind(author)
    .bind(label)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(true)
}

// ─── service ─────────────────────────────────────────────────────────────

/// One stored version.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct Version {
    pub id: i64,
    pub blob_hash: String,
    pub size: i64,
    pub mime_type: String,
    pub version_ts: i64,
    pub label: String,
    /// The author's Nextcloud uid, when the author still exists.
    pub author_uid: Option<String>,
}

const VERSION_COLUMNS: &str = "v.id, v.blob_hash, v.size, v.mime_type, v.version_ts, v.label,
        COALESCE(n.nc_uid, u.username) AS author_uid
   FROM inplace.nc_file_versions v
   LEFT JOIN auth.users u ON u.id = v.author
   LEFT JOIN inplace.nc_uids n ON n.user_id = v.author";

/// The version operations, each authorised for `caller` on the file.
struct Versions<'a> {
    state: &'a Arc<AppState>,
    pool: &'a PgPool,
    caller: Uuid,
}

impl Versions<'_> {
    /// The file with Nextcloud id `nc_id`, if the caller may read it.
    async fn file(&self, nc_id: i64) -> Result<FileDto, AppError> {
        let not_found = || AppError::not_found("file not found");
        let nc = self.state.nextcloud.as_ref().ok_or_else(not_found)?;
        let file_id = nc
            .file_ids
            .get_oxicloud_id(nc_id)
            .await
            .map_err(|_| not_found())?;
        self.state
            .applications
            .file_retrieval_service
            .get_file_with_perms(&file_id, Subject::User(self.caller))
            .await
            .map_err(|_| not_found())
    }

    async fn require_update(&self, file: &FileDto) -> Result<Uuid, AppError> {
        let id = Uuid::parse_str(&file.id).map_err(|_| AppError::not_found("file not found"))?;
        self.state
            .authorization
            .require(
                Subject::User(self.caller),
                Permission::Update,
                Resource::File(id),
            )
            .await?;
        Ok(id)
    }

    async fn list(&self, file: &FileDto) -> Result<Vec<Version>, AppError> {
        sqlx::query_as::<_, Version>(&format!(
            "SELECT {VERSION_COLUMNS}
              WHERE v.file_id = $1::uuid
              ORDER BY v.version_ts DESC, v.id DESC"
        ))
        .bind(&file.id)
        .fetch_all(self.pool)
        .await
        .map_err(db_error)
    }

    /// The newest version named `ts` (two can share a second until the
    /// next expiry pass removes the older).
    async fn one(&self, file: &FileDto, ts: i64) -> Result<Version, AppError> {
        sqlx::query_as::<_, Version>(&format!(
            "SELECT {VERSION_COLUMNS}
              WHERE v.file_id = $1::uuid AND v.version_ts = $2
              ORDER BY v.id DESC LIMIT 1"
        ))
        .bind(&file.id)
        .bind(ts)
        .fetch_optional(self.pool)
        .await
        .map_err(db_error)?
        .ok_or_else(|| AppError::not_found("version not found"))
    }

    /// Make version `v` the file's content again. The current content
    /// becomes a version itself (the trigger), as in Nextcloud.
    async fn restore(&self, file: &FileDto, v: &Version) -> Result<(), AppError> {
        // The upload service takes ownership of exactly one reference and
        // releases it on any failure, including a refused authorization.
        self.state
            .core
            .blob_handler
            .add_reference(&v.blob_hash)
            .await?;
        self.state
            .applications
            .file_upload_service
            .update_file_content_by_id_with_perms(
                self.caller,
                &file.id,
                StoredBlob {
                    hash: v.blob_hash.clone(),
                    size: v.size.max(0) as u64,
                    is_new_blob: false,
                },
                Some(v.version_ts),
                None,
            )
            .await?;
        Ok(())
    }

    async fn delete(&self, file: &FileDto, v: &Version) -> Result<(), AppError> {
        self.require_update(file).await?;
        sqlx::query("DELETE FROM inplace.nc_file_versions WHERE id = $1")
            .bind(v.id)
            .execute(self.pool)
            .await
            .map_err(db_error)?;
        Ok(())
    }

    async fn set_label(&self, file: &FileDto, v: &Version, label: &str) -> Result<(), AppError> {
        self.require_update(file).await?;
        sqlx::query("UPDATE inplace.nc_file_versions SET label = $2 WHERE id = $1")
            .bind(v.id)
            .bind(label)
            .execute(self.pool)
            .await
            .map_err(db_error)?;
        Ok(())
    }
}

fn db_error(e: sqlx::Error) -> AppError {
    AppError::internal_error(format!("file versions: {e}"))
}

// ─── DAV ─────────────────────────────────────────────────────────────────

/// What a request path names, below `/remote.php/dav/versions/<uid>/`.
#[derive(Debug, PartialEq, Eq)]
enum Target {
    /// `versions/<fileid>`
    File(i64),
    /// `versions/<fileid>/<ts>`
    Version(i64, i64),
    /// `restore/target`, only ever a MOVE destination
    Restore,
}

fn target(rest: &[String]) -> Option<Target> {
    match rest {
        [v, id] if v == "versions" => id.parse().ok().map(Target::File),
        [v, id, ts] if v == "versions" => Some(Target::Version(id.parse().ok()?, ts.parse().ok()?)),
        [r, t] if r == "restore" && t == "target" => Some(Target::Restore),
        _ => None,
    }
}

fn href(uid: &str, tail: &str) -> String {
    format!(
        "{}{PREFIX}{}/{tail}",
        crate::common::config::server_base_path(),
        urlencoding::encode(uid)
    )
}

pub async fn handle(State(state): State<Arc<AppState>>, req: Request) -> Response {
    match dispatch(&state, req).await {
        Ok(r) => r,
        Err(e) => e.into_response(),
    }
}

async fn dispatch(state: &Arc<AppState>, req: Request) -> Result<Response, AppError> {
    let session =
        super::session(&req).ok_or_else(|| AppError::unauthorized("authentication required"))?;
    let segs = collection::segments_after(&req, PREFIX)
        .ok_or_else(|| AppError::bad_request("invalid path"))?;
    let Some((url_user, rest)) = segs.split_first() else {
        return Err(AppError::not_found("not found"));
    };
    if !super::is_own(&session, url_user) {
        return Err(AppError::not_found("not found"));
    }
    let uid = super::uid(&session).to_owned();
    let pool = state
        .db_pool
        .clone()
        .ok_or_else(|| AppError::internal_error("no database"))?;
    let svc = Versions {
        state,
        pool: &pool,
        caller: session.user.id,
    };
    let method = req.method().as_str().to_owned();
    if method == "OPTIONS" {
        let mut r = StatusCode::OK.into_response();
        r.headers_mut().insert(
            header::ALLOW,
            HeaderValue::from_static("OPTIONS, GET, HEAD, DELETE, PROPFIND, PROPPATCH, MOVE"),
        );
        r.headers_mut()
            .insert("DAV", HeaderValue::from_static("1, 3"));
        return Ok(r);
    }
    let target = target(rest).ok_or_else(|| AppError::not_found("not found"))?;
    match (method.as_str(), target) {
        ("PROPFIND", Target::File(nc_id)) => {
            let depth = super::depth(&req);
            let props = super::read_propfind(req)
                .await
                .map_err(|_| AppError::bad_request("invalid PROPFIND body"))?;
            let file = svc.file(nc_id).await?;
            let versions = if depth == 0 {
                Vec::new()
            } else {
                svc.list(&file).await?
            };
            Ok(propfind(&uid, nc_id, None, &versions, props))
        }
        ("PROPFIND", Target::Version(nc_id, ts)) => {
            let props = super::read_propfind(req)
                .await
                .map_err(|_| AppError::bad_request("invalid PROPFIND body"))?;
            let file = svc.file(nc_id).await?;
            let v = svc.one(&file, ts).await?;
            Ok(propfind(&uid, nc_id, Some(v), &[], props))
        }
        ("GET" | "HEAD", Target::Version(nc_id, ts)) => {
            let file = svc.file(nc_id).await?;
            let v = svc.one(&file, ts).await?;
            content(state, &v, method == "HEAD").await
        }
        ("MOVE", Target::Version(nc_id, ts)) => {
            let dest = req
                .headers()
                .get("destination")
                .and_then(|d| d.to_str().ok())
                .unwrap_or_default();
            if !is_restore_destination(dest, &uid) {
                return Err(AppError::forbidden("versions can only be restored"));
            }
            let file = svc.file(nc_id).await?;
            let v = svc.one(&file, ts).await?;
            svc.restore(&file, &v).await?;
            Ok(StatusCode::NO_CONTENT.into_response())
        }
        ("DELETE", Target::Version(nc_id, ts)) => {
            let file = svc.file(nc_id).await?;
            let v = svc.one(&file, ts).await?;
            svc.delete(&file, &v).await?;
            Ok(StatusCode::NO_CONTENT.into_response())
        }
        ("PROPPATCH", Target::Version(nc_id, ts)) => {
            let body = axum::body::to_bytes(req.into_body(), 64 * 1024)
                .await
                .map_err(|_| AppError::bad_request("body too large"))?;
            let label =
                label_of(&body).ok_or_else(|| AppError::bad_request("no nc:version-label"))?;
            let file = svc.file(nc_id).await?;
            let v = svc.one(&file, ts).await?;
            svc.set_label(&file, &v, &label).await?;
            let mut r = xml::Response::new(href(&uid, &format!("versions/{nc_id}/{ts}")));
            r.found(&qn(NC, "version-label"), Value::Empty);
            Ok(super::multistatus_response(xml::multistatus(&[r])))
        }
        _ => Ok(StatusCode::METHOD_NOT_ALLOWED.into_response()),
    }
}

/// `Destination` names this user's `restore/target`, as an absolute URL or
/// a path.
fn is_restore_destination(dest: &str, uid: &str) -> bool {
    let path = match dest.find("://") {
        Some(i) => dest[i + 3..].find('/').map_or("", |j| &dest[i + 3 + j..]),
        None => dest,
    };
    let want = href(uid, "restore/target");
    path.trim_end_matches('/') == want
        || urlencoding::decode(path).is_ok_and(|p| p.trim_end_matches('/') == want)
}

/// The text of `nc:version-label` in a PROPPATCH `set`, `""` for `remove`;
/// `None` when the body does not name the label. Parsed here rather than
/// with upstream's PROPPATCH parser, which trims text around entity
/// references (`Final &amp; done` came back as `Final&done`).
fn label_of(body: &[u8]) -> Option<String> {
    use quick_xml::events::Event;
    let mut reader = quick_xml::NsReader::from_reader(body);
    let mut buf = Vec::new();
    let (mut in_remove, mut depth_in_label) = (false, 0u32);
    let mut found: Option<String> = None;
    let mut text = String::new();
    let is_label = |r: &quick_xml::NsReader<&[u8]>, name: quick_xml::name::QName| {
        let (ns, local) = r.resolver().resolve_element(name);
        matches!(ns, quick_xml::name::ResolveResult::Bound(n) if n.as_ref() == NC.as_bytes())
            && local.as_ref() == b"version-label"
    };
    loop {
        match reader.read_event_into(&mut buf).ok()? {
            Event::Start(e) => {
                if depth_in_label > 0 {
                    depth_in_label += 1;
                } else if is_label(&reader, e.name()) {
                    depth_in_label = 1;
                    text.clear();
                } else if e.local_name().as_ref() == b"remove" {
                    in_remove = true;
                }
            }
            Event::Empty(e) if depth_in_label == 0 && is_label(&reader, e.name()) => {
                found = Some(String::new());
            }
            Event::Text(t) if depth_in_label > 0 => text.push_str(&t.decode().ok()?),
            Event::CData(t) if depth_in_label > 0 => {
                text.push_str(std::str::from_utf8(&t).ok()?);
            }
            Event::GeneralRef(r) if depth_in_label > 0 => {
                if let Ok(Some(c)) = r.resolve_char_ref() {
                    text.push(c);
                } else {
                    text.push(match r.decode().ok()?.as_ref() {
                        "amp" => '&',
                        "lt" => '<',
                        "gt" => '>',
                        "apos" => '\'',
                        "quot" => '"',
                        _ => return None,
                    });
                }
            }
            Event::End(e) => {
                if depth_in_label > 0 {
                    depth_in_label -= 1;
                    if depth_in_label == 0 {
                        found = Some(if in_remove {
                            String::new()
                        } else {
                            text.trim().to_owned()
                        });
                    }
                } else if e.local_name().as_ref() == b"remove" {
                    in_remove = false;
                }
            }
            Event::Eof => break,
            _ => {}
        }
        buf.clear();
    }
    found
}

fn requested(props: PropFindType) -> Vec<QualifiedName> {
    match props {
        PropFindType::Prop(names) => names,
        PropFindType::AllProp | PropFindType::PropName => vec![
            qn(DAV, "resourcetype"),
            qn(DAV, "getcontentlength"),
            qn(DAV, "getcontenttype"),
            qn(DAV, "getlastmodified"),
            qn(DAV, "getetag"),
            qn(NC, "version-label"),
            qn(NC, "version-author"),
            qn(NC, "has-preview"),
        ],
    }
}

fn propfind(
    uid: &str,
    nc_id: i64,
    single: Option<Version>,
    children: &[Version],
    props: PropFindType,
) -> Response {
    let names = requested(props);
    let mut out = Vec::new();
    match single {
        Some(v) => out.push(version_response(uid, nc_id, &v, &names)),
        None => {
            let mut r = xml::Response::new(href(uid, &format!("versions/{nc_id}/")));
            for n in &names {
                if n.namespace == DAV && n.name == "resourcetype" {
                    r.found(n, Value::Xml("<d:collection/>".into()));
                } else {
                    r.missing(n);
                }
            }
            out.push(r);
            out.extend(
                children
                    .iter()
                    .map(|v| version_response(uid, nc_id, v, &names)),
            );
        }
    }
    super::multistatus_response(xml::multistatus(&out))
}

fn version_response(uid: &str, nc_id: i64, v: &Version, names: &[QualifiedName]) -> xml::Response {
    let mut r = xml::Response::new(href(uid, &format!("versions/{nc_id}/{}", v.version_ts)));
    for n in names {
        let value = match (n.namespace.as_str(), n.name.as_str()) {
            (DAV, "resourcetype") => Some(Value::Empty),
            (DAV, "getcontentlength") | (OC, "size") => Some(Value::Text(v.size.to_string())),
            (DAV, "getcontenttype") => Some(Value::Text(v.mime_type.clone())),
            (DAV, "getlastmodified") => Some(Value::Text(http_date(v.version_ts))),
            (DAV, "getetag") => Some(Value::Text(format!("\"{}\"", etag(v)))),
            (NC, "version-label") => Some(Value::Text(v.label.clone())),
            (NC, "version-author") => v.author_uid.clone().map(Value::Text),
            (NC, "has-preview") => Some(Value::Text("false".into())),
            _ => None,
        };
        match value {
            Some(value) => r.found(n, value),
            None => r.missing(n),
        }
    }
    r
}

fn etag(v: &Version) -> String {
    format!(
        "{}-{}",
        &v.blob_hash[..v.blob_hash.len().min(16)],
        v.version_ts
    )
}

fn http_date(secs: i64) -> String {
    let mut buf = [0u8; 31];
    crate::common::fmt::rfc2822_utc(&mut buf, secs)
        .map(str::to_owned)
        .unwrap_or_default()
}

async fn content(state: &Arc<AppState>, v: &Version, head: bool) -> Result<Response, AppError> {
    let body = if head {
        Body::empty()
    } else {
        Body::from_stream(
            state
                .core
                .blob_handler
                .read_blob_stream(&v.blob_hash)
                .await?,
        )
    };
    let mut r = Response::new(body);
    let h = r.headers_mut();
    if let Ok(ct) = HeaderValue::from_str(&v.mime_type) {
        h.insert(header::CONTENT_TYPE, ct);
    }
    h.insert(header::CONTENT_LENGTH, HeaderValue::from(v.size.max(0)));
    if let Ok(lm) = HeaderValue::from_str(&http_date(v.version_ts)) {
        h.insert(header::LAST_MODIFIED, lm);
    }
    if let Ok(et) = HeaderValue::from_str(&format!("\"{}\"", etag(v))) {
        h.insert(header::ETAG, et);
    }
    Ok(r)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| x.to_string()).collect()
    }

    #[test]
    fn targets() {
        assert_eq!(target(&s(&["versions", "42"])), Some(Target::File(42)));
        assert_eq!(
            target(&s(&["versions", "42", "1767225600"])),
            Some(Target::Version(42, 1767225600))
        );
        assert_eq!(target(&s(&["restore", "target"])), Some(Target::Restore));
        assert_eq!(target(&s(&["versions", "x"])), None);
        assert_eq!(target(&s(&["versions"])), None);
    }

    #[test]
    fn restore_destination_accepts_url_and_path_only_for_this_user() {
        assert!(is_restore_destination(
            "https://h.example/remote.php/dav/versions/Alice/restore/target",
            "Alice"
        ));
        assert!(is_restore_destination(
            "/remote.php/dav/versions/Alice/restore/target",
            "Alice"
        ));
        assert!(!is_restore_destination(
            "/remote.php/dav/versions/bob/restore/target",
            "Alice"
        ));
        assert!(!is_restore_destination(
            "/remote.php/dav/files/Alice/x",
            "Alice"
        ));
    }

    #[test]
    fn label_set_and_remove() {
        let set = br#"<d:propertyupdate xmlns:d="DAV:" xmlns:nc="http://nextcloud.org/ns"><d:set><d:prop><nc:version-label>Final &amp; done</nc:version-label></d:prop></d:set></d:propertyupdate>"#;
        assert_eq!(label_of(set).as_deref(), Some("Final & done"));
        let remove = br#"<d:propertyupdate xmlns:d="DAV:" xmlns:nc="http://nextcloud.org/ns"><d:remove><d:prop><nc:version-label/></d:prop></d:remove></d:propertyupdate>"#;
        assert_eq!(label_of(remove).as_deref(), Some(""));
        assert_eq!(label_of(b"<d:propertyupdate xmlns:d=\"DAV:\"/>"), None);
    }

    /// The registry the blob handler gets must still contain every upstream
    /// source: dropping one would let the collector reap live content.
    #[tokio::test]
    async fn registry_extends_upstream_sources() {
        let pool = Arc::new(
            sqlx::postgres::PgPoolOptions::new()
                .connect_lazy("postgres://unused@localhost/unused")
                .expect("lazy pool"),
        );
        let ours = reference_registry(pool.clone());
        let upstream =
            crate::infrastructure::repositories::pg::blob_reference_sources::built_in_registry(
                pool,
            );
        let names = |r: &BlobReferenceRegistry| {
            r.sources()
                .iter()
                .map(|s| s.source_name())
                .collect::<Vec<_>>()
        };
        let mut want = names(&upstream);
        want.push("nc_file_versions");
        assert_eq!(names(&ours), want);
        for level in RefLevel::ALL {
            assert!(
                ours.ref_count_expr(level, "b.hash")
                    .contains("inplace.nc_file_versions")
            );
            assert!(
                ours.no_reference_predicate(level, "b.hash")
                    .is_some_and(|p| p.contains("inplace.nc_file_versions"))
            );
        }
    }
}
