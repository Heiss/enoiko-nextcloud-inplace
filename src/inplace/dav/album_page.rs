//! The page behind an album's public link, `/apps/photos/public/<token>`,
//! where Nextcloud has it: the photos in a grid, each leading to the file.
//! Plain HTML from the server, so it needs neither the web app nor a script.

use std::sync::Arc;

use axum::extract::{Path, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{Html, IntoResponse, Response};

use super::albums::{Album, Photo};
use super::photos::{View, public_album};
use super::xml::escape;
use crate::common::di::AppState;

const STYLE: &str = "
:root{color-scheme:light dark}
body{margin:0;padding:1rem;font-family:system-ui,sans-serif}
h1{margin:0;font-size:1.5rem}
p{margin:.25rem 0 0}
ul{display:grid;grid-template-columns:repeat(auto-fill,minmax(10rem,1fr));gap:.5rem;\
margin:1rem 0 0;padding:0;list-style:none}
a{display:block;aspect-ratio:1;overflow-wrap:anywhere}
img{width:100%;height:100%;object-fit:cover;border-radius:.25rem}";

/// Nothing but the page's own style and the previews of this server.
const POLICY: &str = "default-src 'none'; style-src 'unsafe-inline'; img-src 'self'; \
                      base-uri 'none'; form-action 'none'; frame-ancestors 'none'";

pub async fn page(State(state): State<Arc<AppState>>, Path(token): Path<String>) -> Response {
    let (status, title, body) = match public_album(&state, &token).await {
        Ok((album, photos)) => (
            StatusCode::OK,
            album.title(),
            content(&token, &album, &photos),
        ),
        Err(e) if e.status_code == StatusCode::NOT_FOUND => (
            StatusCode::NOT_FOUND,
            "404".into(),
            "<h1>404</h1><p>This album does not exist, or is no longer shared.</p>".into(),
        ),
        Err(e) => return e.into_response(),
    };
    let html = format!(
        "<!DOCTYPE html><html><head><meta charset=\"utf-8\">\
         <meta name=\"viewport\" content=\"width=device-width,initial-scale=1\">\
         <meta name=\"robots\" content=\"noindex\"><title>{}</title>\
         <style>{STYLE}</style></head><body>{body}</body></html>",
        escape(&title)
    );
    let mut r = (status, Html(html)).into_response();
    r.headers_mut().insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(POLICY),
    );
    r
}

fn content(token: &str, album: &Album, photos: &[Arc<Photo>]) -> String {
    let mut out = format!("<h1>{}</h1>", escape(&album.title()));
    if !album.location.is_empty() {
        out.push_str(&format!("<p>{}</p>", escape(&album.location)));
    }
    out.push_str("<ul>");
    for photo in photos {
        out.push_str(&format!(
            "<li><a href=\"{}\"><img loading=\"lazy\" alt=\"{}\" \
             src=\"{}/apps/photos/api/v1/publicPreview/{}?x=400&amp;y=400&amp;token={}\"></a></li>",
            escape(&View::Link(token).photo(album, photo)),
            escape(&photo.file.name),
            super::base(),
            photo.nc_id,
            super::seg(token),
        ));
    }
    out.push_str("</ul>");
    out
}

#[cfg(test)]
mod tests {
    use super::super::albums::{Person, Via};
    use super::*;

    /// The owner chooses the name and the place, and a visitor's browser
    /// must not run them.
    #[test]
    fn what_the_owner_wrote_is_text() {
        let album = Album {
            id: 1,
            name: "<script>alert(1)</script>".into(),
            location: "a & \"b\"".into(),
            owner: Person {
                id: uuid::Uuid::nil(),
                uid: "Alice".into(),
                label: "Alice".into(),
            },
            via: Via::Link,
        };
        let html = content("t", &album, &[]);
        assert!(html.contains("<h1>&lt;script&gt;"), "{html}");
        assert!(html.contains("<p>a &amp; "), "{html}");
        assert!(!html.contains("Alice"));
    }
}
