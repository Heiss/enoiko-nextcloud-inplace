//! System tags on the files tree: the `nc:system-tags` property and the
//! `oc:systemtag` rule of the `oc:filter-files` REPORT.
//!
//! Measured on the 35.0.4 reference (decision `nc-system-tags.md`):
//!
//! * `nc:system-tags` lists a node's tags, each as
//!   `<nc:system-tag oc:id oc:user-visible oc:user-assignable oc:can-assign
//!   nc:color>name</nc:system-tag>`, sorted by name; an untagged node
//!   answers `<nc:system-tags/>`. Invisible tags only for admins.
//! * Several `oc:systemtag` rules are an AND. A rule naming a tag that does
//!   not exist, or that the caller cannot see, is `412`.
//!
//! The property is added to upstream's streamed listing response by
//! response (one query per page), keyed by `oc:fileid`, so upstream's
//! writers stay untouched. Only when the request asks for it: upstream
//! always writes its whole property set, and the extra query is not free.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use axum::body::{self, Body};
use axum::http::{Request, Response, StatusCode};
use chrono::Utc;
use quick_xml::events::Event;
use sqlx::PgPool;
use uuid::Uuid;

use super::photo_props;
use super::systemtags::is_admin;
use super::xml::escape;
use crate::application::dtos::display_helpers::ResourceCategory;
use crate::application::dtos::favorites_dto::{FavoriteItemDto, ItemKind};
use crate::application::dtos::user_dto::CurrentCaller;
use crate::application::ports::favorites_ports::FavoritesUseCase;
use crate::common::di::AppState;
use crate::inplace::multistatus::{find_bytes, map_response_batches};
use crate::interfaces::errors::AppError;
use crate::interfaces::nextcloud::session::NcSession;

/// Upstream's limit for a PROPFIND or REPORT body.
const BODY_LIMIT: usize = 64 * 1024;

/// A request that asked for properties this layer adds.
pub struct TagProps {
    /// For `nc:system-tags`: whether the caller is an admin, and who it is.
    tags: Option<(bool, Uuid)>,
    /// `nc:lock*` (`super::super::file_locks`).
    locks: bool,
    /// The caller, when `oc:comments-*` were asked for.
    comments: Option<Uuid>,
    /// The caller, when `nc:reminder-due-date` was asked for.
    reminders: Option<Uuid>,
    /// The caller, when `nc:rich-workspace*` was asked for, and whether the
    /// `…-flat` ones were (`crate::inplace::rich_workspace`).
    workspace: Option<(Uuid, bool)>,
    /// `d:supportedlock`: long, so only when asked for.
    supportedlock: bool,
    /// `oc:checksums` (`super::checksums`).
    checksums: bool,
    /// `oc:size` and `d:quota-*` of folders (`super::folder_sizes`). Asked
    /// for too by a request that names no properties.
    sizes: bool,
    /// The caller, when `oc:share-types` or `nc:sharees` was asked for
    /// (`super::share_props`).
    shares: Option<Uuid>,
    photos: photo_props::Asked,
    /// The caller, when `nc:note` was asked for (`share_notes`).
    notes: Option<Uuid>,
}

/// What the reference answers for every file and folder: exclusive and
/// shared write locks (`LOCK` is served on this surface).
const SUPPORTEDLOCK: &str = "<d:supportedlock><d:lockentry><d:lockscope><d:exclusive/></d:lockscope>\
<d:locktype><d:write/></d:locktype></d:lockentry><d:lockentry><d:lockscope><d:shared/></d:lockscope>\
<d:locktype><d:write/></d:locktype></d:lockentry></d:supportedlock>";

