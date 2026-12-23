//! Accepted federated shares, mounted into the recipient's files (step 2b
//! of decision `nc-federation.md`).
//!
//! A share another server made with an account here is a row in
//! `inplace.nc_remote_shares`. Once accepted, its mount point is a folder in
//! the recipient's tree whose contents live on the sender: every request at
//! or below it goes to the sender's `/public.php/webdav` with the share's
//! secret as the Basic user, as the reference does, and the answer comes
//! back with the properties the reference gives a remote mount (measured,
//! see the decision): local file ids, the sender's ETags, the owner as
//! `<uid>@<host>`, `nc:mount-type` `shared`.
//!
//! Every call to the sender goes through `outbound::REMOTE_SERVERS`: public
//! addresses only (unless `allow_local_remote_servers`), no redirects. The
//! host is the one the share was signed by, checked when it arrived.
//!
//! Not yet: moving or copying a FOLDER across the mount's edge (files
//! work, as a download and an upload), locks inside a mount.

use std::collections::HashSet;
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use axum::body::Body;
use axum::http::{HeaderMap, HeaderValue, Method, Request, Response, StatusCode, header};
use futures::TryStreamExt;
use sqlx::PgPool;
use uuid::Uuid;

use super::mount_props;
use crate::application::adapters::webdav_adapter::{PropFindType, QualifiedName};
use crate::common::di::AppState;
use crate::inplace::dav::delegate::encode_path;
use crate::inplace::dav::search::sabre_error;
use crate::inplace::dav::xml::{self, DAV, NC, OC, Value};
use crate::inplace::outbound::{REMOTE_SERVERS, allow_local_remote_servers, host_permitted};
use crate::interfaces::errors::AppError;
use crate::interfaces::nextcloud::session::SharedNcSession;
use crate::interfaces::nextcloud::webdav_handler::{
    extract_nc_subpath_from_dest, nc_collection_href, nc_href,
};

/// The Open Collaboration Services namespace `share-permissions` is in.
const OCS: &str = "http://open-collaboration-services.org/ns";

/// What is asked of the sender for every entry: enough to answer any
/// property the reference answers on a remote mount.
pub(super) const ASK: &str = r#"<?xml version="1.0"?><d:propfind xmlns:d="DAV:" xmlns:oc="http://owncloud.org/ns" xmlns:ocs="http://open-collaboration-services.org/ns"><d:prop><d:displayname/><oc:fileid/><d:getetag/><d:resourcetype/><d:getlastmodified/><d:getcontentlength/><d:getcontenttype/><oc:size/><oc:permissions/><ocs:share-permissions/></d:prop></d:propfind>"#;

/// How long a PROPFIND at the sender may take before the mount counts as
/// unreachable (a listing of the folder holding it must still answer).
const PROPFIND_TIMEOUT: Duration = Duration::from_secs(15);

/// A mount root's entry, kept briefly: a listing of the folder holding
/// mounts asks each sender, and clients list often.
static ROOTS: LazyLock<moka::future::Cache<i64, Arc<Entry>>> = LazyLock::new(|| {
    moka::future::Cache::builder()
        .max_capacity(10_000)
        .time_to_live(Duration::from_secs(10))
        .build()
});

/// An accepted remote share of the caller's.
#[derive(sqlx::FromRow, Clone)]
pub(super) struct Mount {
    pub(super) id: i64,
    pub(super) remote: String,
    pub(super) secret: String,
    /// Without the leading `/`.
    pub(super) mountpoint: String,
    pub(super) owner_name: String,
}

/// `<owner>@<host>`, as the reference shows the owner of a share from
/// the server at `remote`.
pub(super) fn remote_owner(owner_name: &str, remote: &str) -> String {
    let host = remote
        .trim_start_matches("https://")
        .trim_start_matches("http://")
        .trim_end_matches('/');
    format!("{owner_name}@{host}")
}

impl Mount {
    fn owner(&self) -> String {
        remote_owner(&self.owner_name, &self.remote)
    }

    /// The sender's WebDAV URL for `rest` (a path inside the share).
    pub(super) fn url(&self, rest: &str) -> Option<reqwest::Url> {
        let base = format!("{}/public.php/webdav", self.remote.trim_end_matches('/'));
        let url = if rest.is_empty() {
            format!("{base}/")
        } else {
            format!("{base}/{}", encode_path(rest))
        };
        let url = reqwest::Url::parse(&url).ok()?;
        host_permitted(&url, allow_local_remote_servers()).then_some(url)
    }

    fn parent(&self) -> &str {
        self.mountpoint.rsplit_once('/').map_or("", |(p, _)| p)
    }
}

async fn mounts(pool: &PgPool, user: Uuid) -> Result<Vec<Mount>, sqlx::Error> {
    sqlx::query_as(
        "SELECT id, remote, secret, ltrim(mountpoint, '/') AS mountpoint, owner_name
           FROM inplace.nc_remote_shares
          WHERE user_id = $1 AND accepted AND mountpoint IS NOT NULL",
    )
    .bind(user)
    .fetch_all(pool)
    .await
}

/// The mount `path` is at or below, and the rest of the path inside it.
fn find<'a>(mounts: &'a [Mount], path: &'a str) -> Option<(&'a Mount, &'a str)> {
    mounts.iter().find_map(|m| {
        if path == m.mountpoint {
            return Some((m, ""));
        }
        let rest = path
            .strip_prefix(m.mountpoint.as_str())?
            .strip_prefix('/')?;
        Some((m, rest))
    })
}

/// One entry of the sender's answer.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(super) struct Entry {
    /// The path inside the share, decoded, without slashes at either end.
    pub(super) path: String,
    pub(super) etag: Option<String>,
    pub(super) is_dir: bool,
    pub(super) modified: Option<String>,
    pub(super) length: Option<String>,
    pub(super) content_type: Option<String>,
    pub(super) size: Option<String>,
    pub(super) permissions: Option<String>,
    pub(super) share_permissions: Option<String>,
    /// The sender's own number for it.
    pub(super) fileid: Option<String>,
    pub(super) name: Option<String>,
}

