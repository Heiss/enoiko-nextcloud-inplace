//! Nextcloud's WebDAV `SEARCH` (RFC 5323 basicsearch) at `/remote.php/dav/`.
//!
//! The Android and iOS apps fill their media tab, their search, "recently
//! modified", favourites and "find this file id" with it: a `basicsearch`
//! whose scope is `/files/<uid>[/<folder>]` and whose `where` combines
//! comparisons on the content type, the name, the modification time, the
//! size, the file id, the favourite flag and the collection test.
//! Upstream answered only a name search below `files/<uid>/`, which took the
//! first literal of any query as a name, so the media tab of the apps
//! stayed empty. Decision `inplace/docs/decisions/nc-dav-search.md`.
//!
//! What the reference does (measured), and this module with it:
//!
//! * `like` is case-insensitive (`%`, `_`), `eq` exact; `gt`/`gte`/`lt`/
//!   `lte` on times take Unix seconds or an ISO 8601 / HTTP date;
//!   `and`/`or`/`not` nest; `is-collection` tests for folders.
//! * The scope folder itself is not a result; folders are, with the
//!   content type `httpd/unix-directory`, size 0 and no upload time.
//! * Results are ordered by the `orderby` properties (names by byte
//!   value), then by file id; without `orderby`, by file id. The layer
//!   numbers files when a client first sees them, so creation time stands
//!   in for the file id there. `nresults`
//!   cuts the list; `firstresult` is ignored, as on the reference.
//! * A property the search cannot compare is a 400 with Nextcloud's
//!   message; a scope that is not one of the caller's folders is Sabre's
//!   500 "Search is only supported on directories".
//!
//! Candidates are found in SQL inside the caller's own drive below the
//! scope folder. Each result is then rendered by a `PROPFIND` (depth 0,
//! the selected properties) through `files::own_dav`, the Nextcloud
//! WebDAV handler — so every property, and the read check on every
//! result, is exactly what a PROPFIND gives. Items in shares mounted into
//! the caller's tree are not searched.

use std::collections::BTreeMap;
use std::sync::Arc;

use axum::{
    body::Body,
    extract::Request,
    http::{StatusCode, header},
    response::Response,
};
use chrono::DateTime;
use futures::StreamExt;
use sqlx::Row;

use super::xml::{DAV, NC, OC, qn};
use crate::application::adapters::webdav_adapter::QualifiedName;
use crate::common::di::AppState;
use crate::interfaces::nextcloud::session::{NcSession, SharedNcSession};

/// At most this many results, whatever `nresults` asks.
const MAX_RESULTS: i64 = 1000;
/// PROPFINDs rendered at once.
const RENDER_CONCURRENCY: usize = 8;

// ───────────────────────────── a small DOM ─────────────────────────────

#[derive(Debug, Default, Clone)]
pub(super) struct Node {
    ns: String,
    pub(super) name: String,
    pub(super) text: String,
    pub(super) children: Vec<Node>,
    attributes: Vec<(String, String)>,
}

impl Node {
    pub(super) fn is(&self, ns: &str, name: &str) -> bool {
        self.ns == ns && self.name == name
    }
    pub(super) fn qualified(&self) -> QualifiedName {
        qn(&self.ns, &self.name)
    }
    pub(super) fn attribute(&self, name: &str) -> Option<&str> {
        self.attributes
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, v)| v.as_str())
    }
    pub(super) fn child(&self, ns: &str, name: &str) -> Option<&Node> {
        self.children.iter().find(|c| c.is(ns, name))
    }
    /// The first child of any name in DAV: whose local name is `name`.
    fn local(&self, name: &str) -> Option<&Node> {
        self.children.iter().find(|c| c.name == name)
    }
}

/// How deep a request may be nested. The apps stay below ten.
const MAX_DEPTH: usize = 64;