/// Seam: read the body of a PROPFIND or REPORT on the files tree and put it
/// back, noting whether it asks for `nc:system-tags` or for what a photo
/// says about itself, or whether a video has a still ([`photo_props`]).
pub async fn requested(
    req: Request<Body>,
    caller: &CurrentCaller,
) -> Result<(Request<Body>, Option<TagProps>), AppError> {
    if !matches!(req.method().as_str(), "PROPFIND" | "REPORT") {
        return Ok((req, None));
    }
    let (parts, b) = req.into_parts();
    let bytes = body::to_bytes(b, BODY_LIMIT)
        .await
        .map_err(|e| AppError::bad_request(format!("Failed to read body: {e}")))?;
    let names = |name: &str| names_element(&bytes, name);
    let asked = TagProps {
        tags: names("system-tags").then(|| (is_admin(caller), caller.id)),
        locks: names("lock"),
        comments: ["comments-count", "comments-unread", "comments-href"]
            .into_iter()
            .any(names)
            .then_some(caller.id),
        reminders: names("reminder-due-date").then_some(caller.id),
        workspace: {
            let flat = names("rich-workspace-flat") || names("rich-workspace-file-flat");
            (flat || names("rich-workspace") || names("rich-workspace-file"))
                .then_some((caller.id, flat))
        },
        supportedlock: names("supportedlock"),
        checksums: names("checksums"),
        sizes: ["size", "quota-used-bytes", "quota-available-bytes"]
            .into_iter()
            .any(names)
            || (parts.method.as_str() == "PROPFIND" && !names("prop")),
        shares: ["share-types", "sharees"]
            .into_iter()
            .any(names)
            .then_some(caller.id),
        photos: photo_props::Asked::by(names),
        notes: names("note").then_some(caller.id),
    };
    let req = Request::from_parts(parts, Body::from(bytes));
    let any = asked.tags.is_some()
        || asked.locks
        || asked.comments.is_some()
        || asked.reminders.is_some()
        || asked.workspace.is_some()
        || asked.supportedlock
        || asked.checksums
        || asked.sizes
        || asked.shares.is_some()
        || asked.photos.any()
        || asked.notes.is_some();
    Ok((req, any.then_some(asked)))
}

/// Whether the XML in `body` has an element with this local name.
fn names_element(body: &[u8], local: &str) -> bool {
    let mut reader = quick_xml::Reader::from_reader(body);
    let mut buf = Vec::new();
    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e) | Event::Empty(e))
                if e.local_name().as_ref() == local.as_bytes() =>
            {
                return true;
            }
            Ok(Event::Eof) | Err(_) => return false,
            _ => {}
        }
        buf.clear();
    }
}

#[derive(sqlx::FromRow)]
struct Tagged {
    nc_id: i64,
    id: i64,
    name: String,
    user_visible: bool,
    user_assignable: bool,
    can_assign: bool,
    color: String,
}

impl TagProps {
    /// Add what was asked for to every response of a 207 that has an
    /// `oc:fileid`.
    pub fn apply(self, state: &Arc<AppState>, r: Response<Body>) -> Response<Body> {
        let r = if self.locks {
            crate::inplace::file_locks::decorate(state, r)
        } else {
            r
        };
        let Self {
            tags,
            comments,
            reminders,
            workspace,
            supportedlock,
            checksums,
            sizes,
            shares,
            photos,
            notes,
            ..
        } = self;
        if tags.is_none()
            && comments.is_none()
            && reminders.is_none()
            && workspace.is_none()
            && !supportedlock
            && !checksums
            && !sizes
            && shares.is_none()
            && !photos.any()
            && notes.is_none()
        {
            return r;
        }
        let Some(pool) = state.db_pool.clone() else {
            return r;
        };
        if r.status() != StatusCode::MULTI_STATUS {
            return r;
        }
        let state = state.clone();
        map_response_batches(r, move |mut blocks| {
            let pool = pool.clone();
            let state = state.clone();
            async move {
                if let Some(user) = comments {
                    blocks = decorate_comments(&pool, user, blocks).await;
                }
                if let Some((admin, caller)) = tags {
                    blocks = decorate(&pool, admin, caller, blocks).await;
                }
                if photos.any() {
                    blocks = photo_props::decorate(&pool, photos, blocks).await;
                }
                if let Some(user) = reminders {
                    blocks = decorate_reminders(&pool, user, blocks).await;
                }
                if let Some((user, flat)) = workspace {
                    blocks =
                        crate::inplace::rich_workspace::decorate(&state, &pool, user, flat, blocks)
                            .await;
                }
                if checksums {
                    blocks = super::checksums::decorate(&pool, blocks).await;
                }
                if let Some(user) = shares {
                    blocks = super::share_props::decorate(&pool, user, blocks).await;
                }
                if let Some(user) = notes {
                    blocks = crate::inplace::share_notes::decorate(&pool, user, blocks).await;
                }
                if sizes {
                    blocks = super::folder_sizes::decorate(&pool, blocks).await;
                }
                if supportedlock {
                    blocks = blocks
                        .into_iter()
                        .map(|b| match file_id(&b) {
                            Some(_) => insert_props(b, SUPPORTEDLOCK),
                            None => b,
                        })
                        .collect();
                }
                blocks
            }
        })
    }
}