impl Entry {
    /// The share's permissions as the sender grants them (Nextcloud's
    /// bits: read 1, update 2, create 4, delete 8, share 16).
    pub(super) fn granted(&self) -> u32 {
        if let Some(p) = self
            .share_permissions
            .as_deref()
            .and_then(|p| p.parse().ok())
        {
            return p;
        }
        let letters = self.permissions.as_deref().unwrap_or("");
        let mut p = 1;
        if letters.contains(['W', 'N', 'V']) {
            p |= 2;
        }
        if letters.contains(['C', 'K']) {
            p |= 4;
        }
        if letters.contains('D') {
            p |= 8;
        }
        p
    }
}

/// What the reference shows for an entry of a share whose root grants
/// `root`: share-permissions with resharing added (files never carry
/// create or delete), and the `oc:permissions` letters.
fn permissions(root: u32, is_dir: bool) -> (u32, String) {
    let mut p = root | 16;
    if !is_dir {
        p &= !(4 | 8);
    }
    let mut letters = String::from("SRG");
    if root & 8 != 0 {
        letters.push('D');
    }
    if p & 2 != 0 {
        letters.push_str("NV");
    }
    match is_dir {
        true if p & 4 != 0 => letters.push_str("CK"),
        false if p & 2 != 0 => letters.push('W'),
        _ => {}
    }
    (p, letters)
}

/// Parse the sender's 207 into entries; `prefix` is the path of its
/// WebDAV root (`/public.php/webdav`), which hrefs start with.
pub(super) fn parse(body: &[u8], prefix: &str) -> Vec<Entry> {
    use quick_xml::events::Event;
    use quick_xml::name::ResolveResult;
    let mut reader = quick_xml::NsReader::from_reader(body);
    let mut buf = Vec::new();
    let mut out = Vec::new();
    let mut entry: Option<Entry> = None;
    let mut props: Vec<(String, String, String)> = Vec::new();
    let mut ok = false;
    let mut in_prop = false;
    let mut current: Option<(String, String, u32)> = None;
    let mut collection = false;
    let mut text = String::new();
    let name_of = |r: &quick_xml::NsReader<&[u8]>, n: quick_xml::name::QName| {
        let (ns, local) = r.resolver().resolve_element(n);
        let ns = match ns {
            ResolveResult::Bound(n) => String::from_utf8_lossy(n.as_ref()).into_owned(),
            _ => String::new(),
        };
        (ns, String::from_utf8_lossy(local.as_ref()).into_owned())
    };
    loop {
        let Ok(ev) = reader.read_event_into(&mut buf) else {
            return out;
        };
        match ev {
            Event::Start(e) => {
                let (ns, local) = name_of(&reader, e.name());
                match current.as_mut() {
                    Some((_, _, depth)) => {
                        *depth += 1;
                        collection |= ns == DAV && local == "collection";
                    }
                    None if in_prop => {
                        current = Some((ns, local, 1));
                        text.clear();
                    }
                    None if ns == DAV => match local.as_str() {
                        "response" => entry = Some(Entry::default()),
                        "propstat" => {
                            props.clear();
                            ok = false;
                        }
                        "prop" => in_prop = true,
                        "href" | "status" => text.clear(),
                        _ => {}
                    },
                    None => {}
                }
            }
            Event::Empty(e) => {
                let (ns, local) = name_of(&reader, e.name());
                if current.is_some() {
                    collection |= ns == DAV && local == "collection";
                } else if in_prop {
                    props.push((ns, local, String::new()));
                }
            }
            Event::Text(t) => text.push_str(&t.decode().unwrap_or_default()),
            Event::CData(t) => text.push_str(&String::from_utf8_lossy(&t)),
            Event::GeneralRef(r) => {
                if let Ok(Some(c)) = r.resolve_char_ref() {
                    text.push(c);
                } else {
                    text.push_str(match r.decode().unwrap_or_default().as_ref() {
                        "amp" => "&",
                        "lt" => "<",
                        "gt" => ">",
                        "apos" => "'",
                        "quot" => "\"",
                        _ => "",
                    });
                }
            }
            Event::End(e) => {
                if let Some((ns, local, depth)) = current.take() {
                    if depth > 1 {
                        current = Some((ns, local, depth - 1));
                    } else {
                        let value = if ns == DAV && local == "resourcetype" {
                            if collection { "collection" } else { "" }.to_owned()
                        } else {
                            text.trim().to_owned()
                        };
                        collection = false;
                        props.push((ns, local, value));
                    }
                    buf.clear();
                    continue;
                }
                let (ns, local) = name_of(&reader, e.name());
                if ns != DAV {
                    buf.clear();
                    continue;
                }
                match local.as_str() {
                    "href" => {
                        if let Some(en) = entry.as_mut() {
                            let href = text.trim();
                            let path = href.find(prefix).map_or("", |i| &href[i + prefix.len()..]);
                            en.path = urlencoding::decode(path)
                                .map(|p| p.trim_matches('/').to_owned())
                                .unwrap_or_default();
                        }
                    }
                    "status" if !in_prop => ok = text.contains(" 200"),
                    "prop" => in_prop = false,
                    "propstat" if ok => {
                        if let Some(en) = entry.as_mut() {
                            for (ns, local, v) in props.drain(..) {
                                let slot = match (ns.as_str(), local.as_str()) {
                                    (DAV, "getetag") => &mut en.etag,
                                    (DAV, "getlastmodified") => &mut en.modified,
                                    (DAV, "getcontentlength") => &mut en.length,
                                    (DAV, "getcontenttype") => &mut en.content_type,
                                    (OC, "size") => &mut en.size,
                                    (OC, "permissions") => &mut en.permissions,
                                    (OC, "fileid") => &mut en.fileid,
                                    (DAV, "displayname") => &mut en.name,
                                    (OCS, "share-permissions") => &mut en.share_permissions,
                                    (DAV, "resourcetype") => {
                                        en.is_dir = v == "collection";
                                        continue;
                                    }
                                    _ => continue,
                                };
                                *slot = Some(v);
                            }
                        }
                    }
                    "response" => out.extend(entry.take()),
                    _ => {}
                }
            }
            Event::Eof => return out,
            _ => {}
        }
        buf.clear();
    }
}

