//! The Nextcloud-shaped DAV tree outside `files/`: `/remote.php/dav/` itself,
//! `principals/users/<uid>/`, and (roadmap item 2) the calendar and address
//! book homes.
//!
//! Upstream Enoiko serves CalDAV/CardDAV under `/caldav/` and `/carddav/`
//! with its own layout. Nextcloud clients (DAVx5, iOS/macOS accounts, the
//! desktop client's discovery) are configured with Nextcloud's paths and
//! discover everything from `/remote.php/dav/`, so this module answers
//! those paths the way Nextcloud 35 does and keeps the data in upstream's
//! services.
//!
//! Mounted by one seam in `interfaces/nextcloud/routes.rs`; authenticated by
//! upstream's Basic-auth middleware, so the session, app-password scopes and
//! the case-preserving uid (`super::nc_uid`) are the same as for `files/`.

pub(super) mod addressbooks;
mod album_page;
mod album_upload;
pub(in crate::inplace) mod albums;
pub mod archive;
pub mod calendar_page;
mod calendar_query;
pub(in crate::inplace) mod calendar_settings;
pub(in crate::inplace) mod calendars;
pub mod checksums;
mod collection;
pub mod comments;
pub mod contacts_import;
pub mod contacts_interaction;
pub(crate) mod delegate;
pub mod errors;
mod folder_sizes;
pub mod live_photos;
pub mod names;
mod photo_props;
pub(in crate::inplace) mod photos;
mod places;
mod principal;
mod principal_search;
pub mod public_calendars;
pub(in crate::inplace) mod search;
mod share_props;
pub(in crate::inplace) mod shared;
pub mod systemtags;
pub mod tag_props;
pub(in crate::inplace) mod uris;
pub(in crate::inplace) mod vcal_header;
pub(crate) mod vcard;
pub mod versions;
mod webcal;
pub mod xml;

use std::sync::Arc;

use axum::{
    Router,
    body::Body,
    extract::{Request, State},
    http::{HeaderValue, Method, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{any, get},
};

use crate::common::di::AppState;
use crate::interfaces::nextcloud::basic_auth_middleware::basic_auth_middleware;
use crate::interfaces::nextcloud::session::NcSession;

/// Routes of the DAV front. `state` is needed for the auth layer, exactly
/// like `nextcloud_routes_with_state`.
pub fn routes(state: Arc<AppState>) -> Router<Arc<AppState>> {
    // `/remote.php/dav` answered any method without credentials before
    // (clients probe it to see that DAV exists). Keep that for everything
    // but the methods that read the tree, which Nextcloud authenticates.
    let root = Router::new()
        .route("/remote.php/dav", any(principal::handle_root))
        .route("/remote.php/dav/", any(principal::handle_root))
        .route_layer(middleware::from_fn_with_state(
            state.clone(),
            crate::interfaces::middleware::policy::policy_gate_layer,
        ))
        .layer(middleware::from_fn_with_state(
            state.clone(),
            auth_unless_probe,
        ));

    let protected = Router::new()
        .route(
            "/remote.php/dav/principals/users",
            any(principal_search::handle),
        )
        .route(
            "/remote.php/dav/principals/users/",
            any(principal_search::handle),
        )
        .route(
            "/remote.php/dav/principals/groups",
            any(principal_search::handle),
        )
        .route(
            "/remote.php/dav/principals/groups/",
            any(principal_search::handle),
        )
        .route(
            "/remote.php/dav/principals/users/{user}",
            any(principal::handle_principal),
        )
        .route(
            "/remote.php/dav/principals/users/{user}/",
            any(principal::handle_principal),
        )
        .route("/remote.php/dav/calendars/{user}", any(calendars::handle))
        .route("/remote.php/dav/calendars/{user}/", any(calendars::handle))
        .route(
            "/remote.php/dav/calendars/{user}/{*rest}",
            any(calendars::handle),
        )
        .route(
            "/remote.php/dav/addressbooks/users/{user}",
            any(addressbooks::handle),
        )
        .route(
            "/remote.php/dav/addressbooks/users/{user}/",
            any(addressbooks::handle),
        )
        .route(
            "/remote.php/dav/addressbooks/users/{user}/{*rest}",
            any(addressbooks::handle),
        )
        .route(
            "/remote.php/dav/versions/{user}/{*rest}",
            any(versions::handle),
        )
        .route("/remote.php/dav/photos/{user}", any(photos::handle))
        .route("/remote.php/dav/photos/{user}/", any(photos::handle))
        .route("/remote.php/dav/photos/{user}/{*rest}", any(photos::handle))
        .route(PHOTO_PREVIEW[0], get(photos::preview))
        .route(PHOTO_PREVIEW[1], get(photos::preview))
        .route("/remote.php/dav/systemtags", any(systemtags::handle_tags))
        .route("/remote.php/dav/systemtags/", any(systemtags::handle_tags))
        .route(
            "/remote.php/dav/systemtags/{*rest}",
            any(systemtags::handle_tags),
        )
        .route(
            "/remote.php/dav/systemtags-relations/{*rest}",
            any(systemtags::handle_relations),
        )
        .route("/remote.php/dav/comments/{*rest}", any(comments::handle))
        .route_layer(middleware::from_fn_with_state(
            state.clone(),
            crate::interfaces::middleware::policy::policy_gate_layer,
        ))
        .layer(middleware::from_fn_with_state(state, basic_auth_middleware));

    // The token in the address is the credential.
    let mut public = Router::new()
        .route(
            "/remote.php/dav/photospublic/{token}",
            any(photos::handle_public),
        )
        .route(
            "/remote.php/dav/photospublic/{token}/",
            any(photos::handle_public),
        )
        .route(
            "/remote.php/dav/photospublic/{token}/{*rest}",
            any(photos::handle_public),
        )
        .route(
            "/remote.php/dav/public-calendars/{token}",
            any(public_calendars::handle),
        )
        .route(
            "/remote.php/dav/public-calendars/{token}/",
            any(public_calendars::handle),
        )
        .route(
            "/remote.php/dav/public-calendars/{token}/{object}",
            any(public_calendars::handle),
        );
    for path in calendar_page::PATHS {
        public = public
            .route(path, get(calendar_page::page))
            .route(&format!("/index.php{path}"), get(calendar_page::page));
    }
    for base in ["/index.php/apps/photos", "/apps/photos"] {
        public = public
            .route(&format!("{base}/public/{{token}}"), get(album_page::page))
            .route(
                &format!("{base}/api/v1/publicPreview/{{id}}"),
                get(photos::public_preview),
            );
    }

    public = public.merge(super::scheduling::links::routes());

    Router::new().merge(root).merge(protected).merge(public)
}

async fn auth_unless_probe(state: State<Arc<AppState>>, request: Request, next: Next) -> Response {
    if matches!(request.method().as_str(), "PROPFIND" | "REPORT" | "SEARCH") {
        match basic_auth_middleware(state, request, next).await {
            Ok(r) => r,
            Err(e) => e.into_response(),
        }
    } else {
        next.run(request).await
    }
}

/// The authenticated Nextcloud session, as the Basic-auth layer left it.
fn session(req: &Request) -> Option<Arc<NcSession>> {
    req.extensions().get::<Arc<NcSession>>().cloned()
}

/// The uid without a multi-drive marker.
fn uid(session: &NcSession) -> &str {
    session
        .raw_username
        .split_once('~')
        .map_or(session.raw_username.as_str(), |(u, _)| u)
}

/// Whether the `{user}` path segment names the session's account. Like the
/// `files/` check, case-insensitive (see `super::nc_uid::url_user_matches`).
fn is_own(session: &NcSession, url_user: &str) -> bool {
    super::nc_uid::url_user_matches(url_user, uid(session))
}

fn base() -> &'static str {
    crate::common::config::server_base_path()
}