pub(super) fn parse(body: &[u8]) -> Option<Node> {
    use quick_xml::events::Event;
    use quick_xml::name::ResolveResult;
    let mut reader = quick_xml::NsReader::from_reader(body);
    let mut buf = Vec::new();
    let mut stack: Vec<Node> = vec![Node::default()];
    let name_of = |r: &quick_xml::NsReader<&[u8]>, n: quick_xml::name::QName| {
        let (ns, local) = r.resolver().resolve_element(n);
        let ns = match ns {
            ResolveResult::Bound(n) => String::from_utf8_lossy(n.as_ref()).into_owned(),
            _ => String::new(),
        };
        (ns, String::from_utf8_lossy(local.as_ref()).into_owned())
    };
    let attributes_of = |e: &quick_xml::events::BytesStart<'_>| {
        e.attributes()
            .flatten()
            .map(|a| {
                let text = |b: &[u8]| String::from_utf8_lossy(b).into_owned();
                (text(a.key.as_ref()), text(&a.value))
            })
            .collect::<Vec<_>>()
    };
    loop {
        match reader.read_event_into(&mut buf).ok()? {
            Event::Start(e) => {
                if stack.len() > MAX_DEPTH {
                    return None;
                }
                let (ns, name) = name_of(&reader, e.name());
                let attributes = attributes_of(&e);
                stack.push(Node {
                    ns,
                    name,
                    attributes,
                    ..Default::default()
                });
            }
            Event::Empty(e) => {
                let (ns, name) = name_of(&reader, e.name());
                let attributes = attributes_of(&e);
                stack.last_mut()?.children.push(Node {
                    ns,
                    name,
                    attributes,
                    ..Default::default()
                });
            }
            Event::End(_) => {
                let done = stack.pop()?;
                stack.last_mut()?.children.push(done);
            }
            Event::Text(t) => stack.last_mut()?.text.push_str(&t.decode().ok()?),
            Event::CData(t) => stack
                .last_mut()?
                .text
                .push_str(std::str::from_utf8(&t).ok()?),
            Event::GeneralRef(r) => {
                let c = match r.resolve_char_ref() {
                    Ok(Some(c)) => c,
                    _ => match r.decode().ok()?.as_ref() {
                        "amp" => '&',
                        "lt" => '<',
                        "gt" => '>',
                        "apos" => '\'',
                        "quot" => '"',
                        _ => return None,
                    },
                };
                stack.last_mut()?.text.push(c);
            }
            Event::Eof => break,
            _ => {}
        }
        buf.clear();
    }
    let mut root = stack.pop()?;
    root.children.pop()
}

// ───────────────────────────── the query ───────────────────────────────

/// A property the search can compare.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Prop {
    Name,
    Mime,
    Modified,
    Size,
    FileId,
    Favorite,
    Upload,
    Creation,
    LastActivity,
    Owner,
}

impl Prop {
    fn of(n: &Node) -> Option<Self> {
        Some(match (n.ns.as_str(), n.name.as_str()) {
            (DAV, "displayname") => Prop::Name,
            (DAV, "getcontenttype") => Prop::Mime,
            (DAV, "getlastmodified") => Prop::Modified,
            (DAV, "getcontentlength") | (OC, "size") => Prop::Size,
            (OC, "fileid") => Prop::FileId,
            (OC, "favorite") => Prop::Favorite,
            (NC, "upload_time") => Prop::Upload,
            (NC, "creation_time") => Prop::Creation,
            (NC, "last_activity") => Prop::LastActivity,
            (OC, "owner-id") => Prop::Owner,
            _ => return None,
        })
    }