/// `PROPFIND` at the sender, `None` when it cannot be reached or refuses.
async fn remote_propfind(m: &Mount, rest: &str, depth: &str) -> Option<Vec<Entry>> {
    let url = m.url(rest)?;
    let prefix = url_prefix(m)?;
    let r = REMOTE_SERVERS
        .request(Method::from_bytes(b"PROPFIND").ok()?, url)
        .basic_auth(&m.secret, Some(""))
        .header("Depth", depth)
        .header(header::CONTENT_TYPE, "application/xml; charset=utf-8")
        .body(ASK)
        .timeout(PROPFIND_TIMEOUT)
        .send()
        .await
        .ok()?;
    if r.status().as_u16() != 207 {
        return None;
    }
    let body = r.bytes().await.ok()?;
    Some(parse(&body, &prefix))
}

/// The path of the sender's WebDAV root, which its hrefs start with.
fn url_prefix(m: &Mount) -> Option<String> {
    Some(m.url("")?.path().trim_end_matches('/').to_owned())
}

/// The mount root, from the cache or the sender.
async fn root(m: &Mount) -> Option<Arc<Entry>> {
    if let Some(e) = ROOTS.get(&m.id).await {
        return Some(e);
    }
    let found = remote_propfind(m, "", "0").await?;
    let e = Arc::new(found.into_iter().next()?);
    ROOTS.insert(m.id, e.clone()).await;
    Some(e)
}

/// A local object id for a path inside a remote share: stable, and never
/// one of a local file's (those are random v4 UUIDs; this is a v8 one
/// derived from the share and the path).
fn object_id(share: i64, path: &str) -> Uuid {
    let mut h = blake3::Hasher::new();
    h.update(b"nc-remote-share\0");
    h.update(&share.to_be_bytes());
    h.update(path.as_bytes());
    let digest = h.finalize();
    let mut bytes = [0u8; 16];
    bytes.copy_from_slice(&digest.as_bytes()[..16]);
    bytes[6] = (bytes[6] & 0x0f) | 0x80;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    Uuid::from_bytes(bytes)
}

/// The Nextcloud numbers of entries, keyed by path.
async fn numbers(state: &AppState, m: &Mount, entries: &[Entry]) -> Vec<Option<i64>> {
    let Some(nc) = state.nextcloud.as_ref() else {
        return vec![None; entries.len()];
    };
    let ids: Vec<(Uuid, bool)> = entries
        .iter()
        .map(|e| (object_id(m.id, &e.path), e.is_dir))
        .collect();
    let files: Vec<String> = ids
        .iter()
        .filter(|(_, d)| !d)
        .map(|(u, _)| u.to_string())
        .collect();
    let dirs: Vec<String> = ids
        .iter()
        .filter(|(_, d)| *d)
        .map(|(u, _)| u.to_string())
        .collect();
    let mut known = nc
        .file_ids
        .get_or_create_file_ids(&files.iter().map(String::as_str).collect::<Vec<_>>())
        .await
        .unwrap_or_default();
    known.extend(
        nc.file_ids
            .get_or_create_folder_ids(&dirs.iter().map(String::as_str).collect::<Vec<_>>())
            .await
            .unwrap_or_default(),
    );
    ids.iter().map(|(u, _)| known.get(u).copied()).collect()
}

/// The properties a client may ask of an entry when it sends `allprop`.
const DEFAULTS: [(&str, &str); 5] = [
    (DAV, "resourcetype"),
    (DAV, "getetag"),
    (DAV, "getlastmodified"),
    (DAV, "getcontentlength"),
    (DAV, "getcontenttype"),
];

fn asked(props: &PropFindType) -> Vec<QualifiedName> {
    match props {
        PropFindType::Prop(names) => names.clone(),
        PropFindType::AllProp | PropFindType::PropName => {
            DEFAULTS.iter().map(|(ns, n)| xml::qn(ns, n)).collect()
        }
    }
}