/// The one form of a date HTTP and `d:getlastmodified` know (RFC 9110
/// §5.6.7), which Nextcloud writes. Upstream ends it in `+0000`.
pub fn http_date(secs: i64) -> String {
    chrono::DateTime::from_timestamp(secs, 0)
        .unwrap_or_default()
        .format("%a, %d %b %Y %H:%M:%S GMT")
        .to_string()
}

/// As Nextcloud writes it, which leaves parentheses alone.
fn seg(s: &str) -> String {
    urlencoding::encode(s)
        .replace("%28", "(")
        .replace("%29", ")")
}

/// The owner of Nextcloud's system address book.
fn system_principal_href() -> String {
    format!("{}/remote.php/dav/principals/system/system/", base())
}

pub(in crate::inplace) fn principal_href(uid: &str) -> String {
    format!("{}/remote.php/dav/principals/users/{}/", base(), seg(uid))
}

fn calendar_home_href(uid: &str) -> String {
    format!("{}/remote.php/dav/calendars/{}/", base(), seg(uid))
}

fn addressbook_home_href(uid: &str) -> String {
    format!("{}/remote.php/dav/addressbooks/users/{}/", base(), seg(uid))
}

fn multistatus_response(body: String) -> Response {
    let mut r = Response::new(Body::from(body));
    *r.status_mut() = StatusCode::MULTI_STATUS;
    r.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/xml; charset=utf-8"),
    );
    r
}

pub(in crate::inplace) fn status(code: StatusCode) -> Response {
    code.into_response()
}

fn options_response(allow: &'static str, dav: &'static str) -> Response {
    let mut r = status(StatusCode::OK);
    r.headers_mut()
        .insert(header::ALLOW, HeaderValue::from_static(allow));
    r.headers_mut().insert("DAV", HeaderValue::from_static(dav));
    r
}

/// The `Depth` header: `0`, `1`, or anything else as infinity (Nextcloud
/// refuses infinity on these collections, and so do we by treating it as 1).
fn depth(req: &Request) -> u8 {
    match req.headers().get("Depth").and_then(|v| v.to_str().ok()) {
        Some("0") => 0,
        _ => 1,
    }
}

