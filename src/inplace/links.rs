//! Nextcloud's addresses for what Enoiko shows elsewhere.
//!
//! **Files.** `/f/<file id>` is what "Copy internal link" gives and what mails
//! and notifications point to; Nextcloud turns it into
//! `/apps/files/files/<file id>?dir=…`, which is what is in bookmarks. Enoiko
//! has a page at `/f/<file id>` that finds the file, or with `/f/dir?dir=…` the
//! folder (it needs the reader
//! signed in, which only the page can see to); the other forms lead there.
//! Decision: `inplace/docs/decisions/nc-file-links.md`.
//!
//! **Pages.** The apps' own addresses, from bookmarks and the app menu
//! (`apps`), lead to the page that does their job here.
//!
//! **Public links.** The other addresses Nextcloud gave a public link. `/s/<token>` is
//! Enoiko's own page. Without pretty URLs Nextcloud hands out
//! `/index.php/s/<token>`, which leads to the link's page. `…/download` is
//! what people pass to `curl` or paste into a page: as on Nextcloud 35 it
//! sends them on (303) to the link's public WebDAV address, a folder as a
//! zip (`super::public_dav`), and a link with a password to its page.

use std::sync::Arc;

use axum::Router;
use axum::extract::{Path, RawQuery};
use axum::response::{Redirect, Response};
use axum::routing::get;
use uuid::Uuid;

use super::previews::icons;
use crate::common::di::AppState;

/// Nextcloud's address of a page, and Enoiko's page. What is below the
/// address goes to the same page.
const PAGES: [(&str, &str); 9] = [
    ("/apps/activity", "/changes"),
    ("/apps/calendar", "/calendars"),
    ("/apps/contacts", "/contacts"),
    ("/apps/dashboard", "/files"),
    ("/apps/notes", "/f/dir?dir=/Notes"),
    ("/apps/photos", "/photos"),
    ("/settings/admin", "/admin"),
    ("/settings/user", "/profile"),
    ("/settings/users", "/admin/users"),
];

pub fn routes() -> Router<Arc<AppState>> {
    let mut pages = Router::new();
    for front in ["", "/index.php"] {
        for (from, page) in PAGES {
            let lead = move || async move { to(page) };
            pages = pages
                .route(&format!("{front}{from}"), get(lead))
                .route(&format!("{front}{from}/"), get(lead))
                .route(&format!("{front}{from}/{{*below}}"), get(lead));
            // Pictures are below an app's address too.
            if let Some(app) = from.strip_prefix("/apps/") {
                pages = pages.route(
                    &format!("{front}{from}/img/{{name}}"),
                    get(move |Path(name): Path<String>| async move { icons::app_icon(app, &name) }),
                );
            }
        }
        pages = pages
            .route(&format!("{front}/apps/notes/note/{{id}}"), get(file))
            .route(
                &format!("{front}/settings/user/security"),
                get(|| async { to("/profile/app-passwords") }),
            );
    }
    pages
        .route("/index.php/s/{token}", get(page))
        .route("/index.php/s/{token}/download", get(download))
        .route("/s/{token}/download", get(download))
        .route("/index.php/f/{id}", get(file))
        .route("/apps/files/img/{name}", get(files_icon))
        .route("/index.php/apps/files/img/{name}", get(files_icon))
        .route("/apps/files", get(files_app))
        .route("/apps/files/", get(files_app))
        .route("/apps/files/{view}", get(files_view))
        .route("/apps/files/{view}/{id}", get(files_view_of))
        .route("/index.php/apps/files", get(files_app))
        .route("/index.php/apps/files/", get(files_app))
        .route("/index.php/apps/files/{view}", get(files_view))
        .route("/index.php/apps/files/{view}/{id}", get(files_view_of))
}

fn to(path: &str) -> Redirect {
    Redirect::temporary(&format!(
        "{}{path}",
        crate::common::config::server_base_path()
    ))
}

async fn file(Path(id): Path<String>) -> Redirect {
    to(&place("files", Some(&id)))
}

async fn files_icon(Path(name): Path<String>) -> Response {
    icons::app_icon("files", &name)
}

async fn files_app(RawQuery(query): RawQuery) -> Redirect {
    to(&view_of("files", query.as_deref()))
}

async fn files_view(Path(view): Path<String>, RawQuery(query): RawQuery) -> Redirect {
    to(&view_of(&view, query.as_deref()))
}

async fn files_view_of(Path((view, id)): Path<(String, String)>) -> Redirect {
    to(&place(&view, Some(&id)))
}

/// A view, or what its query names: a file (`?fileid=`, as older links have
/// it) or a folder (`?dir=`).
fn view_of(view: &str, query: Option<&str>) -> String {
    let named = |key: &str| {
        url::form_urlencoded::parse(query?.as_bytes())
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.into_owned())
    };
    let at = place(view, named("fileid").as_deref());
    match named("dir") {
        Some(dir) if at == "/files" && !dir.trim_matches('/').is_empty() => {
            format!("/f/dir?dir={}", urlencoding::encode(&dir))
        }
        _ => at,
    }
}