/// One entry as the reference answers it inside a remote mount.
#[allow(clippy::too_many_arguments)]
fn render(
    state: &AppState,
    session: &SharedNcSession,
    m: &Mount,
    root: u32,
    e: &Entry,
    number: Option<i64>,
    asked: &[QualifiedName],
    favorites: &HashSet<String>,
) -> xml::Response {
    let local = if e.path.is_empty() {
        m.mountpoint.clone()
    } else {
        format!("{}/{}", m.mountpoint, e.path)
    };
    let href = if e.is_dir {
        nc_collection_href(&session.raw_username, &local)
    } else {
        nc_href(&session.raw_username, &local)
    };
    let (share_perms, letters) = permissions(root, e.is_dir);
    let mut r = xml::Response::new(href);
    let text = |v: &Option<String>| v.clone().map(Value::Text);
    for q in asked {
        let value = match (q.namespace.as_str(), q.name.as_str()) {
            (DAV, "resourcetype") => Some(match e.is_dir {
                true => Value::Xml("<d:collection/>".into()),
                false => Value::Empty,
            }),
            (DAV, "getetag") => text(&e.etag),
            (DAV, "getlastmodified") => text(&e.modified),
            (DAV, "getcontentlength") if !e.is_dir => text(&e.length),
            (DAV, "getcontenttype") if !e.is_dir => text(&e.content_type),
            (OC, "fileid") => number.map(|n| Value::Text(n.to_string())),
            (OC, "id") => number.map(|n| {
                Value::Text(crate::interfaces::nextcloud::webdav_handler::format_oc_id(
                    n,
                    state.nextcloud.as_ref().map(|nc| &nc.file_ids),
                ))
            }),
            (OC, "permissions") => Some(Value::Text(letters.clone())),
            (OCS, "share-permissions") => Some(Value::Text(share_perms.to_string())),
            (OC, "owner-id") | (OC, "owner-display-name") => Some(Value::Text(m.owner())),
            (NC, "mount-type") => Some(Value::Text("shared".into())),
            (NC, "is-mount-root") => Some(Value::Text(e.path.is_empty().to_string())),
            (OC, "share-types") => Some(Value::Empty),
            (NC, "share-attributes") => Some(Value::Text("[]".into())),
            (OC, "size") => match e.is_dir {
                true => Some(Value::Text(
                    e.size.clone().unwrap_or_else(|| "-1".to_owned()),
                )),
                false => text(&e.size).or_else(|| text(&e.length)),
            },
            (OC, "favorite") => Some(Value::Text(
                if favorites.contains(&e.path) {
                    "1"
                } else {
                    "0"
                }
                .into(),
            )),
            (OC, "comments-unread") | (OC, "comments-count") => Some(Value::Text("0".into())),
            (NC, "has-preview") => Some(Value::Text("false".into())),
            _ => None,
        };
        match value {
            Some(v) => r.found(q, v),
            None => r.missing(q),
        }
    }
    r
}

fn not_located(path: &str) -> Response<Body> {
    sabre_error(
        StatusCode::NOT_FOUND,
        "Sabre\\DAV\\Exception\\NotFound",
        &format!("File with name /{path} could not be located"),
    )
}

/// Serve the request when it is about a remote mount, else hand it on.
pub async fn handle(
    state: Arc<AppState>,
    req: Request<Body>,
    session: SharedNcSession,
    subpath: String,
) -> Result<Response<Body>, AppError> {
    let next = crate::inplace::dav::live_photos::handle;
    // Remote shares are mounted in the account's home, not into a drive
    // reached by a composite `user~drive` login.
    let (Some(pool), false) = (state.db_pool.clone(), session.raw_username.contains('~')) else {
        return next(state, req, session, subpath).await;
    };
    let mounts = mounts(&pool, session.user.id)
        .await
        .map_err(|e| AppError::internal_error(format!("remote mounts: {e}")))?;
    if mounts.is_empty() {
        return next(state, req, session, subpath).await;
    }
    let path = subpath.trim_matches('/').to_owned();
    let dest = req
        .headers()
        .get("destination")
        .and_then(|v| v.to_str().ok())
        .and_then(|d| extract_nc_subpath_from_dest(d, &session.raw_username))
        .map(|d| d.trim_matches('/').to_owned());
    let here = find(&mounts, &path);
    let there = dest.as_deref().and_then(|d| find(&mounts, d));
    // A lock taken inside a mount holds against the caller's writes there.
    if mount_props::writes(req.method().as_str()) {
        let moved = matches!(req.method().as_str(), "MOVE");
        for (m, rest) in here.into_iter().chain(there.filter(|_| moved)) {
            if let Some(refused) = mount_props::refusal(&state, &req, m, rest) {
                return Ok(refused);
            }
        }
    }
    match (here, there) {
        (Some((m, rest)), Some((dm, drest))) if m.id == dm.id && !rest.is_empty() => {
            forward(&state, &session, m, rest, req, Some(drest)).await
        }
        (Some((m, "")), _) => {
            root_request(&state, &pool, &session, m, req, dest.clone(), &mounts).await
        }
        (Some((m, rest)), None) if dest.is_none() => {
            forward(&state, &session, m, rest, req, None).await
        }
        (Some((m, rest)), _) => {
            across(
                &state,
                &session,
                Some((m, rest)),
                there,
                &path,
                dest.clone(),
                req,
            )
            .await
        }
        (None, Some(_)) => across(&state, &session, None, there, &path, dest.clone(), req).await,
        (None, None) => {
            let listed: Vec<&Mount> = mounts.iter().filter(|m| m.parent() == path).collect();
            let below: Vec<&Mount> = mounts
                .iter()
                .filter(|m| path.is_empty() || m.mountpoint.starts_with(&format!("{path}/")))
                .collect();
            if req.method().as_str() != "PROPFIND" || below.is_empty() {
                return next(state, req, session, subpath).await;
            }
            let depth0 = req
                .headers()
                .get("Depth")
                .is_some_and(|v| v.as_bytes() == b"0");
            let (parts, body) = req.into_parts();
            let bytes = axum::body::to_bytes(body, 1_048_576)
                .await
                .map_err(|_| AppError::bad_request("PROPFIND body too large"))?;
            let props = propfind_type(&bytes)?;
            let req = Request::from_parts(parts, Body::from(bytes));
            let r = next(state.clone(), req, session.clone(), subpath).await?;
            if r.status() != StatusCode::MULTI_STATUS {
                return Ok(r);
            }
            let mut etags = Vec::new();
            for m in &below {
                if let Some(root) = root(m).await {
                    etags.push((m.mountpoint.clone(), root.etag.clone().unwrap_or_default()));
                }
            }
            let mut entries = Vec::new();
            if !depth0 {
                let asked = asked(&props);
                for m in listed {
                    let Some(root) = root(m).await else { continue };
                    let n = numbers(&state, m, std::slice::from_ref(&root)).await;
                    let fav = mount_props::favorites(&state, session.user.id, m.id).await;
                    let one = render(
                        &state,
                        &session,
                        m,
                        root.granted(),
                        &root,
                        n[0],
                        &asked,
                        &fav,
                    );
                    entries.extend_from_slice(one.to_xml().as_bytes());
                }
            }
            let r = crate::inplace::share_mounts::append_entries(r, entries);
            let base = nc_collection_href(&session.raw_username, "");
            Ok(crate::inplace::share_mounts::fold_etags(r, base, etags))
        }
    }
}

