//! The catalogue's search for Enoiko's own photo page.

use axum::Json;
use axum::extract::Query;
use axum::response::{IntoResponse, Response};
use serde::Deserialize;

use crate::interfaces::errors::AppError;
use crate::interfaces::middleware::auth::AuthUser;

/// More than anyone looks through; the rest is a matter of better words.
const MOST: usize = 200;

#[derive(Deserialize)]
pub struct PhotoSearchParams {
    pub q: String,
}

/// Photos that match words (tags, people, file names) or the meaning of a
/// sentence. 404 while the photo catalogue is off (`features.photo_search`
/// of `/api/config`).
#[utoipa::path(
    get,
    path = "/api/photos/search",
    params(("q" = String, Query, description = "Words or a sentence")),
    responses(
        (status = 200, body = [String], description = "File ids, best match first, at most 200"),
        (status = 401, description = "Unauthorized", body = crate::interfaces::errors::ApiErrorBody),
        (status = 404, description = "The photo catalogue is off", body = crate::interfaces::errors::ApiErrorBody),
        (status = 500, description = "Internal server error", body = crate::interfaces::errors::ApiErrorBody)
    ),
    tag = "photos"
)]
pub async fn search_photos(caller: AuthUser, Query(params): Query<PhotoSearchParams>) -> Response {
    let Some(catalogue) = super::catalogue() else {
        return AppError::not_found("the photo catalogue is off").into_response();
    };
    match catalogue.find(caller.id, &params.q, MOST).await {
        Ok(hits) => Json(
            hits.iter()
                .map(|h| h.file_id.to_string())
                .collect::<Vec<_>>(),
        )
        .into_response(),
        Err(e) => AppError::internal_error(format!("photo search: {e}")).into_response(),
    }
}