/// Enoiko's page for a view of Nextcloud's files app, or for a file in it.
fn place(view: &str, id: Option<&str>) -> String {
    if let Some(id) = id.and_then(|i| i.parse::<i64>().ok()) {
        return format!("/f/{id}");
    }
    match view {
        "favorites" => "/favorites",
        "recent" => "/recent",
        "trashbin" => "/trash",
        "sharingin" => "/shared-with-me",
        "shareoverview" | "sharingout" | "sharinglinks" => "/shared",
        _ => "/files",
    }
    .into()
}

/// `/s/<token>/download[?path=…&files=…]`, as measured on the reference:
/// 404 for no such link, the page for one with a password, else 303 to
/// `/public.php/dav/files/<token>`: the file, one named file of a folder,
/// or the folder (or the listed `files`) as a zip.
async fn download(
    axum::extract::State(state): axum::extract::State<Arc<AppState>>,
    Path(token): Path<String>,
    RawQuery(query): RawQuery,
) -> Response {
    use axum::http::StatusCode;
    use axum::response::IntoResponse;
    let Some(pool) = state.db_pool.as_deref() else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let found: Option<(Uuid, String, bool)> = sqlx::query_as(
        "SELECT id, item_type, password_hash IS NOT NULL FROM storage.shares WHERE token = $1",
    )
    .bind(&token)
    .fetch_optional(pool)
    .await
    .ok()
    .flatten();
    let Some((id, kind, locked)) = found else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let token = urlencoding::encode(&token);
    if locked {
        return Redirect::to(&format!(
            "{}/s/{token}",
            crate::common::config::server_base_path()
        ))
        .into_response();
    }
    // As Nextcloud: a link that forbids downloading says so, one that only
    // hides the download is not there.
    let says = super::share_attributes::of_link(pool, id).await;
    if says.forbidden() {
        return (
            StatusCode::FORBIDDEN,
            axum::Json("Share has no download permission"),
        )
            .into_response();
    }
    if says.hidden {
        return StatusCode::NOT_FOUND.into_response();
    }
    // Relative: the client resolves it against the address it used.
    let base = format!(
        "{}/public.php/dav/files/{token}",
        crate::common::config::server_base_path()
    );
    Redirect::to(&download_target(&base, kind == "folder", query.as_deref())).into_response()
}

fn download_target(base: &str, folder: bool, query: Option<&str>) -> String {
    if !folder {
        return base.to_owned();
    }
    let named = |key: &str| {
        url::form_urlencoded::parse(query.unwrap_or_default().as_bytes())
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.into_owned())
    };
    match named("files").filter(|f| !f.is_empty()) {
        Some(list) if list.starts_with('[') => {
            format!("{base}?files={}&accept=zip", urlencoding::encode(&list))
        }
        Some(name) => {
            let dir = named("path").unwrap_or_default();
            let path: Vec<String> = dir
                .split('/')
                .chain(std::iter::once(name.as_str()))
                .filter(|s| !s.is_empty())
                .map(|s| super::dav::delegate::encode_segment(s).into_owned())
                .collect();
            format!("{base}/{}", path.join("/"))
        }
        None => format!("{base}?accept=zip"),
    }
}

async fn page(Path(token): Path<String>) -> Redirect {
    to(&format!("/s/{}", urlencoding::encode(&token)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::response::IntoResponse;

    /// `/s/<token>/download` led to the link's page, so `curl` and
    /// Nextcloud's Behat "last link share can be downloaded" got HTML (or
    /// a 404) instead of the file.
    #[test]
    fn downloads_go_to_the_public_dav_address() {
        let b = "https://x/public.php/dav/files/T";
        assert_eq!(download_target(b, false, None), b);
        assert_eq!(download_target(b, true, None), format!("{b}?accept=zip"));
        assert_eq!(
            download_target(b, true, Some("path=/a&files=in (1).txt")),
            format!("{b}/a/in%20(1).txt")
        );
        assert_eq!(
            download_target(b, true, Some("files=%5B%22a%22%5D")),
            format!("{b}?files=%5B%22a%22%5D&accept=zip")
        );
    }

    #[test]
    fn file_links_lead_to_the_file_or_the_view() {
        assert_eq!(place("files", Some("162")), "/f/162");
        assert_eq!(view_of("files", Some("dir=/a&fileid=162")), "/f/162");
        assert_eq!(
            view_of("files", Some("dir=/a%20b/c")),
            "/f/dir?dir=%2Fa%20b%2Fc"
        );
        assert_eq!(view_of("files", Some("dir=/")), "/files");
        assert_eq!(place("favorites", Some("162")), "/f/162");
        assert_eq!(place("trashbin", None), "/trash");
        assert_eq!(place("somewhere", Some("//evil.example")), "/files");
    }

    #[tokio::test]
    async fn a_token_cannot_redirect_elsewhere() {
        let r = page(Path("../../evil?x".into())).await.into_response();
        let to = r.headers()["location"].to_str().unwrap();
        assert!(to.ends_with("/s/..%2F..%2Fevil%3Fx"), "{to}");
    }
}