fn propfind_type(bytes: &[u8]) -> Result<PropFindType, AppError> {
    use crate::application::adapters::webdav_adapter::WebDavAdapter;
    if bytes.iter().all(u8::is_ascii_whitespace) {
        return Ok(PropFindType::AllProp);
    }
    WebDavAdapter::parse_propfind(bytes)
        .map(|p| p.prop_find_type)
        .map_err(|_| AppError::bad_request("invalid PROPFIND body"))
}

/// A PROPFIND inside a mount, answered from the sender's listing.
async fn propfind(
    state: &AppState,
    session: &SharedNcSession,
    m: &Mount,
    rest: &str,
    req: Request<Body>,
) -> Result<Response<Body>, AppError> {
    let depth = match req.headers().get("Depth").map(HeaderValue::as_bytes) {
        Some(b"0") => "0",
        _ => "1",
    };
    let bytes = axum::body::to_bytes(req.into_body(), 1_048_576)
        .await
        .map_err(|_| AppError::bad_request("PROPFIND body too large"))?;
    let asked = asked(&propfind_type(&bytes)?);
    let local = if rest.is_empty() {
        m.mountpoint.clone()
    } else {
        format!("{}/{rest}", m.mountpoint)
    };
    let Some(root) = root(m).await else {
        return Ok(not_located(&local));
    };
    let entries = match rest.is_empty() && depth == "0" {
        true => vec![(*root).clone()],
        false => match remote_propfind(m, rest, depth).await {
            Some(e) if !e.is_empty() => e,
            _ => return Ok(not_located(&local)),
        },
    };
    let numbers = numbers(state, m, &entries).await;
    let granted = root.granted();
    let fav = mount_props::favorites(state, session.user.id, m.id).await;
    let out: Vec<xml::Response> = entries
        .iter()
        .zip(numbers)
        .map(|(e, n)| render(state, session, m, granted, e, n, &asked, &fav))
        .collect();
    let mut r = Response::new(Body::from(xml::multistatus(&out)));
    *r.status_mut() = StatusCode::MULTI_STATUS;
    r.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/xml; charset=utf-8"),
    );
    Ok(r)
}

/// Headers passed to the sender and back.
const REQUEST_HEADERS: [&str; 8] = [
    "content-type",
    "content-length",
    "range",
    "if-match",
    "if-none-match",
    "overwrite",
    "x-oc-mtime",
    "oc-checksum",
];
const RESPONSE_HEADERS: [&str; 9] = [
    "content-type",
    "content-length",
    "content-range",
    "accept-ranges",
    "etag",
    "oc-etag",
    "last-modified",
    "content-disposition",
    "x-oc-mtime",
];

fn copy_headers(from: &HeaderMap, names: &[&str]) -> Vec<(String, HeaderValue)> {
    names
        .iter()
        .filter_map(|n| Some(((*n).to_owned(), from.get(*n)?.clone())))
        .collect()
}

/// LOCK, UNLOCK and PROPPATCH, which the reference keeps (mostly) at the
/// recipient's server (`mount_props`).
async fn local_request(
    state: &AppState,
    session: &SharedNcSession,
    m: &Mount,
    rest: &str,
    is_dir: bool,
    req: Request<Body>,
) -> Result<Response<Body>, AppError> {
    match req.method().as_str() {
        "LOCK" => mount_props::lock(state, session, m, rest, is_dir, req).await,
        "UNLOCK" => mount_props::unlock(state, session, m, rest, &req),
        _ => mount_props::proppatch(state, session, m, rest, is_dir, req).await,
    }
}

