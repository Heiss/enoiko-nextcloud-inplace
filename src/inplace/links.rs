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
//! `/index.php/s/<token>`, and `…/download` is what people pass to `curl`
//! or paste into a page; both lead to the link's page.

use std::sync::Arc;

use axum::Router;
use axum::extract::{Path, RawQuery};
use axum::response::{Redirect, Response};
use axum::routing::get;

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
        .route("/index.php/s/{token}/download", get(page))
        .route("/s/{token}/download", get(page))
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

async fn page(Path(token): Path<String>) -> Redirect {
    to(&format!("/s/{}", urlencoding::encode(&token)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::response::IntoResponse;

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