    /// The column in the candidate rows.
    fn column(self) -> &'static str {
        match self {
            Prop::Name => "name",
            Prop::Mime => "mime",
            Prop::Modified => "mtime",
            Prop::Size => "size",
            Prop::FileId => "ncid",
            Prop::Favorite => "fav",
            Prop::Upload => "upload",
            Prop::Creation => "(upload * 0)",
            Prop::LastActivity => "GREATEST(mtime, upload)",
            Prop::Owner => "TRUE",
        }
    }

    fn is_time(self) -> bool {
        matches!(
            self,
            Prop::Modified | Prop::Upload | Prop::Creation | Prop::LastActivity
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Cmp {
    Eq,
    Like,
    Gt,
    Gte,
    Lt,
    Lte,
}

#[derive(Debug, Clone, PartialEq)]
pub(super) enum Expr {
    And(Vec<Expr>),
    Or(Vec<Expr>),
    Not(Box<Expr>),
    Collection,
    Compare(Cmp, Prop, String),
}

#[derive(Debug, PartialEq)]
pub(super) struct Query {
    /// The selected properties, `(namespace, local name)`.
    pub select: Vec<(String, String)>,
    /// The scope below `files/<uid>`, without slashes at the ends.
    pub scope_user: String,
    pub scope_path: String,
    pub infinite: bool,
    pub filter: Option<Expr>,
    pub order: Vec<(Prop, bool)>,
    pub limit: i64,
}

#[derive(Debug, PartialEq)]
pub(super) enum Refusal {
    /// Not a basicsearch Nextcloud would take.
    Malformed,
    /// A property the search cannot compare.
    Property,
}

fn expr(n: &Node) -> Result<Expr, Refusal> {
    if n.ns != DAV {
        return Err(Refusal::Malformed);
    }
    let cmp = match n.name.as_str() {
        "and" => {
            return Ok(Expr::And(
                n.children.iter().map(expr).collect::<Result<_, _>>()?,
            ));
        }
        "or" => {
            return Ok(Expr::Or(
                n.children.iter().map(expr).collect::<Result<_, _>>()?,
            ));
        }
        "not" => {
            let inner = n.children.first().ok_or(Refusal::Malformed)?;
            return Ok(Expr::Not(Box::new(expr(inner)?)));
        }
        "is-collection" => return Ok(Expr::Collection),
        "eq" => Cmp::Eq,
        "like" => Cmp::Like,
        "gt" => Cmp::Gt,
        "gte" => Cmp::Gte,
        "lt" => Cmp::Lt,
        "lte" => Cmp::Lte,
        _ => return Err(Refusal::Malformed),
    };
    let prop_node = n
        .child(DAV, "prop")
        .and_then(|p| p.children.first())
        .ok_or(Refusal::Malformed)?;
    let prop = Prop::of(prop_node).ok_or(Refusal::Property)?;
    let literal = n.child(DAV, "literal").ok_or(Refusal::Malformed)?;
    Ok(Expr::Compare(cmp, prop, literal.text.trim().to_owned()))
}

/// `/files/<uid>[/<path>]`, absolute or below the DAV root, as the apps
/// send it.
fn scope(href: &str) -> Option<(String, String)> {
    let href = href.trim();
    let path = &href[href.find("/files/")? + "/files/".len()..];
    let decoded = urlencoding::decode(path).ok()?;
    let trimmed = decoded.trim_matches('/');
    let (user, rest) = trimmed.split_once('/').unwrap_or((trimmed, ""));
    if user.is_empty() {
        return None;
    }
    Some((user.to_owned(), rest.trim_matches('/').to_owned()))
}

pub(super) fn query(body: &[u8]) -> Result<Query, Refusal> {
    let root = parse(body).ok_or(Refusal::Malformed)?;
    if !root.is(DAV, "searchrequest") {
        return Err(Refusal::Malformed);
    }
    let basic = root.child(DAV, "basicsearch").ok_or(Refusal::Malformed)?;
    let select = basic
        .child(DAV, "select")
        .and_then(|s| s.child(DAV, "prop"))
        .map(|p| {
            p.children
                .iter()
                .map(|c| (c.ns.clone(), c.name.clone()))
                .collect()
        })
        .unwrap_or_default();
    let scope_node = basic
        .child(DAV, "from")
        .and_then(|f| f.child(DAV, "scope"))
        .ok_or(Refusal::Malformed)?;
    let (scope_user, scope_path) = scope_node
        .child(DAV, "href")
        .and_then(|h| scope(&h.text))
        .ok_or(Refusal::Malformed)?;
    let infinite = scope_node
        .child(DAV, "depth")
        .is_none_or(|d| d.text.trim().eq_ignore_ascii_case("infinity"));
    let filter = match basic.child(DAV, "where") {
        Some(w) => match w.children.first() {
            Some(e) => Some(expr(e)?),
            None => None,
        },
        None => None,
    };
    let mut order = Vec::new();
    if let Some(ob) = basic.child(DAV, "orderby") {
        for o in ob.children.iter().filter(|o| o.is(DAV, "order")) {
            let Some(p) = o.child(DAV, "prop").and_then(|p| p.children.first()) else {
                continue;
            };
            let prop = Prop::of(p).ok_or(Refusal::Property)?;
            order.push((prop, o.child(DAV, "descending").is_some()));
        }
    }
    let limit = basic
        .child(DAV, "limit")
        .and_then(|l| l.local("nresults"))
        .and_then(|n| n.text.trim().parse::<i64>().ok())
        .filter(|n| *n > 0)
        .map_or(MAX_RESULTS, |n| n.min(MAX_RESULTS));
    Ok(Query {
        select,
        scope_user,
        scope_path,
        infinite,
        filter,
        order,
        limit,
    })
}

// ───────────────────────────── SQL ─────────────────────────────────────

/// A bound value.
#[derive(Debug, PartialEq)]
pub(super) enum Param {
    Text(String),
    Int(i64),
}

/// Unix seconds from Nextcloud's literal forms.
fn seconds(literal: &str) -> Option<i64> {
    let l = literal.trim();
    if let Ok(n) = l.parse::<i64>() {
        return Some(n);
    }
    if let Ok(f) = l.parse::<f64>() {
        return Some(f as i64);
    }
    DateTime::parse_from_rfc3339(l)
        .or_else(|_| DateTime::parse_from_rfc2822(l))
        .map(|d| d.timestamp())
        .ok()
}

fn truthy(literal: &str) -> bool {
    matches!(literal.trim(), "1" | "true" | "yes")
}

/// The SQL condition for `e`, binding literals into `params` as `$n`
/// after `offset` fixed parameters.
pub(super) fn sql(e: &Expr, params: &mut Vec<Param>, offset: usize, uid: &str) -> String {
    let bind = |p: Param, params: &mut Vec<Param>| {
        params.push(p);
        format!("${}", offset + params.len())
    };
    match e {
        Expr::And(v) if v.is_empty() => "TRUE".into(),
        Expr::Or(v) if v.is_empty() => "FALSE".into(),
        Expr::And(v) => format!(
            "({})",
            v.iter()
                .map(|x| sql(x, params, offset, uid))
                .collect::<Vec<_>>()
                .join(" AND ")
        ),
        Expr::Or(v) => format!(
            "({})",
            v.iter()
                .map(|x| sql(x, params, offset, uid))
                .collect::<Vec<_>>()
                .join(" OR ")
        ),
        Expr::Not(x) => format!("(NOT {})", sql(x, params, offset, uid)),
        Expr::Collection => "(kind = 'folder')".into(),
        Expr::Compare(cmp, prop, lit) => {
            let col = prop.column();
            match prop {
                Prop::Name | Prop::Mime => match cmp {
                    Cmp::Like => {
                        let p = bind(Param::Text(lit.clone()), params);
                        format!("({col} ILIKE {p})")
                    }
                    Cmp::Eq => {
                        let p = bind(Param::Text(lit.clone()), params);
                        format!("({col} = {p})")
                    }
                    _ => {
                        let p = bind(Param::Text(lit.clone()), params);
                        format!("({col} COLLATE \"C\" {} {p})", op(*cmp))
                    }
                },
                Prop::Favorite => {
                    let want = truthy(lit);
                    match cmp {
                        Cmp::Eq | Cmp::Like => {
                            if want {
                                "(fav)".into()
                            } else {
                                "(NOT fav)".into()
                            }
                        }
                        _ => "FALSE".into(),
                    }
                }
                Prop::Owner => {
                    // Every candidate is in the caller's own drive.
                    let mine = super::super::nc_uid::url_user_matches(lit, uid);
                    match cmp {
                        Cmp::Eq | Cmp::Like => if mine { "TRUE" } else { "FALSE" }.into(),
                        _ => "FALSE".into(),
                    }
                }
                _ => {
                    let value = if prop.is_time() {
                        seconds(lit)
                    } else {
                        lit.trim().parse::<i64>().ok()
                    };
                    let Some(v) = value else {
                        return "FALSE".into();
                    };
                    let p = bind(Param::Int(v), params);
                    let o = if *cmp == Cmp::Like { "=" } else { op(*cmp) };
                    format!("({col} {o} {p})")
                }
            }
        }
    }
}

fn op(c: Cmp) -> &'static str {
    match c {
        Cmp::Eq | Cmp::Like => "=",
        Cmp::Gt => ">",
        Cmp::Gte => ">=",
        Cmp::Lt => "<",
        Cmp::Lte => "<=",
    }
}

pub(super) fn order_sql(order: &[(Prop, bool)]) -> String {
    let mut parts: Vec<String> = order
        .iter()
        .map(|(p, desc)| {
            let col = match p {
                Prop::Name | Prop::Mime => format!("{} COLLATE \"C\"", p.column()),
                _ => p.column().to_owned(),
            };
            format!("{col} {}", if *desc { "DESC" } else { "ASC" })
        })
        .collect();
    // Ties, and no order at all, by file id in the first direction.
    // Nextcloud numbers files as they are made; the layer numbers them
    // when a client first sees them, so creation time stands in for it.
    let dir = if order.first().is_some_and(|(_, d)| *d) {
        "DESC"
    } else {
        "ASC"
    };
    parts.push(format!("created {dir}, ncid {dir} NULLS LAST"));
    parts.join(", ")
}

/// The candidate rows: files and folders of `drive` below the folder
/// `scope` (`$2`, its `lpath`; `$3`, its id), not trashed and not below a
/// trashed folder. `$1` drive, `$4` the caller.
const CANDIDATES: &str = "
WITH scope AS (SELECT $2::ltree AS lpath, $3::uuid AS id),
items AS (
    SELECT 'file' AS kind, f.id, f.name, fo.path AS parent_path, f.mime_type AS mime,
           f.size, EXTRACT(EPOCH FROM f.content_modified_at)::bigint AS mtime,
           EXTRACT(EPOCH FROM f.created_at)::bigint AS upload,
           n.id AS ncid, fo.lpath AS lpath, f.folder_id AS parent_id,
           f.created_at AS created
      FROM storage.files f
      JOIN storage.folders fo ON fo.id = f.folder_id
      LEFT JOIN storage.nextcloud_object_ids n ON n.object_type = 'file' AND n.object_id = f.id
     WHERE f.drive_id = $1 AND NOT f.is_trashed AND NOT fo.is_trashed
       AND fo.lpath <@ (SELECT lpath FROM scope)
    UNION ALL
    SELECT 'folder', fo.id, fo.name, p.path, 'httpd/unix-directory',
           0, EXTRACT(EPOCH FROM fo.content_modified_at)::bigint, 0,
           n.id, fo.lpath, fo.parent_id, fo.created_at
      FROM storage.folders fo
      JOIN storage.folders p ON p.id = fo.parent_id
      LEFT JOIN storage.nextcloud_object_ids n ON n.object_type = 'folder' AND n.object_id = fo.id
     WHERE fo.drive_id = $1 AND NOT fo.is_trashed AND fo.id <> (SELECT id FROM scope)
       AND fo.lpath <@ (SELECT lpath FROM scope)
),
rows AS (
    SELECT i.*, EXISTS (SELECT 1 FROM auth.user_favorites uf
                         WHERE uf.user_id = $4 AND uf.item_id = i.id::text) AS fav
      FROM items i
     WHERE NOT EXISTS (SELECT 1 FROM storage.folders t
                        WHERE t.drive_id = $1 AND t.is_trashed AND i.lpath <@ t.lpath)
)
SELECT kind, name, parent_path FROM rows";

// ───────────────────────────── the handler ─────────────────────────────

fn plain(status: StatusCode, msg: &str) -> Response {
    Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, "text/plain; charset=utf-8")
        .body(Body::from(msg.to_owned()))
        .unwrap_or_default()
}