/// Any other request inside a mount: sent to the sender as it is, with
/// a destination inside the same share mapped onto the sender's tree.
async fn forward(
    state: &AppState,
    session: &SharedNcSession,
    m: &Mount,
    rest: &str,
    req: Request<Body>,
    dest: Option<&str>,
) -> Result<Response<Body>, AppError> {
    if req.method().as_str() == "PROPFIND" {
        return propfind(state, session, m, rest, req).await;
    }
    let local = format!("{}/{rest}", m.mountpoint);
    if matches!(req.method().as_str(), "LOCK" | "UNLOCK" | "PROPPATCH") {
        let is_dir = match rest.is_empty() {
            true => true,
            false => remote_propfind(m, rest, "0")
                .await
                .and_then(|e| e.first().map(|e| e.is_dir))
                .unwrap_or(false),
        };
        return local_request(state, session, m, rest, is_dir, req).await;
    }
    let Some(url) = m.url(rest) else {
        return Ok(not_located(&local));
    };
    let mut out = REMOTE_SERVERS
        .request(req.method().clone(), url)
        .basic_auth(&m.secret, Some(""));
    for (k, v) in copy_headers(req.headers(), &REQUEST_HEADERS) {
        out = out.header(k, v);
    }
    if let Some(d) = dest {
        let Some(u) = m.url(d) else {
            return Ok(not_located(&local));
        };
        out = out.header("Destination", u.as_str());
    }
    let method = req.method().clone();
    let stream = req.into_body().into_data_stream();
    if matches!(method.as_str(), "PUT" | "PATCH") {
        out = out.body(reqwest::Body::wrap_stream(stream));
    }
    let Ok(r) = out.send().await else {
        return Ok(not_located(&local));
    };
    ROOTS.invalidate(&m.id).await;
    let status = StatusCode::from_u16(r.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
    let headers = copy_headers(r.headers(), &RESPONSE_HEADERS);
    let mut resp = Response::new(Body::from_stream(
        r.bytes_stream().map_err(std::io::Error::other),
    ));
    *resp.status_mut() = status;
    for (k, v) in headers {
        if let Ok(name) = header::HeaderName::from_bytes(k.as_bytes()) {
            resp.headers_mut().insert(name, v);
        }
    }
    if method == Method::PUT && status.is_success() {
        let entry = Entry {
            path: rest.to_owned(),
            ..Entry::default()
        };
        if let Some(n) = numbers(state, m, &[entry]).await.first().copied().flatten() {
            let id = crate::interfaces::nextcloud::webdav_handler::format_oc_id(
                n,
                state.nextcloud.as_ref().map(|nc| &nc.file_ids),
            );
            if let Ok(v) = HeaderValue::from_str(&id) {
                resp.headers_mut().insert("oc-fileid", v);
            }
        }
    }
    Ok(resp)
}

/// A request on the mount root itself: listing it, renaming the mount
/// (MOVE within the caller's tree) or leaving the share (DELETE).
async fn root_request(
    state: &Arc<AppState>,
    pool: &PgPool,
    session: &SharedNcSession,
    m: &Mount,
    req: Request<Body>,
    dest: Option<String>,
    mounts: &[Mount],
) -> Result<Response<Body>, AppError> {
    match req.method().as_str() {
        "PROPFIND" => propfind(state, session, m, "", req).await,
        "DELETE" => {
            super::remote_shares::leave_mount(state, pool, session.user.id, m.id)
                .await
                .map_err(|e| AppError::internal_error(format!("leave remote share: {e}")))?;
            ROOTS.invalidate(&m.id).await;
            Ok(status(StatusCode::NO_CONTENT))
        }
        "MOVE" => {
            let Some(dest) = dest.filter(|d| !d.is_empty()) else {
                return Ok(status(StatusCode::BAD_REQUEST));
            };
            if find(mounts, &dest).is_some() {
                return Ok(status(StatusCode::FORBIDDEN));
            }
            // A name taken in the caller's own tree stays theirs.
            let taken = own(
                state,
                session,
                "PROPFIND",
                &dest,
                &[("Depth", "0".to_owned())],
                Body::empty(),
            )
            .await?
            .status()
                == StatusCode::MULTI_STATUS;
            if taken {
                return Ok(status(StatusCode::PRECONDITION_FAILED));
            }
            sqlx::query(
                "UPDATE inplace.nc_remote_shares SET mountpoint = $3 WHERE id = $1 AND user_id = $2",
            )
            .bind(m.id)
            .bind(session.user.id)
            .bind(format!("/{dest}"))
            .execute(pool)
            .await
            .map_err(|e| AppError::internal_error(format!("rename remote mount: {e}")))?;
            Ok(status(StatusCode::CREATED))
        }
        "GET" | "HEAD" | "OPTIONS" | "LOCK" | "UNLOCK" | "PROPPATCH" => {
            forward(state, session, m, "", req, None).await
        }
        "MKCOL" | "PUT" => Ok(sabre_error(
            StatusCode::METHOD_NOT_ALLOWED,
            "Sabre\\DAV\\Exception\\MethodNotAllowed",
            "The resource you tried to create already exists",
        )),
        _ => Ok(sabre_error(
            StatusCode::NOT_IMPLEMENTED,
            "Sabre\\DAV\\Exception\\NotImplemented",
            &format!("{} is not supported on a federated share", req.method()),
        )),
    }
}

/// A request to the caller's own tree; boxed, because that tree is served
/// through [`handle`] again.
fn own<'a>(
    state: &'a Arc<AppState>,
    session: &'a SharedNcSession,
    method: &'a str,
    subpath: &'a str,
    headers: &'a [(&'a str, String)],
    body: Body,
) -> std::pin::Pin<Box<dyn Future<Output = Result<Response<Body>, AppError>> + Send + 'a>> {
    Box::pin(crate::inplace::files::own_dav(
        state, session, method, subpath, headers, body,
    ))
}

fn status(code: StatusCode) -> Response<Body> {
    let mut r = Response::new(Body::empty());
    *r.status_mut() = code;
    r
}

/// MOVE or COPY of a file across the edge of a mount: a download on one
/// side, an upload on the other, and for a MOVE a delete of the source.
async fn across(
    state: &Arc<AppState>,
    session: &SharedNcSession,
    from: Option<(&Mount, &str)>,
    to: Option<(&Mount, &str)>,
    path: &str,
    dest: Option<String>,
    req: Request<Body>,
) -> Result<Response<Body>, AppError> {
    let method = req.method().as_str().to_owned();
    if !matches!(method.as_str(), "MOVE" | "COPY") {
        return match from {
            Some((m, rest)) => forward(state, session, m, rest, req, None).await,
            None => Ok(status(StatusCode::BAD_REQUEST)),
        };
    }
    let Some(dest) = dest else {
        return Ok(status(StatusCode::BAD_REQUEST));
    };
    let src = match from {
        Some((m, rest)) => Side::There(m, rest.to_owned()),
        None => Side::Here(path.to_owned()),
    };
    let dst = match to {
        Some((m, drest)) => Side::There(m, drest.to_owned()),
        None => Side::Here(dest.clone()),
    };
    let mut budget = TREE_LIMIT;
    let written = copy(state, session, &src, &dst, &mut budget).await?;
    if !written.is_success() {
        return Ok(status(written));
    }
    // The source goes only once all of it is at the destination: a copy
    // that broke off leaves both, never neither.
    if method == "MOVE" {
        match &src {
            Side::There(m, rest) => {
                if let Some(url) = m.url(rest) {
                    let _ = REMOTE_SERVERS
                        .delete(url)
                        .basic_auth(&m.secret, Some(""))
                        .send()
                        .await;
                }
            }
            Side::Here(p) => {
                own(state, session, "DELETE", p, &[], Body::empty()).await?;
            }
        }
    }
    for side in [&src, &dst] {
        if let Side::There(m, _) = side {
            ROOTS.invalidate(&m.id).await;
        }
    }
    Ok(status(StatusCode::CREATED))
}