async fn decorate(pool: &PgPool, admin: bool, caller: Uuid, blocks: Vec<Vec<u8>>) -> Vec<Vec<u8>> {
    let ids: Vec<Option<i64>> = blocks.iter().map(|b| file_id(b)).collect();
    let wanted: Vec<i64> = ids.iter().flatten().copied().collect();
    let rows = if wanted.is_empty() {
        Vec::new()
    } else {
        match tags_of(pool, &wanted, admin, caller).await {
            Ok(rows) => rows,
            Err(e) => {
                // Presentational: a listing without tags beats a failed sync.
                tracing::warn!(target: "oxicloud::nc", "nc:system-tags lookup failed: {e}");
                return blocks;
            }
        }
    };
    let mut by_id: HashMap<i64, String> = HashMap::new();
    for t in &rows {
        by_id.entry(t.nc_id).or_default().push_str(&format!(
            "<nc:system-tag oc:can-assign=\"{}\" oc:id=\"{}\" \
             oc:user-assignable=\"{}\" oc:user-visible=\"{}\" nc:color=\"{}\">{}</nc:system-tag>",
            t.can_assign,
            t.id,
            t.user_assignable,
            t.user_visible,
            escape(&t.color),
            escape(&t.name),
        ));
    }
    blocks
        .into_iter()
        .zip(ids)
        .map(|(b, id)| match id {
            Some(id) => insert_props(
                b,
                &match by_id.get(&id) {
                    Some(t) => format!("<nc:system-tags>{t}</nc:system-tags>"),
                    None => "<nc:system-tags/>".to_owned(),
                },
            ),
            None => b,
        })
        .collect()
}

/// `oc:comments-count`, `oc:comments-href` and the real
/// `oc:comments-unread` (upstream's extras write a constant `0`) on every
/// response with an `oc:fileid` (`super::comments`).
async fn decorate_comments(pool: &PgPool, user: Uuid, blocks: Vec<Vec<u8>>) -> Vec<Vec<u8>> {
    let ids: Vec<Option<i64>> = blocks.iter().map(|b| file_id(b)).collect();
    let wanted: Vec<i64> = ids.iter().flatten().copied().collect();
    let counts = if wanted.is_empty() {
        HashMap::new()
    } else {
        match super::comments::counts(pool, user, &wanted).await {
            Ok(c) => c,
            Err(e) => {
                tracing::warn!(target: "oxicloud::nc", "comment counts lookup failed: {e}");
                return blocks;
            }
        }
    };
    blocks
        .into_iter()
        .zip(ids)
        .map(|(b, id)| match id {
            Some(id) => with_comments(b, id, counts.get(&id).copied().unwrap_or((0, 0))),
            None => b,
        })
        .collect()
}

fn with_comments(block: Vec<u8>, nc_id: i64, (count, unread): (i64, i64)) -> Vec<u8> {
    const UNREAD: &[u8] = b"<oc:comments-unread>0</oc:comments-unread>";
    let mut block = block;
    if let Some(at) = find_bytes(&block, UNREAD) {
        let real = format!("<oc:comments-unread>{unread}</oc:comments-unread>");
        block.splice(at..at + UNREAD.len(), real.into_bytes());
    }
    let props = format!(
        "<oc:comments-count>{count}</oc:comments-count><oc:comments-href>{}</oc:comments-href>",
        escape(&super::comments::href_for(nc_id))
    );
    insert_props(block, &props)
}

/// `nc:reminder-due-date`: the caller's reminder on the node, as the
/// reference writes it, else empty
/// (`crate::inplace::reminders`).
async fn decorate_reminders(pool: &PgPool, user: Uuid, blocks: Vec<Vec<u8>>) -> Vec<Vec<u8>> {
    let ids: Vec<Option<i64>> = blocks.iter().map(|b| file_id(b)).collect();
    let wanted: Vec<i64> = ids.iter().flatten().copied().collect();
    let due = if wanted.is_empty() {
        HashMap::new()
    } else {
        match crate::inplace::reminders::due_dates(pool, user, &wanted).await {
            Ok(d) => d,
            Err(e) => {
                tracing::warn!(target: "oxicloud::nc", "reminder lookup failed: {e}");
                return blocks;
            }
        }
    };
    blocks
        .into_iter()
        .zip(ids)
        .map(|(b, id)| match id {
            Some(id) => {
                let at = due
                    .get(&id)
                    .map(|d| crate::inplace::reminders::atom(*d))
                    .unwrap_or_default();
                insert_props(
                    b,
                    &format!("<nc:reminder-due-date>{at}</nc:reminder-due-date>"),
                )
            }
            None => b,
        })
        .collect()
}

