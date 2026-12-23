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
//! **Public links.** The other addresses Nextcloud gave a public link. `/s/<token>` is
//! Enoiko's own page. Without pretty URLs Nextcloud hands out
//! `/index.php/s/<token>`, and `…/download` is what people pass to `curl`
//! or paste into a page; both lead to the link's page.

use std::sync::Arc;

use axum::Router;
use axum::extract::{Path, RawQuery};
use axum::response::Redirect;
use axum::routing::get;

use crate::common::di::AppState;

pub fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/index.php/s/{token}", get(page))
        .route("/index.php/s/{token}/download", get(page))
        .route("/s/{token}/download", get(page))
        .route("/index.php/f/{id}", get(file))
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