/// Most entries one move or copy across a mount's edge carries.
const TREE_LIMIT: usize = 10_000;

/// One end of a move or copy across a mount's edge: a path in the
/// caller's own tree, or one inside a mount.
enum Side<'a> {
    Here(String),
    There(&'a Mount, String),
}

impl Side<'_> {
    fn join(&self, name: &str) -> Self {
        let j = |p: &str| match p.trim_matches('/') {
            "" => name.to_owned(),
            p => format!("{p}/{name}"),
        };
        match self {
            Side::Here(p) => Side::Here(j(p)),
            Side::There(m, p) => Side::There(m, j(p)),
        }
    }

    fn shown(&self) -> String {
        match self {
            Side::Here(p) => p.clone(),
            Side::There(m, p) => format!("{}/{p}", m.mountpoint),
        }
    }

    /// The entry itself, then (with `depth` "1") what is directly in it.
    async fn list(
        &self,
        state: &Arc<AppState>,
        session: &SharedNcSession,
        depth: &str,
    ) -> Result<Option<Vec<Entry>>, AppError> {
        match self {
            Side::There(m, rest) => Ok(remote_propfind(m, rest, depth).await),
            Side::Here(p) => {
                let r = own(
                    state,
                    session,
                    "PROPFIND",
                    p,
                    &[("Depth", depth.to_owned())],
                    Body::from(ASK),
                )
                .await?;
                if r.status().as_u16() != 207 {
                    return Ok(None);
                }
                let body = axum::body::to_bytes(r.into_body(), 16 * 1024 * 1024)
                    .await
                    .map_err(|e| AppError::internal_error(e.to_string()))?;
                let prefix = format!("/remote.php/dav/files/{}", session.raw_username);
                Ok(Some(parse(&body, &prefix)))
            }
        }
    }
}

/// Copy `src` to `dst`, a folder with everything in it, file by file over
/// GET and PUT. The status of the first step that failed, else 201.
fn copy<'a>(
    state: &'a Arc<AppState>,
    session: &'a SharedNcSession,
    src: &'a Side<'a>,
    dst: &'a Side<'a>,
    budget: &'a mut usize,
) -> std::pin::Pin<Box<dyn Future<Output = Result<StatusCode, AppError>> + Send + 'a>> {
    Box::pin(async move {
        if *budget == 0 {
            return Ok(StatusCode::INSUFFICIENT_STORAGE);
        }
        *budget -= 1;
        let Some(entries) = src.list(state, session, "1").await? else {
            return Ok(StatusCode::NOT_FOUND);
        };
        let Some(me) = entries.first() else {
            return Ok(StatusCode::NOT_FOUND);
        };
        if !me.is_dir {
            return copy_file(state, session, src, dst).await;
        }
        let made = match dst {
            Side::There(m, rest) => {
                let Some(url) = m.url(rest) else {
                    return Ok(StatusCode::NOT_FOUND);
                };
                let Ok(r) = REMOTE_SERVERS
                    .request(Method::from_bytes(b"MKCOL").unwrap_or(Method::PUT), url)
                    .basic_auth(&m.secret, Some(""))
                    .send()
                    .await
                else {
                    return Ok(StatusCode::BAD_GATEWAY);
                };
                StatusCode::from_u16(r.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY)
            }
            Side::Here(p) => own(state, session, "MKCOL", p, &[], Body::empty())
                .await?
                .status(),
        };
        if !made.is_success() {
            return Ok(made);
        }
        let own_path = match src {
            Side::Here(p) | Side::There(_, p) => p.trim_matches('/').to_owned(),
        };
        for child in entries.iter().skip(1) {
            let name = child
                .path
                .strip_prefix(&own_path)
                .unwrap_or(&child.path)
                .trim_matches('/');
            if name.is_empty() || name.contains('/') {
                continue;
            }
            let done = copy(state, session, &src.join(name), &dst.join(name), budget).await?;
            if !done.is_success() {
                tracing::warn!(target: "oxicloud::nc",
                    "copy across a federated mount stopped at {}: {done}", src.join(name).shown());
                return Ok(done);
            }
        }
        Ok(StatusCode::CREATED)
    })
}

/// Copy one file across a mount's edge.
async fn copy_file(
    state: &Arc<AppState>,
    session: &SharedNcSession,
    src: &Side<'_>,
    dst: &Side<'_>,
) -> Result<StatusCode, AppError> {
    // The length travels with the body: a server behind a plain CGI
    // gateway may not read a chunked upload.
    let (source, length) = match src {
        Side::There(m, rest) => {
            let Some(url) = m.url(rest) else {
                return Ok(StatusCode::NOT_FOUND);
            };
            let Ok(r) = REMOTE_SERVERS
                .get(url)
                .basic_auth(&m.secret, Some(""))
                .send()
                .await
            else {
                return Ok(StatusCode::BAD_GATEWAY);
            };
            if !r.status().is_success() {
                return Ok(StatusCode::NOT_FOUND);
            }
            let length = r.headers().get(header::CONTENT_LENGTH).cloned();
            let body = Body::from_stream(r.bytes_stream().map_err(std::io::Error::other));
            (body, length)
        }
        Side::Here(p) => {
            let r = own(state, session, "GET", p, &[], Body::empty()).await?;
            if !r.status().is_success() {
                return Ok(r.status());
            }
            let length = r.headers().get(header::CONTENT_LENGTH).cloned();
            (r.into_body(), length)
        }
    };
    Ok(match dst {
        Side::There(m, drest) => {
            let Some(url) = m.url(drest) else {
                return Ok(StatusCode::NOT_FOUND);
            };
            let mut put = REMOTE_SERVERS.put(url).basic_auth(&m.secret, Some(""));
            if let Some(length) = length {
                put = put.header(header::CONTENT_LENGTH, length);
            }
            let Ok(r) = put
                .body(reqwest::Body::wrap_stream(source.into_data_stream()))
                .send()
                .await
            else {
                return Ok(StatusCode::BAD_GATEWAY);
            };
            StatusCode::from_u16(r.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY)
        }
        Side::Here(p) => own(state, session, "PUT", p, &[], source).await?.status(),
    })
}