pub(in crate::inplace) fn sabre_error(status: StatusCode, exception: &str, msg: &str) -> Response {
    let body = format!(
        "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<d:error xmlns:d=\"DAV:\" \
         xmlns:s=\"http://sabredav.org/ns\">\n  <s:exception>{exception}</s:exception>\n  \
         <s:message>{}</s:message>\n</d:error>\n",
        super::xml::escape(msg)
    );
    Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, "application/xml; charset=utf-8")
        .body(Body::from(body))
        .unwrap_or_default()
}

fn not_a_directory() -> Response {
    sabre_error(
        StatusCode::INTERNAL_SERVER_ERROR,
        "InvalidArgumentException",
        "Search is only supported on directories",
    )
}

/// `SEARCH /remote.php/dav/` for the session `session`.
pub async fn handle(state: Arc<AppState>, session: Arc<NcSession>, req: Request) -> Response {
    let Ok(body) = axum::body::to_bytes(req.into_body(), 1_048_576).await else {
        return super::status(StatusCode::PAYLOAD_TOO_LARGE);
    };
    let q = match query(&body) {
        Ok(q) => q,
        Err(Refusal::Property) => {
            return plain(
                StatusCode::BAD_REQUEST,
                "requested search property is not a valid property for this scope",
            );
        }
        Err(Refusal::Malformed) => return super::status(StatusCode::BAD_REQUEST),
    };
    if !super::is_own(&session, &q.scope_user) {
        tracing::info!(
            target: "audit",
            event = "nc_search.rejected",
            reason = "foreign_scope",
            caller_id = %session.user.id,
            "👮🏻‍♂️ DAV SEARCH refused: scope is not the caller's files",
        );
        return not_a_directory();
    }
    let Some(pool) = state.db_pool.as_deref() else {
        return super::status(StatusCode::SERVICE_UNAVAILABLE);
    };
    let Ok(chroot) = session.require_chroot() else {
        return not_a_directory();
    };
    // `FolderDto.path` carries a leading `/`, `storage.folders.path` none.
    let root = chroot.path.trim_matches('/');
    let scope_path = if q.scope_path.is_empty() {
        root.to_owned()
    } else {
        format!("{root}/{}", q.scope_path)
    };
    let scope_row = sqlx::query(
        "SELECT id, lpath::text AS lpath FROM storage.folders
          WHERE drive_id = $1 AND path = $2 AND NOT is_trashed",
    )
    .bind(chroot.drive_id)
    .bind(&scope_path)
    .fetch_optional(pool)
    .await;
    let (scope_id, scope_lpath): (uuid::Uuid, String) = match scope_row {
        Ok(Some(r)) => (r.get("id"), r.get("lpath")),
        Ok(None) => return not_a_directory(),
        Err(e) => {
            tracing::warn!(target: "oxicloud::inplace", error = %e, "DAV SEARCH scope lookup failed");
            return super::status(StatusCode::INTERNAL_SERVER_ERROR);
        }
    };

    let mut params = Vec::new();
    let mut conditions = Vec::new();
    if !q.infinite {
        conditions.push("parent_id = $3".to_owned());
    }
    if let Some(f) = &q.filter {
        conditions.push(sql(f, &mut params, 4, super::uid(&session)));
    }
    let mut text = CANDIDATES.to_owned();
    if !conditions.is_empty() {
        text.push_str(" WHERE ");
        text.push_str(&conditions.join(" AND "));
    }
    text.push_str(&format!(
        " ORDER BY {} LIMIT {}",
        order_sql(&q.order),
        q.limit
    ));
    let mut sq = sqlx::query(&text)
        .bind(chroot.drive_id)
        .bind(&scope_lpath)
        .bind(scope_id)
        .bind(session.user.id);
    for p in params {
        sq = match p {
            Param::Text(t) => sq.bind(t),
            Param::Int(i) => sq.bind(i),
        };
    }
    let rows = match sq.fetch_all(pool).await {
        Ok(r) => r,
        Err(e) => {
            tracing::warn!(target: "oxicloud::inplace", error = %e, "DAV SEARCH query failed");
            return super::status(StatusCode::INTERNAL_SERVER_ERROR);
        }
    };

    let mut subpaths = Vec::with_capacity(rows.len());
    for r in &rows {
        let name: String = r.get("name");
        let parent: String = r.get("parent_path");
        let internal = format!("{}/{}", parent.trim_end_matches('/'), name);
        if let Some(sub) =
            crate::interfaces::nextcloud::webdav_handler::strip_chroot_prefix(chroot, &internal)
        {
            subpaths.push(sub.trim_matches('/').to_owned());
        }
    }
    render(
        state,
        SharedNcSession::from_arc(session),
        &q.select,
        subpaths,
    )
    .await
}