/// Read and parse a PROPFIND body; an empty body is `allprop`.
async fn read_propfind(
    req: Request,
) -> Result<crate::application::adapters::webdav_adapter::PropFindType, Response> {
    use crate::application::adapters::webdav_adapter::{PropFindType, WebDavAdapter};
    let bytes = axum::body::to_bytes(req.into_body(), 1_048_576)
        .await
        .map_err(|_| status(StatusCode::PAYLOAD_TOO_LARGE))?;
    if bytes.iter().all(u8::is_ascii_whitespace) {
        return Ok(PropFindType::AllProp);
    }
    WebDavAdapter::parse_propfind(&bytes[..])
        .map(|p| p.prop_find_type)
        .map_err(|_| status(StatusCode::BAD_REQUEST))
}

/// `PROPFIND` and the methods allowed on a read-only collection.
fn is(req: &Request, m: &str) -> bool {
    req.method() == Method::from_bytes(m.as_bytes()).unwrap_or(Method::GET)
}

/// Policy declarations for the operations this module routes (called from
/// `policy_declarations::declarations`, one seam line).
///
/// Discovery is SCOPELESS, like OCS `cloud/user`: it tells a credential
/// where its own homes are and nothing else, and every sync client — a
/// calendar-only one too — must be able to ask.
pub fn declare_policies(reg: &mut crate::application::services::scope_table::PolicyRegistry) {
    use crate::application::ports::scope_ports::{Access, Condition, Op, Scope};
    use crate::application::services::scope_table::Site;
    for path in PHOTO_PREVIEW {
        reg.declare(
            Site::Exact(Op::Rest("GET", path)),
            vec![Condition::scope(Scope::Files, Access::ReadOnly)],
        );
    }
    for path in DISCOVERY_PATHS {
        reg.declare(
            Site::Exact(Op::Rest("PROPFIND", path)),
            vec![Condition::scopeless()],
        );
    }
    for path in PRINCIPAL_SEARCH {
        // It names other people, as the share sheet's search does.
        reg.declare(
            Site::Exact(Op::Rest("REPORT", path)),
            vec![Condition::scope(Scope::Calendar, Access::ReadOnly)],
        );
    }
    for path in ROOT_PATHS {
        // The files search reads file names and contents' types.
        reg.declare(
            Site::Exact(Op::Rest("SEARCH", path)),
            vec![Condition::scope(Scope::Files, Access::ReadOnly)],
        );
        // The probe answers, without credentials, as before the gate.
        for method in PROBE_METHODS {
            reg.declare(
                Site::Exact(Op::Rest(method, path)),
                vec![Condition::public(), Condition::scopeless()],
            );
        }
    }
}

/// The DAV root, gated since it serves `SEARCH`.
const ROOT_PATHS: [&str; 2] = ["/remote.php/dav", "/remote.php/dav/"];
/// What a client may ask the DAV root without credentials.
const PROBE_METHODS: [&str; 3] = ["OPTIONS", "GET", "HEAD"];

/// Previews as the Photos app asks for them, albums of other people included.
const PHOTO_PREVIEW: [&str; 2] = [
    "/index.php/apps/photos/api/v1/preview/{id}",
    "/apps/photos/api/v1/preview/{id}",
];

/// The DAV routes of [`declare_policies`] — keep the two in step.
pub const DISCOVERY_PATHS: [&str; 4] = [
    "/remote.php/dav",
    "/remote.php/dav/",
    "/remote.php/dav/principals/users/{user}",
    "/remote.php/dav/principals/users/{user}/",
];

/// Where people are looked for.
const PRINCIPAL_SEARCH: [&str; 8] = [
    "/remote.php/dav",
    "/remote.php/dav/",
    "/remote.php/dav/principals/users",
    "/remote.php/dav/principals/users/",
    "/remote.php/dav/principals/groups",
    "/remote.php/dav/principals/groups/",
    "/remote.php/dav/principals/users/{user}",
    "/remote.php/dav/principals/users/{user}/",
];

/// The operations of [`declare_policies`], for upstream's declaration tests,
/// which must be told about every operation that appears in no spec.
pub fn non_spec_ops() -> Vec<crate::application::ports::scope_ports::Op> {
    use crate::application::ports::scope_ports::Op;
    DISCOVERY_PATHS
        .iter()
        .map(|p| Op::Rest("PROPFIND", p))
        .chain(PRINCIPAL_SEARCH.iter().map(|p| Op::Rest("REPORT", p)))
        .chain(PHOTO_PREVIEW.iter().map(|p| Op::Rest("GET", p)))
        .chain(ROOT_PATHS.iter().flat_map(|p| {
            std::iter::once(Op::Rest("SEARCH", p))
                .chain(PROBE_METHODS.iter().map(move |m| Op::Rest(m, p)))
        }))
        .collect()
}
