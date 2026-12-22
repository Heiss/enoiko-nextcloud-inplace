//! The other addresses Nextcloud gave a public link. `/s/<token>` is
//! Enoiko's own page. Without pretty URLs Nextcloud hands out
//! `/index.php/s/<token>`, and `…/download` is what people pass to `curl`
//! or paste into a page; both lead to the link's page.

use std::sync::Arc;

use axum::Router;
use axum::extract::Path;
use axum::response::Redirect;
use axum::routing::get;

use crate::common::di::AppState;

pub fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/index.php/s/{token}", get(page))
        .route("/index.php/s/{token}/download", get(page))
        .route("/s/{token}/download", get(page))
}

async fn page(Path(token): Path<String>) -> Redirect {
    Redirect::temporary(&format!(
        "{}/s/{}",
        crate::common::config::server_base_path(),
        urlencoding::encode(&token)
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::response::IntoResponse;

    #[tokio::test]
    async fn a_token_cannot_redirect_elsewhere() {
        let r = page(Path("../../evil?x".into())).await.into_response();
        let to = r.headers()["location"].to_str().unwrap();
        assert!(to.ends_with("/s/..%2F..%2Fevil%3Fx"), "{to}");
    }
}