/// The multistatus of a depth-0 PROPFIND per result, in order.
async fn render(
    state: Arc<AppState>,
    session: SharedNcSession,
    select: &[(String, String)],
    subpaths: Vec<String>,
) -> Response {
    let propfind = propfind_body(select);
    let parts: Vec<Option<(String, String)>> = futures::stream::iter(subpaths)
        .map(|sub| {
            let state = state.clone();
            let session = session.clone();
            let body = propfind.clone();
            async move {
                let headers = [
                    ("depth", "0".to_owned()),
                    ("content-type", "application/xml".to_owned()),
                ];
                let resp = super::super::files::own_dav(
                    &state,
                    &session,
                    "PROPFIND",
                    &sub,
                    &headers,
                    Body::from(body),
                )
                .await
                .ok()?;
                if resp.status() != StatusCode::MULTI_STATUS {
                    return None;
                }
                let bytes = axum::body::to_bytes(resp.into_body(), 16 * 1_048_576)
                    .await
                    .ok()?;
                split_multistatus(&String::from_utf8_lossy(&bytes))
            }
        })
        .buffered(RENDER_CONCURRENCY)
        .collect()
        .await;
    let mut namespaces: BTreeMap<String, String> = BTreeMap::new();
    for (p, ns) in [
        ("d", DAV),
        ("s", "http://sabredav.org/ns"),
        ("oc", OC),
        ("nc", NC),
    ] {
        namespaces.insert(p.to_owned(), ns.to_owned());
    }
    let mut inner = String::new();
    for (attrs, responses) in parts.into_iter().flatten() {
        for (prefix, uri) in xmlns(&attrs) {
            namespaces.entry(prefix).or_insert(uri);
        }
        inner.push_str(&responses);
    }
    let decl: String = namespaces
        .iter()
        .map(|(p, u)| format!(" xmlns:{p}=\"{}\"", super::xml::escape(u)))
        .collect();
    let body = format!("<?xml version=\"1.0\"?>\n<d:multistatus{decl}>{inner}</d:multistatus>");
    Response::builder()
        .status(StatusCode::MULTI_STATUS)
        .header(header::CONTENT_TYPE, "application/xml; charset=utf-8")
        .body(Body::from(body))
        .unwrap_or_default()
}