pub(crate) fn file_id(block: &[u8]) -> Option<i64> {
    const OPEN: &[u8] = b"<oc:fileid>";
    let start = find_bytes(block, OPEN)? + OPEN.len();
    let len = find_bytes(&block[start..], b"<")?;
    std::str::from_utf8(&block[start..start + len])
        .ok()?
        .parse()
        .ok()
}

/// Put properties before the first `</d:prop>` (the 200 propstat).
pub(crate) fn insert_props(block: Vec<u8>, prop: &str) -> Vec<u8> {
    let Some(at) = find_bytes(&block, b"</d:prop>") else {
        return block;
    };
    let mut out = Vec::with_capacity(block.len() + prop.len());
    out.extend_from_slice(&block[..at]);
    out.extend_from_slice(prop.as_bytes());
    out.extend_from_slice(&block[at..]);
    out
}

async fn tags_of(
    pool: &PgPool,
    nc_ids: &[i64],
    admin: bool,
    caller: Uuid,
) -> Result<Vec<Tagged>, sqlx::Error> {
    sqlx::query_as::<_, Tagged>(
        "WITH n AS (
             SELECT id, object_type, object_id FROM storage.nextcloud_object_ids
              WHERE id = ANY($1)
         )
         SELECT n.id AS nc_id, t.id, t.name, t.user_visible, t.user_assignable, t.color,
                $2 OR inplace.nc_may_assign_tag(t.id, $3) AS can_assign
           FROM n
           JOIN inplace.nc_systemtag_objects o
             ON (n.object_type = 'file' AND o.file_id = n.object_id)
             OR (n.object_type = 'folder' AND o.folder_id = n.object_id)
           JOIN inplace.nc_systemtags t ON t.id = o.tag_id
          WHERE t.user_visible OR $2
          ORDER BY n.id, LOWER(t.name), t.id",
    )
    .bind(nc_ids)
    .bind(admin)
    .bind(caller)
    .fetch_all(pool)
    .await
}

/// The rules of an `oc:filter-files` body: `oc:systemtag` ids and whether
/// `oc:favorite` asks for favorites only.
#[derive(Debug, Default, PartialEq, Eq)]
struct Rules {
    tags: Vec<i64>,
    favorite: bool,
}

fn rules(body: &str) -> Result<Rules, AppError> {
    let mut reader = quick_xml::Reader::from_str(body);
    let mut out = Rules::default();
    let mut current: Option<Vec<u8>> = None;
    loop {
        match reader.read_event() {
            Ok(Event::Start(e)) => current = Some(e.local_name().as_ref().to_vec()),
            Ok(Event::Text(t)) => {
                let text = t
                    .decode()
                    .map_err(|_| AppError::bad_request("Invalid XML"))?;
                let text = text.trim();
                match current.as_deref() {
                    Some(b"systemtag") => out.tags.push(
                        text.parse()
                            .map_err(|_| AppError::bad_request("Invalid system tag id"))?,
                    ),
                    Some(b"favorite") => out.favorite |= text == "1",
                    _ => {}
                }
            }
            Ok(Event::End(_)) => current = None,
            Ok(Event::Eof) => return Ok(out),
            Err(_) => return Err(AppError::bad_request("Invalid XML")),
            _ => {}
        }
    }
}