/// The root's facts for the `remote_shares` row, as the reference fills
/// them once the share is mounted: `(file_id, mimetype, permissions,
/// mtime, type, item_size)`.
pub(super) async fn row_facts(
    state: &AppState,
    m: &Mount,
) -> Option<(i64, String, u32, i64, &'static str, i64)> {
    let root = root(m).await?;
    let n = numbers(state, m, std::slice::from_ref(&root)).await[0]?;
    let mtime = root
        .modified
        .as_deref()
        .and_then(|d| chrono::DateTime::parse_from_rfc2822(d).ok())
        .map_or(0, |d| d.timestamp());
    let (mime, kind, size) = match root.is_dir {
        true => ("httpd/unix-directory".to_owned(), "dir", -1),
        false => (
            root.content_type.clone().unwrap_or_default(),
            "file",
            root.length
                .as_deref()
                .and_then(|l| l.parse().ok())
                .unwrap_or(0),
        ),
    };
    Some((
        n,
        mime,
        permissions(root.granted(), root.is_dir).0,
        mtime,
        kind,
        size,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    // Captured from the reference's /public.php/webdav (names shortened).
    const LISTING: &str = r#"<?xml version="1.0"?>
<d:multistatus xmlns:d="DAV:" xmlns:s="http://sabredav.org/ns" xmlns:oc="http://owncloud.org/ns" xmlns:nc="http://nextcloud.org/ns"><d:response><d:href>/public.php/webdav/</d:href><d:propstat><d:prop><d:getetag>&quot;6b2b7783b1902&quot;</d:getetag><d:resourcetype><d:collection/></d:resourcetype><d:getlastmodified>Wed, 23 Dec 2026 07:25:55 GMT</d:getlastmodified><oc:size>14</oc:size><oc:permissions>SRGDNVCK</oc:permissions><x1:share-permissions xmlns:x1="http://open-collaboration-services.org/ns">15</x1:share-permissions></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat><d:propstat><d:prop><d:getcontentlength/><d:getcontenttype/></d:prop><d:status>HTTP/1.1 404 Not Found</d:status></d:propstat></d:response><d:response><d:href>/public.php/webdav/a%20b/hello.txt</d:href><d:propstat><d:prop><d:getetag>&quot;353a&quot;</d:getetag><d:resourcetype/><d:getcontentlength>14</d:getcontentlength><d:getcontenttype>text/plain</d:getcontenttype></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response></d:multistatus>"#;

    #[test]
    fn the_senders_listing_is_read_with_its_paths_and_facts() {
        let got = parse(LISTING.as_bytes(), "/public.php/webdav");
        assert_eq!(got.len(), 2);
        assert_eq!(got[0].path, "");
        assert!(got[0].is_dir);
        assert_eq!(got[0].etag.as_deref(), Some("\"6b2b7783b1902\""));
        assert_eq!(got[0].share_permissions.as_deref(), Some("15"));
        assert_eq!(got[0].length, None, "a 404 propstat is not a value");
        assert_eq!(got[1].path, "a b/hello.txt");
        assert!(!got[1].is_dir);
        assert_eq!(got[1].length.as_deref(), Some("14"));
        assert_eq!(got[1].content_type.as_deref(), Some("text/plain"));
    }

    // Measured on the reference: a link with permissions 15 shows as 31
    // and SRGDNVCK on folders, 19 and SRGDNVW on files.
    #[test]
    fn permissions_are_those_the_reference_shows() {
        assert_eq!(permissions(15, true), (31, "SRGDNVCK".to_owned()));
        assert_eq!(permissions(15, false), (19, "SRGDNVW".to_owned()));
        assert_eq!(permissions(1, true), (17, "SRG".to_owned()));
        assert_eq!(permissions(1, false), (17, "SRG".to_owned()));
    }

    #[test]
    fn granted_falls_back_to_the_letters() {
        let e = Entry {
            permissions: Some("RGDNVCK".into()),
            ..Entry::default()
        };
        assert_eq!(e.granted(), 15);
        assert_eq!(Entry::default().granted(), 1);
    }

    #[test]
    fn object_ids_are_stable_and_not_random_ones() {
        let a = object_id(7, "x/y");
        assert_eq!(a, object_id(7, "x/y"));
        assert_ne!(a, object_id(8, "x/y"));
        assert_eq!(a.get_version_num(), 8);
    }

    #[test]
    fn mounts_are_found_by_path_prefix_only_at_segment_edges() {
        let m = Mount {
            id: 1,
            remote: "https://peer.example/".into(),
            secret: "s".into(),
            mountpoint: "dir/fed".into(),
            owner_name: "Carol".into(),
        };
        let ms = vec![m];
        assert_eq!(find(&ms, "dir/fed").map(|(_, r)| r), Some(""));
        assert_eq!(find(&ms, "dir/fed/a/b").map(|(_, r)| r), Some("a/b"));
        assert!(find(&ms, "dir/federal").is_none());
        assert_eq!(ms[0].parent(), "dir");
        assert_eq!(ms[0].owner(), "Carol@peer.example");
        assert_eq!(
            ms[0].url("a b").map(|u| u.to_string()).as_deref(),
            Some("https://peer.example/public.php/webdav/a%20b")
        );
    }
}