/// A PROPFIND asking for `select`, or `allprop` when nothing is selected.
fn propfind_body(select: &[(String, String)]) -> String {
    if select.is_empty() {
        return "<?xml version=\"1.0\"?><d:propfind xmlns:d=\"DAV:\"><d:allprop/></d:propfind>"
            .into();
    }
    let mut namespaces: Vec<&str> = Vec::new();
    let mut props = String::new();
    for (ns, name) in select {
        let i = match namespaces.iter().position(|n| n == ns) {
            Some(i) => i,
            None => {
                namespaces.push(ns);
                namespaces.len() - 1
            }
        };
        props.push_str(&format!("<x{i}:{name}/>"));
    }
    let decl: String = namespaces
        .iter()
        .enumerate()
        .map(|(i, n)| format!(" xmlns:x{i}=\"{}\"", super::xml::escape(n)))
        .collect();
    format!(
        "<?xml version=\"1.0\"?><d:propfind xmlns:d=\"DAV:\"{decl}><d:prop>{props}</d:prop></d:propfind>"
    )
}

/// The attributes of a multistatus's start tag and what it contains.
fn split_multistatus(xml: &str) -> Option<(String, String)> {
    let start = xml.find("<d:multistatus")?;
    let open_end = start + xml[start..].find('>')?;
    let attrs = xml[start + "<d:multistatus".len()..open_end]
        .trim_end_matches('/')
        .to_owned();
    if xml[..=open_end].ends_with("/>") {
        return Some((attrs, String::new()));
    }
    let close = xml.rfind("</d:multistatus>")?;
    Some((attrs, xml[open_end + 1..close].to_owned()))
}