/// Seam: the items an `oc:filter-files` REPORT with `oc:systemtag` rules
/// answers, as upstream's favorites filter consumes them, plus the
/// caller's real favorites among them. `None` without such rules.
///
/// Only the caller's own tree: upstream's emit loop drops what lies
/// outside the chroot, and items below share mounts are not searched yet.
pub async fn filter_files(
    state: &Arc<AppState>,
    session: &NcSession,
    body: &str,
) -> Result<Option<(Vec<FavoriteItemDto>, HashSet<String>)>, AppError> {
    let r = rules(body)?;
    if r.tags.is_empty() {
        return Ok(None);
    }
    let pool = state
        .db_pool
        .clone()
        .ok_or_else(|| AppError::internal_error("no database"))?;
    let admin = is_admin(&session.user);
    let known: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM inplace.nc_systemtags WHERE id = ANY($1) AND (user_visible OR $2)",
    )
    .bind(&r.tags)
    .bind(admin)
    .fetch_one(pool.as_ref())
    .await
    .map_err(|e| AppError::internal_error(format!("system tags: {e}")))?;
    let distinct: HashSet<i64> = r.tags.iter().copied().collect();
    if known != distinct.len() as i64 {
        return Err(AppError::precondition_failed(
            "Cannot filter by non-existing tag",
        ));
    }
    let chroot = session.require_chroot()?;
    let tags: Vec<i64> = distinct.into_iter().collect();
    let found: Vec<(Option<Uuid>, Option<Uuid>)> = sqlx::query_as(
        "SELECT o.file_id, o.folder_id
           FROM inplace.nc_systemtag_objects o
           LEFT JOIN storage.files fi ON fi.id = o.file_id
           LEFT JOIN storage.folders fo ON fo.id = o.folder_id
          WHERE o.tag_id = ANY($1)
            AND COALESCE(fi.drive_id, fo.drive_id) = $2
            AND NOT COALESCE(fi.is_trashed, fo.is_trashed, FALSE)
          GROUP BY o.file_id, o.folder_id
         HAVING count(DISTINCT o.tag_id) = cardinality($1)",
    )
    .bind(&tags)
    .bind(chroot.drive_id)
    .fetch_all(pool.as_ref())
    .await
    .map_err(|e| AppError::internal_error(format!("system tags: {e}")))?;
    let items: Vec<(String, ItemKind)> = found
        .into_iter()
        .filter_map(|row| match row {
            (Some(f), _) => Some((f.to_string(), ItemKind::File)),
            (None, Some(d)) => Some((d.to_string(), ItemKind::Folder)),
            _ => None,
        })
        .collect();
    let favorites = match state.favorites_service.as_ref() {
        Some(svc) if !items.is_empty() => {
            let pairs: Vec<(&str, &str)> = items
                .iter()
                .map(|(id, k)| (id.as_str(), kind_str(*k)))
                .collect();
            svc.batch_check_favorites(session.user.id, &pairs)
                .await
                .unwrap_or_default()
        }
        _ => HashSet::new(),
    };
    let user_id = session.user.id.to_string();
    let now = Utc::now();
    let out = items
        .into_iter()
        .filter(|(id, _)| !r.favorite || favorites.contains(id))
        .map(|(item_id, item_type)| FavoriteItemDto {
            id: String::new(),
            user_id: user_id.clone(),
            item_id,
            item_type,
            created_at: now,
            item_name: None,
            item_size: None,
            item_mime_type: None,
            parent_id: None,
            modified_at: None,
            item_path: None,
            category: ResourceCategory::Folder,
        })
        .collect();
    Ok(Some((out, favorites)))
}

fn kind_str(k: ItemKind) -> &'static str {
    match k {
        ItemKind::File => "file",
        ItemKind::Folder => "folder",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_property_goes_into_the_ok_propstat() {
        let b = b"<d:response><d:href>/x</d:href><d:propstat><d:prop><oc:fileid>7</oc:fileid></d:prop></d:propstat></d:response>".to_vec();
        assert_eq!(file_id(&b), Some(7));
        let out = String::from_utf8(insert_props(b, "<nc:system-tags/>")).unwrap();
        assert!(
            out.contains("<oc:fileid>7</oc:fileid><nc:system-tags/></d:prop>"),
            "{out}"
        );
    }

    #[test]
    fn rules_are_read_whatever_the_prefix() {
        let body = r#"<a:filter-files xmlns:a="http://owncloud.org/ns"><a:filter-rules>
            <a:systemtag>3</a:systemtag><a:systemtag> 5 </a:systemtag><a:favorite>1</a:favorite>
            </a:filter-rules></a:filter-files>"#;
        assert_eq!(
            rules(body).unwrap(),
            Rules {
                tags: vec![3, 5],
                favorite: true
            }
        );
        assert!(names_element(br#"<d:propfind xmlns:d="DAV:" xmlns:n="http://nextcloud.org/ns"><d:prop><n:system-tags/></d:prop></d:propfind>"#, "system-tags"));
        assert!(!names_element(
            b"<d:propfind xmlns:d=\"DAV:\"><d:allprop/></d:propfind>",
            "system-tags"
        ));
    }
}
