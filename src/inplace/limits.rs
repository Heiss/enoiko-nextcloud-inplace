//! How much the server holds in memory for one request.
//!
//! The routes that take files set their limit themselves or stream. All others
//! take JSON, forms and XML, and get theirs here. A route's own `DefaultBodyLimit` wins
//! over this one, and a streamed body has none.

use axum::extract::{DefaultBodyLimit, Request};
use axum::middleware::Next;
use axum::response::Response;

use crate::domain::errors::DomainError;

/// Room for the longest lists of ids the web app sends, and for a note.
const LIMIT: usize = 16 * 1024 * 1024;

/// Before anyone has signed in: credentials and tokens.
const LIMIT_SIGNED_OUT: usize = 64 * 1024;

/// Where a signed-out caller can send a body.
const SIGNED_OUT: [&str; 7] = [
    "/api/auth/",
    "/api/s/",
    "/apps/oauth2/",
    "/index.php/apps/oauth2/",
    "/index.php/login/",
    "/login/",
    "/magic/",
];

/// The account's own page, below `/api/auth/`: it takes a picture.
const ACCOUNT: &str = "/api/auth/me";

fn limit(path: &str) -> usize {
    let path = path
        .strip_prefix(crate::common::config::server_base_path())
        .unwrap_or(path);
    let signed_out = !path.starts_with(ACCOUNT) && SIGNED_OUT.iter().any(|p| path.starts_with(p));
    if signed_out { LIMIT_SIGNED_OUT } else { LIMIT }
}

/// Seam (`main.rs`), in place of upstream's one limit.
pub async fn layer(mut request: Request, next: Next) -> Response {
    DefaultBodyLimit::max(limit(request.uri().path())).apply(&mut request);
    next.run(request).await
}

/// The largest stored file that is read whole, for its picture or its text.
const HELD: usize = 256 * 1024 * 1024;

/// Seam (`BlobHandler::read_blob_bytes`).
pub fn held(size: usize) -> Result<usize, DomainError> {
    if size > HELD {
        return Err(DomainError::validation_error(format!(
            "content of {size} bytes is too large to be read whole"
        )));
    }
    Ok(size)
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::{Body, Bytes};
    use axum::http::StatusCode;
    use axum::{Router, middleware, routing::post};
    use tower::ServiceExt;

    async fn status(path: &'static str, own: Option<usize>, size: usize) -> StatusCode {
        let mut router = Router::new().route(path, post(|_: Bytes| async {}));
        if let Some(own) = own {
            router = router.layer(DefaultBodyLimit::max(own));
        }
        let request = Request::post(path).body(Body::from(vec![0; size])).unwrap();
        let app = router.layer(middleware::from_fn(layer));
        app.oneshot(request).await.unwrap().status()
    }

    /// Regression it would catch: one limit for all routes, or a route's own
    /// limit overruled.
    #[tokio::test]
    async fn a_body_read_whole_has_a_limit() {
        for path in [
            "/index.php/login/v2/poll",
            "/login/v2/poll",
            "/apps/oauth2/api/v1/token",
            "/api/auth/login",
            "/api/s/t/verify",
        ] {
            assert_eq!(status(path, None, 1000).await, StatusCode::OK, "{path}");
            let large = status(path, None, LIMIT_SIGNED_OUT + 1).await;
            assert_eq!(large, StatusCode::PAYLOAD_TOO_LARGE, "{path}");
        }
        for path in ["/api/auth/me/image", "/index.php/apps/notes/api/v1/notes"] {
            assert_eq!(status(path, None, LIMIT).await, StatusCode::OK, "{path}");
            let large = status(path, None, LIMIT + 1).await;
            assert_eq!(large, StatusCode::PAYLOAD_TOO_LARGE, "{path}");
        }
        // Where files are taken, the route says how large.
        let own = status("/api/files/upload", Some(2 * LIMIT), LIMIT + 1).await;
        assert_eq!(own, StatusCode::OK);
    }

    #[test]
    fn a_file_read_whole_has_a_limit() {
        assert!(held(HELD).is_ok());
        assert!(held(HELD + 1).is_err());
    }
}