/// `xmlns:prefix="uri"` pairs of a start tag's attributes.
fn xmlns(attrs: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut rest = attrs;
    while let Some(i) = rest.find("xmlns:") {
        rest = &rest[i + "xmlns:".len()..];
        let Some(eq) = rest.find('=') else { break };
        let prefix = rest[..eq].trim().to_owned();
        let after = rest[eq + 1..].trim_start();
        let Some(quote) = after.chars().next().filter(|c| *c == '"' || *c == '\'') else {
            break;
        };
        let Some(end) = after[1..].find(quote) else {
            break;
        };
        out.push((prefix, after[1..1 + end].to_owned()));
        rest = &after[1 + end..];
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const GALLERY: &str = r#"<?xml version="1.0"?>
<d:searchrequest xmlns:d="DAV:" xmlns:oc="http://owncloud.org/ns" xmlns:nc="http://nextcloud.org/ns">
 <d:basicsearch>
  <d:select><d:prop><d:getcontenttype/><oc:fileid/><nc:upload_time/></d:prop></d:select>
  <d:from><d:scope><d:href>/files/Alice</d:href><d:depth>infinity</d:depth></d:scope></d:from>
  <d:where><d:and>
   <d:lt><d:prop><d:getlastmodified/></d:prop><d:literal>1700000000</d:literal></d:lt>
   <d:or>
    <d:like><d:prop><d:getcontenttype/></d:prop><d:literal>image/%</d:literal></d:like>
    <d:like><d:prop><d:getcontenttype/></d:prop><d:literal>video/%</d:literal></d:like>
   </d:or>
  </d:and></d:where>
  <d:orderby><d:order><d:prop><d:getlastmodified/></d:prop><d:descending/></d:order></d:orderby>
  <d:limit><d:nresults>150</d:nresults></d:limit>
 </d:basicsearch>
</d:searchrequest>"#;

    /// The Android media tab's query (android-library `NcSearchMethod`,
    /// `GALLERY_SEARCH` with a timestamp): upstream read its first
    /// literal, `1700000000`, as a file name.
    #[test]
    fn the_gallery_query_parses() {
        let q = query(GALLERY.as_bytes()).unwrap();
        assert_eq!(q.scope_user, "Alice");
        assert_eq!(q.scope_path, "");
        assert!(q.infinite);
        assert_eq!(q.limit, 150);
        assert_eq!(q.order, [(Prop::Modified, true)]);
        assert_eq!(q.select[1], (OC.to_owned(), "fileid".to_owned()));
        let mut params = Vec::new();
        let cond = sql(q.filter.as_ref().unwrap(), &mut params, 4, "Alice");
        assert_eq!(
            cond,
            "((mtime < $5) AND ((mime ILIKE $6) OR (mime ILIKE $7)))"
        );
        assert_eq!(
            params,
            [
                Param::Int(1_700_000_000),
                Param::Text("image/%".into()),
                Param::Text("video/%".into())
            ]
        );
        assert_eq!(
            order_sql(&q.order),
            "mtime DESC, created DESC, ncid DESC NULLS LAST"
        );
    }

    #[test]
    fn a_request_is_nested_only_so_deep() {
        let nested = |depth: usize| {
            let (open, close) = ("<d:not>".repeat(depth), "</d:not>".repeat(depth));
            let body = GALLERY.replacen("<d:where>", &format!("<d:where>{open}"), 1);
            query(
                body.replacen("</d:where>", &format!("{close}</d:where>"), 1)
                    .as_bytes(),
            )
        };
        assert!(nested(10).is_ok());
        assert_eq!(nested(MAX_DEPTH), Err(Refusal::Malformed));
    }

    #[test]
    fn literals_scopes_and_refusals() {
        assert_eq!(seconds("2023-11-15T12:00:00Z"), Some(1_700_049_600));
        assert_eq!(seconds("1700049600"), Some(1_700_049_600));
        assert_eq!(
            scope("/remote.php/dav/files/Alice/My%20Docs/"),
            Some(("Alice".into(), "My Docs".into()))
        );
        assert_eq!(scope("/files/"), None);
        let bad = GALLERY.replace(
            "<d:getlastmodified/></d:prop><d:literal>",
            "<d:foo/></d:prop><d:literal>",
        );
        assert_eq!(query(bad.as_bytes()), Err(Refusal::Property));
        assert_eq!(query(b"<x/>"), Err(Refusal::Malformed));
    }

    #[test]
    fn favourites_owner_and_collections() {
        let mut p = Vec::new();
        let e = Expr::And(vec![
            Expr::Compare(Cmp::Eq, Prop::Favorite, "1".into()),
            Expr::Not(Box::new(Expr::Collection)),
            Expr::Compare(Cmp::Eq, Prop::Owner, "alice".into()),
        ]);
        assert_eq!(
            sql(&e, &mut p, 4, "Alice"),
            "((fav) AND (NOT (kind = 'folder')) AND TRUE)"
        );
        assert!(p.is_empty());
        assert_eq!(order_sql(&[]), "created ASC, ncid ASC NULLS LAST");
    }

    #[test]
    fn multistatus_parts_merge() {
        let x = r#"<?xml version="1.0"?>
<d:multistatus xmlns:d="DAV:" xmlns:x1="urn:a"><d:response><d:href>/a</d:href></d:response></d:multistatus>"#;
        let (attrs, inner) = split_multistatus(x).unwrap();
        assert_eq!(inner, "<d:response><d:href>/a</d:href></d:response>");
        assert_eq!(
            xmlns(&attrs),
            [("d".into(), "DAV:".into()), ("x1".into(), "urn:a".into())]
        );
        assert!(propfind_body(&[(OC.into(), "fileid".into())]).contains("<x0:fileid/>"));
    }
}
